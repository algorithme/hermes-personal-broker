//! Turns fetched IMAP data into tool results: header summaries for `search`, and Markdown
//! bodies plus attachment descriptions for `read`. Pure functions; no network, no rendering.

use std::borrow::Cow;
use std::collections::HashMap;

use async_imap::imap_proto::{BodyContentCommon, BodyStructure};
use htmd::element_handler::{HandlerResult, Handlers};
use htmd::node::{Node, NodeType};
use htmd::options::{BulletListMarker, LinkStyle, Options, TranslationMode};
use htmd::{Element, HtmlToMarkdown};
use mail_parser::{AddressList, DateTime, Message, MessageParser, MessagePart, PartKind};

use crate::tools::{Attachment, BrokerError, MessageSummary, ReadOutput};

/// The deepest HTML tree handed to htmd. Its recursive walk overflows tokio's 2 MiB thread
/// stack at about 1200 levels in release builds (about 400 in debug); deeper trees are
/// flattened to text instead (ADR-0003).
const MAX_HTML_DEPTH: usize = 256;

/// Elements whose content never reaches the body.
const SKIPPED_TAGS: [&str; 5] = ["script", "style", "head", "template", "iframe"];

/// The attachment rule shared by both tools: a part counts if its disposition is
/// `attachment`, or if it has a file name and is not an inline image. Inline images are
/// usually logos and signatures; other named inline parts (Apple Mail sends PDFs this way)
/// are real attachments.
pub fn counts_as_attachment(disposition: Option<&str>, has_name: bool, is_image: bool) -> bool {
    match disposition {
        Some(d) if d.eq_ignore_ascii_case("attachment") => true,
        Some(d) if d.eq_ignore_ascii_case("inline") => has_name && !is_image,
        _ => has_name,
    }
}

/// Builds a `search` result entry from `BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT)]`,
/// the flags and BODYSTRUCTURE. `internal_date` (RFC 3339) is the fallback date.
pub fn summary(
    id: String,
    header: Option<&[u8]>,
    seen: bool,
    bodystructure: Option<&BodyStructure<'_>>,
    internal_date: Option<String>,
) -> MessageSummary {
    let parsed = header.and_then(|h| MessageParser::default().parse_headers(h));
    let headers = parsed.as_ref().map(Headers::of).unwrap_or_default();
    MessageSummary {
        id,
        date: headers.date.or(internal_date),
        from: headers.from,
        to: headers.to,
        subject: headers.subject,
        unread: !seen,
        has_attachments: bodystructure.is_some_and(structure_has_attachment),
    }
}

/// Builds the `read` result from the raw message. The body is Markdown: the body parts in
/// order, HTML converted and plain text as it is. Of an alternative, the HTML side is used
/// unless it was cut or has no text of its own and the plain side has some. At most
/// `html_max_bytes` of HTML is parsed (parse cost grows with nesting depth, and hostile mail
/// can nest deeply), and the body is cut at `max_chars` characters, escapes included;
/// `truncated` reports either cut. Nothing in it renders as an image or as raw HTML.
pub fn extract(
    id: String,
    raw: &[u8],
    internal_date: Option<String>,
    max_chars: usize,
    html_max_bytes: usize,
) -> Result<ReadOutput, BrokerError> {
    let message = MessageParser::default()
        .parse(raw)
        .ok_or(BrokerError::Unparseable)?;
    let headers = Headers::of(&message);
    let root = message.root();

    // mail-parser lists a part without an alternative in both bodies, and each side of an
    // alternative only in its own: HTML in `html_body`, plain in `text_body`. `text()` of an
    // HTML part is raw HTML, so parts are handled by kind. Each HTML part is converted on its
    // own, so unclosed markup in one cannot swallow the next.
    let html_body: Vec<_> = root.html_body().collect();
    let text_body: Vec<_> = root.text_body().collect();
    let html_ids: Vec<_> = html_body.iter().map(MessagePart::id).collect();
    let text_ids: Vec<_> = text_body.iter().map(MessagePart::id).collect();
    let mut budget = html_max_bytes;
    let mut converted = HashMap::new();
    let (mut html_side_cut, mut html_side_has_text) = (false, false);
    for part in html_body
        .iter()
        .filter(|p| matches!(p.kind(), PartKind::Html))
    {
        let html = part.text().unwrap_or_default();
        let end = html.floor_char_boundary(budget.min(html.len()));
        budget -= end;
        let (markdown, has_text) = html_to_markdown(&html[..end]);
        let cut = end < html.len();
        if !text_ids.contains(&part.id()) {
            html_side_cut |= cut;
            html_side_has_text |= has_text;
        }
        converted.insert(part.id(), (markdown, cut));
    }
    // The HTML side of an alternative gives way to a plain side with text when it was cut or
    // has no text of its own (only images, say).
    let plain_side_has_text = text_body.iter().any(|p| {
        matches!(p.kind(), PartKind::Text)
            && !html_ids.contains(&p.id())
            && p.text().is_some_and(|t| !t.trim().is_empty())
    });
    let parts = if plain_side_has_text && (html_side_cut || !html_side_has_text) {
        &text_body
    } else {
        &html_body
    };
    let mut html_cut = false;
    let mut pieces: Vec<Cow<'_, str>> = Vec::new();
    for part in parts {
        let piece = match part.kind() {
            PartKind::Html => converted.get(&part.id()).map(|(markdown, cut)| {
                html_cut |= cut;
                Cow::Borrowed(markdown.as_str())
            }),
            PartKind::Text => part.text(),
            _ => None,
        };
        pieces.extend(piece.filter(|t| !t.trim().is_empty()));
    }
    // Escape before the cut, so the escapes count toward `max_chars`. A cut can still turn
    // `<script:x>` into `<script`, which only then opens HTML; only the last `<` can change,
    // so cutting one character less leaves room for its escape.
    let (mut body, chars_cut) = truncate_chars(neutralize(&pieces.join("\n\n")), max_chars);
    if chars_cut && neutralize(&body).len() > body.len() {
        body = neutralize(&truncate_chars(body, max_chars - 1).0);
    }
    let truncated = html_cut || chars_cut;

    // Judge the same leaves BODYSTRUCTURE describes (not mail-parser's own attachment list,
    // which leaves out e.g. inline audio/video), so `search` and `read` agree.
    let mut leaves = Vec::new();
    leaf_parts(root.root_part(), &mut leaves);
    let attachments = leaves
        .iter()
        .filter(|p| {
            let disposition = p.content_disposition().map(|d| d.ctype().to_string());
            let is_image = p
                .content_type()
                .is_some_and(|ct| ct.ctype().eq_ignore_ascii_case("image"));
            counts_as_attachment(
                disposition.as_deref(),
                p.attachment_name().is_some(),
                is_image,
            )
        })
        .map(describe_attachment)
        .collect();

    Ok(ReadOutput {
        id,
        date: headers.date.or(internal_date),
        from: headers.from,
        to: headers.to,
        cc: headers.cc,
        subject: headers.subject,
        body,
        truncated,
        attachments,
    })
}

