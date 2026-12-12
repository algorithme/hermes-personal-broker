//! Turns fetched IMAP data into tool results: header summaries for `search`, and plain-text
//! bodies plus attachment descriptions for `read`. Pure functions; no network, no rendering.

use std::borrow::Cow;

use async_imap::imap_proto::{BodyContentCommon, BodyStructure};
use mail_parser::{AddressList, DateTime, Message, MessageParser, MessagePart, PartKind};

use crate::tools::{Attachment, BrokerError, MessageSummary, ReadOutput};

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

/// Builds the `read` result from the raw message. The body is the non-blank text/plain body
/// parts, or failing that the HTML body parts converted to text. At most `html_max_bytes` of
/// HTML is converted (conversion cost grows with nesting depth, and hostile mail can nest
/// deeply), and the result is cut at `max_chars` characters; `truncated` reports either cut.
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

    // mail-parser copies an HTML part into the text body when there is no plain one, and
    // `text()` of an HTML part is raw HTML, so filter by kind. A blank plain alternative
    // next to a real HTML part counts as no plain part.
    let plain: Vec<String> = root
        .text_body()
        .filter(|p| matches!(p.kind(), PartKind::Text))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .filter(|t| !t.trim().is_empty())
        .collect();
    let mut html_cut = false;
    let body = if plain.is_empty() {
        let mut budget = html_max_bytes;
        let mut texts = Vec::new();
        for html in root
            .html_body()
            .filter(|p| matches!(p.kind(), PartKind::Html))
            .filter_map(|p| p.text())
        {
            let end = html.floor_char_boundary(budget.min(html.len()));
            html_cut |= end < html.len();
            budget -= end;
            if end > 0 {
                texts.push(html_to_text(&html[..end]));
            }
        }
        texts.join("\n")
    } else {
        plain.join("\n")
    };
    let (body, chars_cut) = truncate_chars(body, max_chars);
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

/// HTML to plain text. html2text never fetches anything; links are kept as text footnotes.
fn html_to_text(html: &str) -> String {
    html2text::config::plain()
        .allow_width_overflow()
        .raw_mode(true)
        .string_from_read(html.as_bytes(), 100)
        .unwrap_or_default()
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

    #[test]
    fn alternative_prefers_the_plain_part() {
        let out = read(&format!(
            "{HEAD}Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nPlain version\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>HTML version</p>\r\n--b--\r\n"
        ));
        assert!(out.body.contains("Plain version"));
        assert!(!out.body.contains("HTML version"));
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
