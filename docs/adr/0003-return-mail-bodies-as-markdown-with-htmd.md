---
adr: 3
title: Return mail bodies as Markdown, converted from HTML with htmd behind a depth guard
type: technology
status: implemented
date: 2026-12-13
deciders: [Olivier Morel]
supersedes: null
superseded-by: null
depends-on: [1]
tags: [mail, html, markdown, security]
---

# ADR-0003: Return mail bodies as Markdown, converted from HTML with htmd behind a depth guard

## TL;DR

`read` returns the body as Markdown. Each HTML part is converted on its own with htmd 0.7: links stay
inline as `[text](url)`, images become their alt text only, and htmd's backslash escapes are removed so
the agent reads the mail's own characters. Plain parts are used as they are, and the plain side of an
alternative replaces an HTML side that was cut or has no text of its own. A tree deeper than 256
elements is flattened to text instead, because htmd recurses and a stack overflow kills the broker.

## Context

The agent reads mail better as Markdown than as flattened text: links stay attached to their words, and
headings and lists survive. Mail is hostile input. Its HTML can nest without limit, and anything that
renders the agent's output as Markdown fetches any image URL in it, telling the sender the mail was
opened. htmd walks the DOM recursively with no depth limit. On tokio's 2 MiB thread stack it aborts the
whole process at about 1200–1400 levels in a release build, and 400–550 in a debug build (`<code>` costs
the most). `spawn_blocking` cannot contain a stack overflow. On deep input the cost is in html5ever's parse, which is quadratic in nesting depth: 512 KiB of
unclosed `<div>` or nested lists costs about 11–14 s with htmd and 13–21 s with html2text (release
build). `BROKER_HTML_MAX_BYTES` already bounds that, below the 30 s call timeout.

## Decision

Use the HTML side of an alternative, and the plain side instead when the HTML side was cut by the byte
budget or has no text of its own (no letter or digit outside alt text and link targets) while the plain
side has some. Keep parts outside an alternative in their order, plain ones as they are. Parse each HTML
part on its own with htmd's `html_to_tree`, so unclosed markup in one cannot hide the next, and measure
the depth iteratively. At or under `MAX_HTML_DEPTH` (256), convert with htmd 0.7:
- `LinkStyle::Inlined`, in pure translation mode;
- `script`, `style`, `head`, `template` and `iframe` skipped, and scripting off, so `<noscript>`
  content is parsed as markup;
- `img` rendered as `[image: alt]`, with no URL;
- htmd's backslash escapes removed again outside code spans and fenced blocks (`R&D`, not `R\&D`; a
  link URL with `&b=2`, not `\&b=2`), except `\|` in table cells, `\"` in link titles and `\!`
  before a link. A backtick in a link's destination or title is literal, not code. The reader is an
  agent reading raw text, and copied addresses and URLs must be right.

Above 256, flatten the same tree to text iteratively. A final pass over the whole body puts a backslash
before every `[` that follows an unescaped `!` and before every unescaped `<` that could open a tag
(CommonMark raw HTML: `</`, `<!`, `<?`, or a tag name followed by `/`, `>`, the end of the text or any
character that is not visible ASCII, since renderers disagree on Unicode whitespace). Autolinks and
htmd's `<…>` link destinations that start with a scheme are left alone. The pass runs before the
`max_chars` cut, so its escapes count toward it. A cut can still turn `<script:x>` into `<script`; the
body is then cut one character shorter, to make room for that escape.
This covers the routes htmd's own escaping doesn't: `<pre>` text, the flattened fallback, plain parts,
and a code span cut open by `max_chars`. The HTML byte budget stays, and html2text is removed.

## Rationale

- **html2text with a custom Markdown decorator.** Why not: it needs no new dependency and is already
  iterative, but its decorators produce Markdown-like text (no fenced code, tables as text). htmd's
  fidelity was preferred.
- **Plain part first, as before.** Why not: most mail carries both parts, so most bodies would stay
  plain and lose their link targets.
- **Numbered reference footnotes (`LinkStyle::Referenced`)**, the first version of this decision. Why
  not: the list sits after the whole body, so a body over the 50000-character `max_chars` cap loses
  every link target; one numbering across parts forces all HTML parts into one parse, where unclosed
  markup in one hides the next; and mail text such as `[1]: url` becomes a definition that overrides a
  real footnote.
- **Inline images `![alt](src)`.** Why not: any client that renders the output would fetch tracking
  pixels and injected exfiltration URLs.
- **Keep htmd's CommonMark escapes.** Why not: a Markdown viewer hides them, but the agent reads the raw
  text, so `first\_last@example.com` and `…?a=1\&b=2` come out wrong when copied.
- **Unescape only the link URLs.** Why not: addresses, amounts and references in the text would stay
  escaped.
- **A bigger thread stack instead of a depth guard.** Why not: it only moves the cliff, and the sender
  controls the depth.

## Consequences

**Positive:**
- Bodies keep their structure, and each link sits next to its words.
- No image and no raw HTML can render from mail content, whatever path the text took.
- Hostile nesting degrades to plain text instead of crashing the broker.

**Negative:**
- A new dependency on the path that parses hostile mail.
- Mail nested deeper than 256 levels loses its formatting.
- Parsing stays quadratic in nesting depth. This predates the change and the byte budget bounds it.
- Text that looks like Markdown (`*x*`, `1.`, `# `, `[y](url)`), in plain parts and now in converted HTML
  too, shows as formatting or as a link in a Markdown viewer.
- A tag-like `<` shows up as `\<` in plain-text mail (e.g. `\<div>`), and inside code.
- `<pre>` text is exact only in a fenced block. In a table cell, heading, emphasis or link text htmd
  writes it unfenced and it loses the mail's backslashes before punctuation. Links and bold inside a
  bare `<pre>` show as Markdown syntax inside its fence.
- Long tracking URLs sit in the text and use up `max_chars`; a cut can end inside the last link's URL.
- A URL with an unbalanced `)` reads right as raw text but ends early in a Markdown renderer, because
  its escape is removed.
- An HTML side whose only text is a preheader or a "view online" link still wins over a fuller plain
  side.
- A scheme-less link destination with a space (`<track/a b>`) gets a `\` before its `<`; a relative URL
  in mail leads nowhere anyway.

**Risks:**
- An htmd upgrade could add recursion or change its escaping. Re-run the depth and image tests after any
  upgrade.
- 256 must stay well under the overflow depth on tokio's 2 MiB blocking threads, debug builds included.

## Agent guidance

Never call htmd's `convert` on a string, or on a tree whose depth has not been checked against
`MAX_HTML_DEPTH`. Keep every walk over a parsed tree iterative. Every body must go through the final
`neutralize` pass, whichever path produced it, and `unescape` runs only on htmd's output, before
`neutralize`; keep the raw-HTML and image tests passing.

## References

- Approved plan: `docs/plans/multi-account-mail-tools.md` (PR M)
- Code: `src/message.rs`
- ADR-0001 (its stack named html2text)
- htmd 0.7 `src/dom_walker.rs` (the recursive walk)

## Revision History

| Date | Change | By |
|---|---|---|
| 2026-12-13 | Created | Olivier Morel |
| 2026-12-13 | Inline links instead of footnotes; the plain side replaces an HTML side that was cut or has no text; parts kept in order, each HTML part converted on its own; escapes count toward `max_chars` (after an ultrareview of the branch) | Olivier Morel |
| 2026-12-13 | Implemented: shipped in PR #5 (https://github.com/algorithme/hermes-personal-broker/pull/5) | Olivier Morel |