/// Cuts `text` to at most `max` Unicode scalar values; the flag says whether it was cut.
pub fn truncate_chars(mut text: String, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((byte_index, _)) => {
            text.truncate(byte_index);
            (text, true)
        }
        None => (text, false),
    }
}

/// HTML to Markdown with htmd: inline links, images as their alt text only, and the mail's
/// own characters without htmd's backslash escapes (`unescape`). A tree deeper than
/// `MAX_HTML_DEPTH` is flattened to text instead. Nothing is fetched. Also says whether the
/// HTML has text of its own: a letter or digit outside alt text, link targets and skipped
/// elements. The result still needs `neutralize`.
fn html_to_markdown(html: &str) -> (String, bool) {
    if html.is_empty() {
        return (String::new(), false);
    }
    let converter = HtmlToMarkdown::builder()
        .options(Options {
            link_style: LinkStyle::Inlined,
            bullet_list_marker: BulletListMarker::Dash,
            ul_bullet_spacing: 1,
            ol_number_spacing: 1,
            // Fenced, a bare <pre> keeps its text exactly: `unescape` skips code blocks.
            bare_pre_as_code_block: true,
            // Pure: never fall back to embedding raw HTML in the Markdown.
            translation_mode: TranslationMode::Pure,
            ..Options::default()
        })
        .skip_tags(SKIPPED_TAGS.to_vec())
        // Mail clients run no script: parse <noscript> content as markup, so its images go
        // through the handler below instead of reaching the body as text.
        .scripting_enabled(false)
        .add_handler(
            vec!["img"],
            |_: &dyn Handlers, element: &Element| -> Option<HandlerResult> {
                let alt = element.node.attr("alt").map(|alt| image_label(&alt));
                Some(match alt {
                    Some(alt) if !alt.is_empty() => format!("[image: {alt}]").into(),
                    _ => String::new().into(),
                })
            },
        )
        .build();
    let Ok(tree) = converter.html_to_tree(html) else {
        return (String::new(), false);
    };
    let text = flatten_text(tree.root());
    let has_text = text.chars().any(char::is_alphanumeric);
    let markdown = if max_depth(tree.root()) > MAX_HTML_DEPTH {
        text
    } else {
        converter.convert(&tree).map_or(text, |md| unescape(&md))
    };
    (markdown, has_text)
}

/// Removes the backslashes htmd puts before ASCII punctuation, so the agent reads the mail's
/// own characters (`R&D`, `first_last@example.com`, `…?a=1&b=2`) rather than Markdown escapes.
/// Kept: `\|` (table cells), `\"` (link titles) and `\!` (a `!` just before a link). Code is
/// copied as it is, since htmd escapes nothing in it: a code span or a fenced block runs from a
/// backtick run to the next run of the same length (htmd makes a fence longer than any run
/// inside it). The runs are indexed first, so unmatched ones cost no rescan. A backtick in a
/// link's destination or title is literal: htmd escapes every `]` of the mail's text, so a bare
/// `](` outside code always starts a link of its own.
// shortcut: a <pre> that htmd writes without a fence (in a table cell, heading, emphasis or link
// text) loses the mail's own backslashes before punctuation, revisit if such mail matters.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let ticks_at = |i: usize| bytes[i..].iter().take_while(|&&b| b == b'`').count();
    let mut runs: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut i = 0;
    while i < bytes.len() {
        let n = ticks_at(i);
        if n > 0 {
            runs.entry(n).or_default().push(i);
        }
        i += n.max(1);
    }
    let (mut i, mut literal_until) = (0, 0);
    while let Some(c) = text[i..].chars().next() {
        match c {
            '\\' => match bytes.get(i + 1) {
                Some(&b) if b.is_ascii_punctuation() && !matches!(b, b'|' | b'"' | b'!') => {
                    out.push(char::from(b));
                    i += 2;
                }
                _ => {
                    out.push('\\');
                    i += 1;
                }
            },
            ']' if bytes.get(i + 1) == Some(&b'(') => {
                literal_until = link_tail_end(bytes, i + 2);
                out.push(']');
                i += 1;
            }
            '`' if i >= literal_until => {
                let n = ticks_at(i);
                let end = runs
                    .get(&n)
                    .and_then(|starts| starts.get(starts.partition_point(|&s| s < i + n)))
                    .map_or(i + n, |&close| close + n);
                out.push_str(&text[i..end]);
                i = end;
            }
            c => {
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

/// Where the destination and title htmd writes after a link's `](` end: at the first `)` on
/// the line outside a `"…"` title and not escaped (htmd escapes every parenthesis in a
/// destination). Returns `start` when the line has none.
fn link_tail_end(bytes: &[u8], start: usize) -> usize {
    let (mut i, mut quoted) = (start, false);
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\n' => break,
            b'\\' => i += 1,
            b'"' => quoted = !quoted,
            b')' if !quoted => return i,
            _ => {}
        }
        i += 1;
    }
    start
}

/// Alt text made safe to place inside `[image: …]`: one line, at most 100 characters, and
/// none of the characters that could close the label or open a link, tag or escape.
fn image_label(alt: &str) -> String {
    let cleaned: String = alt
        .chars()
        .map(|c| match c {
            '[' | ']' | '<' | '>' | '\\' | '`' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(100)
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The depth of the deepest node under `root`, found without recursion.
fn max_depth(root: Node<'_>) -> usize {
    let (mut node, mut depth, mut deepest) = (root, 0, 0);
    loop {
        if let Some(child) = node.first_child() {
            node = child;
            depth += 1;
            deepest = deepest.max(depth);
            continue;
        }
        loop {
            if depth == 0 {
                return deepest;
            }
            if let Some(sibling) = node.next_sibling() {
                node = sibling;
                break;
            }
            match node.parent() {
                Some(parent) => node = parent,
                None => return deepest,
            }
            depth -= 1;
        }
    }
}

/// The text under `root`, without recursion: skipped elements contribute nothing, and block
/// elements are set on their own lines. The fallback for trees too deep to convert.
fn flatten_text(root: Node<'_>) -> String {
    const BLOCKS: [&str; 27] = [
        "address",
        "article",
        "blockquote",
        "br",
        "dd",
        "div",
        "dl",
        "dt",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "li",
        "ol",
        "p",
        "pre",
        "section",
        "table",
        "td",
        "th",
        "tr",
        "ul",
    ];
    let is_block = |node: &Node<'_>| node.tag_name().is_some_and(|t| BLOCKS.contains(&t));
    let mut out = String::new();
    let (mut node, mut depth) = (root, 0usize);
    loop {
        if node.node_type() == NodeType::Text {
            if let Some(text) = node.text() {
                out.push_str(&text);
            }
        } else if is_block(&node) {
            out.push('\n');
        }
        let skip = node.tag_name().is_some_and(|t| SKIPPED_TAGS.contains(&t));
        if !skip && let Some(child) = node.first_child() {
            node = child;
            depth += 1;
            continue;
        }
        // `node` and everything under it are done; climb until there is a next sibling.
        loop {
            if is_block(&node) {
                out.push('\n');
            }
            if depth == 0 {
                return tidy(&out);
            }
            if let Some(sibling) = node.next_sibling() {
                node = sibling;
                break;
            }
            match node.parent() {
                Some(parent) => node = parent,
                None => return tidy(&out),
            }
            depth -= 1;
        }
    }
}

/// Collapses runs of spaces within lines and keeps at most one blank line between blocks.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    let mut blank_lines = 0;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank_lines += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank_lines > 0 { "\n\n" } else { "\n" });
        }
        blank_lines = 0;
        out.push_str(&line);
    }
    out
}

/// Makes the body inert as Markdown: a backslash goes before every `[` that follows a `!`
/// and before every `<` that could open an HTML tag, comment or declaration, unless a
/// backslash already escapes it. No text from the mail can then render as an image or as
/// raw HTML, wherever it came from (a plain part, `<pre>`, a code span cut by `max_chars`).
fn neutralize(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + body.len() / 64);
    let mut backslashes = 0usize;
    let mut after_bang = false;
    for (i, c) in body.char_indices() {
        let escaped = backslashes % 2 == 1;
        if !escaped && ((c == '<' && opens_html(&body[i + 1..])) || (c == '[' && after_bang)) {
            out.push('\\');
        }
        after_bang = c == '!' && !escaped;
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        out.push(c);
    }
    out
}

/// Whether a `<` followed by `rest` could start raw HTML in CommonMark: a closing tag, a
/// comment, declaration or processing instruction, or a tag name followed by `/`, `>`, the end
/// of the text or any character that is not visible ASCII (renderers differ on what counts as
/// whitespace). Autolinks such as `<https://…>` and `<alice@example.com>` are not HTML and
/// stay as they are, as do htmd's `<…>` link destinations that start with a scheme.
// shortcut: a scheme-less destination with a space (`](<track/a b>)`) gets a `\` and stops being
// a link in a renderer; a relative URL in mail leads nowhere, revisit if one must stay a link.
fn opens_html(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        Some('/' | '!' | '?') => true,
        Some(c) if c.is_ascii_alphabetic() => chars
            .find(|&n| !(n.is_ascii_alphanumeric() || n == '-'))
            .is_none_or(|n| !n.is_ascii_graphic() || matches!(n, '/' | '>')),
        _ => false,
    }
}

/// Collects the leaf parts under `part`: multiparts are walked, and a nested
/// `message/rfc822` counts as one leaf, as in BODYSTRUCTURE.
fn leaf_parts<'m>(part: MessagePart<'m>, out: &mut Vec<MessagePart<'m>>) {
    if part.is_multipart() {
        for child in part.children() {
            leaf_parts(child, out);
        }
    } else {
        out.push(part);
    }
}

fn describe_attachment(part: &MessagePart<'_>) -> Attachment {
    let content_type = part
        .content_type()
        .map(|ct| match ct.subtype() {
            Some(sub) => format!("{}/{}", ct.ctype(), sub),
            None => ct.ctype().to_string(),
        })
        .unwrap_or_else(|| "application/octet-stream".into())
        .to_ascii_lowercase();
    Attachment {
        name: part.attachment_name().map(String::from),
        content_type,
        size: part.decoded_len() as u64,
    }
}

fn structure_has_attachment(structure: &BodyStructure<'_>) -> bool {
    let leaf = |common: &BodyContentCommon<'_>| {
        let disposition = common.disposition.as_ref();
        let has_name = has_param(disposition.and_then(|d| d.params.as_ref()), "filename")
            || has_param(common.ty.params.as_ref(), "name");
        let is_image = common.ty.ty.eq_ignore_ascii_case("image");
        counts_as_attachment(disposition.map(|d| d.ty.as_ref()), has_name, is_image)
    };
    match structure {
        BodyStructure::Multipart { bodies, .. } => bodies.iter().any(structure_has_attachment),
        BodyStructure::Basic { common, .. }
        | BodyStructure::Text { common, .. }
        | BodyStructure::Message { common, .. } => leaf(common),
    }
}

/// Whether `params` holds `key`, including its RFC 2231 forms (`key*`, `key*0`, ...).
fn has_param(params: Option<&Vec<(Cow<'_, str>, Cow<'_, str>)>>, key: &str) -> bool {
    params.is_some_and(|params| {
        params.iter().any(|(k, _)| {
            let k = k.to_ascii_lowercase();
            k == key
                || k.strip_prefix(key)
                    .is_some_and(|rest| rest.starts_with('*'))
        })
    })
}

#[derive(Default)]
struct Headers {
    date: Option<String>,
    from: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    subject: Option<String>,
}

impl Headers {
    fn of(message: &Message<'_>) -> Self {
        Self {
            date: message
                .date()
                .filter(DateTime::is_valid)
                .map(|d| d.to_rfc3339()),
            from: message
                .from()
                .as_ref()
                .and_then(|list| addresses(list).into_iter().next()),
            to: message.to().as_ref().map(addresses).unwrap_or_default(),
            cc: message.cc().as_ref().map(addresses).unwrap_or_default(),
            subject: message.subject().map(String::from),
        }
    }
}

fn addresses(list: &AddressList<'_>) -> Vec<String> {
    list.mailboxes()
        .filter_map(|m| match (m.name(), m.address()) {
            (Some(name), Some(address)) => Some(format!("{name} <{address}>")),
            (None, Some(address)) => Some(address.to_string()),
            (Some(name), None) => Some(name.to_string()),
            (None, None) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_imap::imap_proto::{AttributeValue, Response};

    const HTML_MAX: usize = 512 * 1024;

    fn read(raw: &str) -> ReadOutput {
        extract(
            "id".into(),
            raw.as_bytes(),
            Some("2026-01-01T00:00:00+00:00".into()),
            20_000,
            HTML_MAX,
        )
        .unwrap()
    }

    const HEAD: &str = "From: Alice Example <alice@example.com>\r\nTo: bob@example.com, Carol <carol@example.com>\r\nSubject: =?UTF-8?Q?R=C3=A9union?=\r\nDate: Tue, 3 Mar 2026 10:00:00 +0100\r\n";

    #[test]
    fn plain_text_message() {
        let out = read(&format!(
            "{HEAD}Content-Type: text/plain; charset=utf-8\r\n\r\nHello Bob.\r\n"
        ));
        assert_eq!(out.body.trim_end(), "Hello Bob.");
        assert_eq!(
            out.from.as_deref(),
            Some("Alice Example <alice@example.com>")
        );
        assert_eq!(out.to, ["bob@example.com", "Carol <carol@example.com>"]);
        assert_eq!(out.subject.as_deref(), Some("Réunion"));
        assert_eq!(out.date.as_deref(), Some("2026-03-03T10:00:00+01:00"));
        assert!(!out.truncated && out.attachments.is_empty());
    }

    #[test]
    fn html_only_message_is_converted_with_link_targets() {
        let out = read(&format!(
            "{HEAD}Content-Type: text/html; charset=utf-8\r\n\r\n<html><head><style>p{{color:red}}</style></head><body><p>Please <b>verify</b> <a href=\"https://example.com/verify\">here</a>.</p><script>alert(1)</script></body></html>\r\n"
        ));
        assert!(out.body.contains("verify"), "{}", out.body);
        assert!(
            out.body.contains("https://example.com/verify"),
            "{}",
            out.body
        );
        for leaked in ["<p>", "<a ", "<b>", "color:red", "alert(1)"] {
            assert!(!out.body.contains(leaked), "{leaked} in {}", out.body);
        }
    }

    #[test]
    fn hostile_tables_do_not_fail_or_panic() {
        let cell = "<td rowspan=0 colspan=1000>x</td>".repeat(200);
        let html = format!(
            "<table><tr>{cell}</tr><tr><td><table><tr>{cell}</tr></table></td></tr></table><p>after</p>"
        );
        let out = read(&format!("{HEAD}Content-Type: text/html\r\n\r\n{html}\r\n"));
        assert!(out.body.contains("after"));
    }

    fn alternative(plain: &str, html: &str) -> String {
        format!(
            "{HEAD}Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n{plain}\r\n--b\r\nContent-Type: text/html\r\n\r\n{html}\r\n--b--\r\n"
        )
    }

    #[test]
    fn alternative_prefers_the_html_part_as_markdown() {
        let out = read(&alternative(
            "Plain version",
            r#"<h1>News</h1><p>Some <b>bold</b> text, <a href="https://a.example/x">a link</a> and <a href="https://b.example/y?q=1">another</a>.</p><ul><li>one</li><li>two</li></ul>"#,
        ));
        assert!(!out.body.contains("Plain version"), "{}", out.body);
        for expected in [
            "# News",
            "**bold**",
            "[a link](https://a.example/x)",
            "[another](https://b.example/y?q=1)",
            "- one\n- two",
        ] {
            assert!(
                out.body.contains(expected),
                "{expected:?} not in {}",
                out.body
            );
        }
    }

    /// Whether the character at byte `i` is escaped by an odd run of backslashes.
    fn escaped_at(body: &str, i: usize) -> bool {
        body[..i].chars().rev().take_while(|&c| c == '\\').count() % 2 == 1
    }

    /// True if no `<` in `body` can open an HTML tag in a Markdown renderer.
    fn no_raw_html(body: &str) -> bool {
        body.match_indices('<')
            .all(|(i, _)| escaped_at(body, i) || !opens_html(&body[i + 1..]))
    }

    #[test]
    fn only_a_less_than_that_can_start_html_counts() {
        // CommonMark 0.31, 6.6 (raw HTML) and 6.5 (autolinks); Unicode whitespace too, which
        // markdown-it accepts after a tag name.
        for html in [
            "a>",
            "a href=x>",
            "br/>",
            "div",
            "a\nhref=x>",
            "x-1 y>",
            "div\u{a0}>",
            "img\u{3000}src=x>",
            "/p>",
            "!-- c -->",
            "!DOCTYPE html>",
            "![CDATA[x]]>",
            "?php ?>",
        ] {
            assert!(opens_html(html), "<{html}");
        }
        for text in [
            "https://e.example/a b>",
            "alice@example.com>",
            "mailto:a@e.example>",
            "3",
            " a>",
            "é>",
            "a:b>",
            "",
        ] {
            assert!(!opens_html(text), "<{text}");
        }
    }

    #[test]
    fn link_destinations_and_autolinks_are_left_intact() {
        let out = read(&alternative(
            "plain",
            r#"<p><a href="https://maps.example/?q=1 Main St, Town">map</a></p>"#,
        ));
        assert!(
            out.body
                .contains("[map](<https://maps.example/?q=1 Main St, Town>)"),
            "{}",
            out.body
        );
        let plain = read(&format!(
            "{HEAD}Content-Type: text/plain\r\n\r\nWrite to <alice@example.com> or see <https://e.example/b>\r\n"
        ));
        assert_eq!(
            plain.body.trim_end(),
            "Write to <alice@example.com> or see <https://e.example/b>"
        );
    }

    /// True if no `![` in `body` can start an image in a Markdown renderer.
    fn no_image_syntax(body: &str) -> bool {
        body.match_indices("![").all(|(i, _)| escaped_at(body, i))
    }

    #[test]
    fn images_become_alt_text_without_their_url() {
        let out = read(&alternative(
            "plain",
            r#"<p>Hi</p><img src="https://t.example/p.gif" alt="Logo"><img src="https://t.example/q.gif"><a href="https://c.example/"><img src="https://t.example/r.gif" alt="Ban]ner<b>"></a><p>!<img alt="x">(https://w.example/w)</p><noscript><img src="https://t.example/n.gif" alt="NoJs"></noscript><iframe src="https://t.example/f"><img src="https://t.example/i.gif"></iframe>"#,
        ));
        assert!(out.body.contains("[image: Logo]"), "{}", out.body);
        assert!(out.body.contains("[image: Ban ner b]"), "{}", out.body);
        assert!(out.body.contains("[image: NoJs]"), "{}", out.body);
        assert!(!out.body.contains("t.example"), "{}", out.body);
        assert!(no_image_syntax(&out.body), "{}", out.body);
    }

    #[test]
    fn the_mail_keeps_its_own_characters_outside_code() {
        let out = read(&alternative(
            "plain",
            r#"<p>R&amp;D costs $100 * 2, ref ABC_123_X, write to first_last@example.com. 1. # ~x~</p>
<p><a href="https://cal.example/add?start=1&amp;end=2">Add</a> <a href="https://en.example/wiki/Foo_(bar)">wiki</a> <a href="https://e.example/t" title="say &quot;hi&quot; `now">t</a></p>
<p>Inline <code>a\*b_c</code> code.</p><pre><code>C:\\Users \*x\* _y_</code></pre><pre>bare \*pre\*</pre>
<table><tr><th>a|b</th><th>c</th></tr><tr><td>x_y</td><td>z</td></tr></table>
<ul><li><pre>in \*list\*</pre></li></ul><p>after R&amp;D_x</p>"#,
        ));
        for expected in [
            "R&D costs $100 * 2, ref ABC_123_X, write to first_last@example.com. 1. # ~x~",
            "[Add](https://cal.example/add?start=1&end=2)",
            "[wiki](https://en.example/wiki/Foo_(bar))",
            r#"[t](https://e.example/t "say \"hi\" `now")"#,
            r"`a\*b_c`",
            r"C:\\Users \*x\* _y_",
            r"bare \*pre\*",
            r"| a\|b |",
            "| x_y |",
            r"in \*list\*",
            "after R&D_x",
        ] {
            assert!(
                out.body.contains(expected),
                "{expected:?} not in {}",
                out.body
            );
        }
    }

    #[test]
    fn no_raw_html_script_or_css_survives() {
        let out = read(&alternative(
            "plain",
            r#"<html><head><title>T</title><style>p{color:red}</style></head><body><p><span style="color:blue">styled</span></p><script>alert(1)</script><table><tr><td>cell</td></tr></table><p>&lt;img src="https://t.example/x"&gt;</p></body></html>"#,
        ));
        assert!(
            out.body.contains("styled") && out.body.contains("cell"),
            "{}",
            out.body
        );
        for leaked in ["color:", "alert(1)"] {
            assert!(!out.body.contains(leaked), "{leaked} in {}", out.body);
        }
        assert!(no_raw_html(&out.body), "{}", out.body);
    }

    #[test]
    fn markdown_written_in_the_mail_stays_inert() {
        let html = read(&alternative(
            "plain",
            "<p>![x](https://e.example/a) and [y](https://e.example/b)</p>",
        ));
        assert!(no_image_syntax(&html.body), "{}", html.body);
        assert_eq!(
            html.body.trim_end(),
            "!\\[x](https://e.example/a) and [y](https://e.example/b)"
        );
        let plain = read(&format!(
            "{HEAD}Content-Type: text/plain\r\n\r\nSee ![x](https://e.example/a) now\r\n"
        ));
        assert_eq!(plain.body.trim_end(), "See !\\[x](https://e.example/a) now");
    }

    #[test]
    fn raw_html_cannot_reach_the_body_by_any_route() {
        let tag = r#"&lt;img src="https://t.example/x.gif"&gt;"#;
        let routes = [
            // htmd copies <pre> text as is.
            read(&alternative(
                "plain",
                &format!("<p>Hello</p><pre>{tag}</pre>"),
            )),
            // The flatten fallback copies text as is.
            read(&alternative(
                "plain",
                &format!("{}top {tag}", "<b>".repeat(300)),
            )),
            // Plain parts are returned as they are.
            read(&format!(
                "{HEAD}Content-Type: text/plain\r\n\r\nHi <img src=\"https://t.example/x.gif\"> <!-- c --> </p>\r\n"
            )),
        ];
        for out in &routes {
            assert!(no_raw_html(&out.body), "{}", out.body);
            assert!(out.body.contains("img src"), "{}", out.body);
        }
        // A code span cut open by max_chars no longer protects what is inside it.
        let html = format!("<p>{}</p><p><code>{tag}</code></p>", "a".repeat(30));
        let raw = alternative("plain", &html);
        let cut = extract("id".into(), raw.as_bytes(), None, 50, HTML_MAX).unwrap();
        assert!(cut.truncated && cut.body.contains("<img"), "{}", cut.body);
        assert!(no_raw_html(&cut.body), "{}", cut.body);
        // A cut can also end a body inside a tag name that only the cut makes HTML.
        let raw = format!(
            "{HEAD}Content-Type: text/plain\r\n\r\nHi <script:x> <iframe@b> <pre< <div\u{a0}> end\r\n"
        );
        for max in 1..60 {
            let cut = extract("id".into(), raw.as_bytes(), None, max, HTML_MAX).unwrap();
            assert!(no_raw_html(&cut.body), "max_chars {max}: {}", cut.body);
            assert!(
                cut.body.chars().count() <= max,
                "max_chars {max}: {}",
                cut.body
            );
        }
        // Escapes count toward max_chars.
        let raw = format!(
            "{HEAD}Content-Type: text/plain\r\n\r\n{}\r\n",
            "</".repeat(50)
        );
        let cut = extract("id".into(), raw.as_bytes(), None, 30, HTML_MAX).unwrap();
        assert_eq!(cut.body.chars().count(), 30, "{}", cut.body);
        assert!(no_raw_html(&cut.body), "{}", cut.body);
    }

    #[test]
    fn a_link_after_an_exclamation_mark_stays_a_link() {
        let out = read(&alternative(
            "plain",
            r#"<p>Hello!<a href="https://e.example/t">there</a></p>"#,
        ));
        assert!(
            out.body.contains("\\![there](https://e.example/t)"),
            "{}",
            out.body
        );
        assert!(no_image_syntax(&out.body), "{}", out.body);
    }

    #[test]
    fn each_html_part_is_converted_on_its_own() {
        // The first part leaves a comment open; it must not swallow the second part.
        let out = read(&format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>First <a href=\"https://one.example/\">one</a></p><!-- open\r\n--m\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>Second <a href=\"https://two.example/\">two</a></p>\r\n--m--\r\n"
        ));
        assert_eq!(
            out.body,
            "First [one](https://one.example/)\n\nSecond [two](https://two.example/)"
        );
    }

    #[test]
    fn plain_parts_outside_an_alternative_are_kept_in_order() {
        // A list footer after the alternative, and a plain body before an inline HTML part.
        let footer = read(&format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nPlain side\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>HTML side</p>\r\n--b--\r\n--m\r\nContent-Type: text/plain\r\n\r\nList footer\r\n--m--\r\n"
        ));
        assert_eq!(footer.body.trim_end(), "HTML side\n\nList footer");
        let mixed = read(&format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nHello, see below.\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>A <b>snippet</b></p>\r\n--m--\r\n"
        ));
        assert_eq!(mixed.body.trim_end(), "Hello, see below.\n\nA **snippet**");
    }

    #[test]
    fn flattened_text_keeps_blocks_and_cells_apart() {
        let deep = "<b>".repeat(MAX_HTML_DEPTH);
        let out = read(&alternative(
            "plain",
            &format!("{deep}<table><tr><td>Name</td><td>Value</td></tr></table><div>a</div>b"),
        ));
        let lines: Vec<_> = out.body.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["Name", "Value", "a", "b"]);
    }

    #[test]
    fn html_without_text_of_its_own_gives_way_to_plain() {
        for html in [
            r#"<img src="https://t.example/banner.png">"#,
            // Alt text, link targets and invisible characters are not text of its own.
            r#"<a href="https://c.example/"><img alt="Spring sale"></a><img alt="Shop now">&zwnj;&nbsp;"#,
        ] {
            let out = read(&alternative("The plain text", html));
            assert_eq!(out.body.trim_end(), "The plain text", "{html}");
        }
        // Without a plain side, the image labels are all there is.
        let only = read(&format!(
            "{HEAD}Content-Type: text/html\r\n\r\n<img alt=\"Spring sale\">\r\n"
        ));
        assert_eq!(only.body, "[image: Spring sale]");
    }

    #[test]
    fn html_cut_by_the_budget_gives_way_to_plain() {
        let raw = alternative(
            "The whole plain text",
            &format!("<p>{}</p>", "x".repeat(100)),
        );
        let out = extract("id".into(), raw.as_bytes(), None, 20_000, 50).unwrap();
        assert_eq!(
            (out.body.trim_end(), out.truncated),
            ("The whole plain text", false)
        );
    }

    /// Runs `f` on a thread with tokio's default blocking-thread stack (2 MiB), so a
    /// recursion that would overflow there aborts this test binary instead of passing.
    fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn hostile_depth_is_flattened_instead_of_overflowing_the_stack() {
        // 100 000 unclosed <b> parse into a tree 100 000 levels deep, within the byte budget.
        let html = format!("<p>top</p>{}deep text", "<b>".repeat(100_000));
        let raw = format!("{HEAD}Content-Type: text/html\r\n\r\n{html}\r\n");
        let out = on_small_stack(move || {
            extract("id".into(), raw.as_bytes(), None, 20_000, HTML_MAX).unwrap()
        });
        assert!(
            out.body.contains("top") && out.body.contains("deep text"),
            "{}",
            out.body
        );
        assert!(!out.truncated);
    }

    #[test]
    fn the_depth_limit_is_exact_and_safe_on_a_small_stack() {
        // document > html > body > div × n > a > text: the text sits at depth n + 4.
        let nested = |n: usize| {
            format!(
                r#"{}<a href="https://e.example/z">x</a>{}"#,
                "<div>".repeat(n),
                "</div>".repeat(n)
            )
        };
        let at_limit = nested(MAX_HTML_DEPTH - 4);
        let over = nested(MAX_HTML_DEPTH - 3);
        // <code> costs htmd the most stack per level (about 400 levels fit in a debug build).
        let code = format!("{}x", "<code>".repeat(MAX_HTML_DEPTH - 3));
        let (at_limit, over, code) = on_small_stack(move || {
            (
                html_to_markdown(&at_limit),
                html_to_markdown(&over),
                html_to_markdown(&code),
            )
        });
        assert!(at_limit.0.contains("[x](https://e.example/z)"));
        assert_eq!(over, ("x".into(), true));
        assert!(code.0.contains('x'));
    }

    #[test]
    fn html_cut_inside_a_tag_or_a_character_is_still_valid() {
        let html = format!(
            "<p>{}</p><a href=\"https://e.example/long\">tail</a>",
            "é".repeat(50)
        );
        let raw = format!("{HEAD}Content-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n");
        for budget in [8, 9, 60, 105, 115] {
            let out = extract("id".into(), raw.as_bytes(), None, 20_000, budget).unwrap();
            assert!(out.truncated, "budget {budget}");
            assert!(no_raw_html(&out.body), "budget {budget}: {}", out.body);
        }
    }

    #[test]
    fn attachments_are_described_not_inlined() {
        let out = read(&format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: text/html\r\n\r\n<p>See the report</p><img src=\"cid:logo\">\r\n--r\r\nContent-Type: image/png; name=logo.png\r\nContent-Disposition: inline; filename=logo.png\r\nContent-ID: <logo>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--r--\r\n--m\r\nContent-Type: application/pdf; name=\"report.pdf\"\r\nContent-Disposition: attachment; filename=\"report.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJcfsj6IK\r\n--m--\r\n"
        ));
        assert!(out.body.contains("See the report"));
        assert!(!out.body.contains("JVBERi0"));
        assert_eq!(
            out.attachments,
            [Attachment {
                name: Some("report.pdf".into()),
                content_type: "application/pdf".into(),
                size: 15
            }]
        );
    }

    #[test]
    fn non_utf8_charset_is_decoded() {
        let mut raw = format!("{HEAD}Content-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit\r\n\r\n").into_bytes();
        raw.extend_from_slice(b"caf\xe9 cr\xe8me\r\n");
        let out = extract("id".into(), &raw, None, 100, HTML_MAX).unwrap();
        assert_eq!(out.body.trim_end(), "café crème");
    }

    #[test]
    fn date_falls_back_to_internal_date() {
        let no_date = "From: a@example.com\r\nSubject: x\r\n\r\nbody\r\n";
        assert_eq!(
            read(no_date).date.as_deref(),
            Some("2026-01-01T00:00:00+00:00")
        );
        let bad_date = "From: a@example.com\r\nDate: not a date\r\n\r\nbody\r\n";
        assert_eq!(
            read(bad_date).date.as_deref(),
            Some("2026-01-01T00:00:00+00:00")
        );
    }

    #[test]
    fn truncation_counts_characters() {
        assert_eq!(truncate_chars("héllo".into(), 5), ("héllo".into(), false));
        assert_eq!(truncate_chars("héllo".into(), 9), ("héllo".into(), false));
        assert_eq!(truncate_chars("héllo".into(), 2), ("hé".into(), true));
        assert_eq!(truncate_chars("☕☕☕".into(), 1), ("☕".into(), true));
        assert_eq!(truncate_chars(String::new(), 1), (String::new(), false));
        let out = extract(
            "id".into(),
            format!("{HEAD}\r\n{}", "é".repeat(100)).as_bytes(),
            None,
            10,
            HTML_MAX,
        )
        .unwrap();
        assert_eq!((out.body.chars().count(), out.truncated), (10, true));
    }

    #[test]
    fn blank_plain_alternative_falls_back_to_html() {
        let out = read(&format!(
            "{HEAD}Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n \r\n--b\r\nContent-Type: text/html\r\n\r\n<p>The real content</p>\r\n--b--\r\n"
        ));
        assert!(out.body.contains("The real content"), "{:?}", out.body);
    }

    #[test]
    fn html_beyond_the_budget_is_cut_before_conversion() {
        // Deep nesting makes conversion slow; only the first `html_max_bytes` are converted.
        let html = format!(
            "<p>start marker</p>{}<p>end marker</p>",
            "<div>".repeat(200_000)
        );
        let raw = format!("{HEAD}Content-Type: text/html\r\n\r\n{html}\r\n");
        let out = extract("id".into(), raw.as_bytes(), None, 20_000, 16 * 1024).unwrap();
        assert!(out.body.contains("start marker"));
        assert!(!out.body.contains("end marker"));
        assert!(out.truncated);
        // Within the budget nothing is cut.
        let small = format!("{HEAD}Content-Type: text/html\r\n\r\n<p>short</p>\r\n");
        let out = extract("id".into(), small.as_bytes(), None, 20_000, 16 * 1024).unwrap();
        assert!(!out.truncated);
    }

    #[test]
    fn named_inline_files_count_but_inline_images_do_not() {
        assert!(counts_as_attachment(Some("attachment"), false, true));
        assert!(counts_as_attachment(Some("inline"), true, false));
        assert!(!counts_as_attachment(Some("inline"), true, true));
        assert!(!counts_as_attachment(Some("inline"), false, false));
        assert!(counts_as_attachment(None, true, true));
        assert!(!counts_as_attachment(None, false, false));
        // Apple Mail style: the PDF is marked inline but is a real attachment.
        let out = read(&format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n--m\r\nContent-Type: application/pdf; name=\"q3.pdf\"\r\nContent-Disposition: inline; filename=\"q3.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJcfsj6IK\r\n--m--\r\n"
        ));
        assert_eq!(out.attachments.len(), 1);
        assert_eq!(out.attachments[0].name.as_deref(), Some("q3.pdf"));
    }

    #[test]
    fn search_and_read_judge_the_same_parts() {
        // Inline audio (Apple Mail voice memo) and a named image without disposition: both
        // count on both sides; an inline image does not count on either side.
        let raw = format!(
            "{HEAD}Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nHi\r\n--m\r\nContent-Type: audio/mpeg; name=memo.mp3\r\nContent-Disposition: inline; filename=memo.mp3\r\nContent-Transfer-Encoding: base64\r\n\r\nSUQz\r\n--m\r\nContent-Type: image/jpeg; name=photo.jpg\r\nContent-Transfer-Encoding: base64\r\n\r\n/9j/\r\n--m\r\nContent-Type: image/png; name=logo.png\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\niVBO\r\n--m--\r\n"
        );
        let names: Vec<_> = read(&raw)
            .attachments
            .into_iter()
            .map(|a| a.name.unwrap_or_default())
            .collect();
        assert_eq!(names, ["memo.mp3", "photo.jpg"]);

        let structure = |parts: &str| {
            format!(
                r#"* 9 FETCH (UID 9 BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "US-ASCII") NIL NIL "7BIT" 2 1 NIL NIL NIL){parts} "MIXED" ("BOUNDARY" "m") NIL NIL))"#
            )
        };
        let audio = r#"("AUDIO" "MPEG" ("NAME" "memo.mp3") NIL NIL "BASE64" 4 NIL ("INLINE" ("FILENAME" "memo.mp3")) NIL)"#;
        let photo = r#"("IMAGE" "JPEG" ("NAME" "photo.jpg") NIL NIL "BASE64" 4 NIL NIL NIL)"#;
        let logo =
            r#"("IMAGE" "PNG" ("NAME" "logo.png") NIL NIL "BASE64" 4 NIL ("INLINE" NIL) NIL)"#;
        assert!(has_attachments(&structure(audio)));
        assert!(has_attachments(&structure(photo)));
        assert!(!has_attachments(&structure(logo)));
    }

    fn has_attachments(fetch_line: &str) -> bool {
        let line = format!("{}\r\n", fetch_line.trim_end());
        let (_, response) = Response::parse(line.as_bytes()).expect("valid FETCH line");
        let Response::Fetch(_, attributes) = response else {
            panic!("not a FETCH")
        };
        let structure = attributes
            .iter()
            .find_map(|a| match a {
                AttributeValue::BodyStructure(s) => Some(s),
                _ => None,
            })
            .expect("a BODYSTRUCTURE");
        structure_has_attachment(structure)
    }

    #[test]
    fn bodystructure_attachment_rule() {
        // Gmail-style: alternative text+html, plus a PDF attachment.
        let with_pdf = r#"* 1 FETCH (UID 1 BODYSTRUCTURE ((("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("TEXT" "HTML" ("CHARSET" "UTF-8") NIL NIL "7BIT" 40 1 NIL NIL NIL) "ALTERNATIVE" ("BOUNDARY" "a") NIL NIL)("APPLICATION" "PDF" ("NAME" "report.pdf") "<f_1>" NIL "BASE64" 1000 NIL ("ATTACHMENT" ("FILENAME" "report.pdf")) NIL) "MIXED" ("BOUNDARY" "m") NIL NIL))
"#;
        let inline_image = r#"* 2 FETCH (UID 2 BODYSTRUCTURE (("TEXT" "HTML" ("CHARSET" "UTF-8") NIL NIL "7BIT" 40 1 NIL NIL NIL)("IMAGE" "PNG" ("NAME" "logo.png") "<logo>" NIL "BASE64" 100 NIL ("INLINE" ("FILENAME" "logo.png")) NIL) "RELATED" ("BOUNDARY" "r") NIL NIL))
"#;
        let plain = r#"* 3 FETCH (UID 3 BODYSTRUCTURE ("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL))
"#;
        let inline_pdf = r#"* 4 FETCH (UID 4 BODYSTRUCTURE (("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "q3.pdf") NIL NIL "BASE64" 1000 NIL ("INLINE" ("FILENAME" "q3.pdf")) NIL) "MIXED" ("BOUNDARY" "m") NIL NIL))
"#;
        assert!(has_attachments(with_pdf));
        assert!(!has_attachments(inline_image));
        assert!(!has_attachments(plain));
        assert!(has_attachments(inline_pdf));
    }

    #[test]
    fn summary_from_header_fields() {
        let header = format!("{HEAD}\r\n");
        let s = summary("id".into(), Some(header.as_bytes()), false, None, None);
        assert_eq!(s.subject.as_deref(), Some("Réunion"));
        assert_eq!(s.from.as_deref(), Some("Alice Example <alice@example.com>"));
        assert!(s.unread && !s.has_attachments);
        let missing = summary(
            "id".into(),
            None,
            true,
            None,
            Some("2026-01-01T00:00:00+00:00".into()),
        );
        assert_eq!(missing.date.as_deref(), Some("2026-01-01T00:00:00+00:00"));
        assert!(!missing.unread);
    }
}
