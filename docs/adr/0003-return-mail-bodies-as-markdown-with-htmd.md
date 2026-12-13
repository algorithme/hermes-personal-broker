---
adr: 3
title: Return mail bodies as Markdown, converted from HTML with htmd behind a depth guard
type: technology
status: accepted
date: 2026-12-13
deciders: [Olivier Morel]
supersedes: null
superseded-by: null
depends-on: [1]
tags: [mail, html, markdown, security]
---

# ADR-0003: Return mail bodies as Markdown, converted from HTML with htmd behind a depth guard

## TL;DR

`read` returns the body as Markdown. The HTML part is converted with htmd 0.7: links become numbered
reference footnotes, images become their alt text only, and htmd's backslash escapes are removed so the
agent reads the mail's own characters. Otherwise the plain part is used as is. A tree deeper than 256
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

Prefer the HTML part, and fall back to the plain part when there is none or it converts to blank text.
Parse once with htmd's `html_to_tree` and measure the depth iteratively. At or under `MAX_HTML_DEPTH`
(256), convert with htmd 0.7:
- `LinkStyle::Referenced` with `Full` references, in pure translation mode;
- `script`, `style`, `head`, `template` and `iframe` skipped, and scripting off, so `<noscript>`
  content is parsed as markup;
- `img` rendered as `[image: alt]`, with no URL;
- all HTML parts converted together, so footnote numbers don't repeat;
- htmd's backslash escapes removed again outside code spans and fenced blocks (`R&D`, not `R\&D`; a
  footnote URL with `&b=2`, not `\&b=2`), except `\|` in table cells, `\"` in link titles and `\!`
  before a link. The reader is an agent reading raw text, and copied addresses and URLs must be right.

Above 256, flatten the same tree to text iteratively. A final pass over the whole body puts a backslash
before every `[` that follows an unescaped `!` and before every unescaped `<` that could open a tag
(CommonMark raw HTML: `</`, `<!`, `<?`, or a tag name followed by `/`, `>`, the end of the text or any
character that is not visible ASCII, since renderers disagree on Unicode whitespace). Autolinks and
htmd's `<…>` link destinations are left alone. The pass runs after the `max_chars` cut, because a cut
can turn `<script:x>` into `<script`.
This covers the routes htmd's own escaping doesn't: `<pre>` text, the flattened fallback, plain parts,
and a code span cut open by `max_chars`. The HTML byte budget stays, and html2text is removed.

## Rationale

- **html2text with a custom Markdown decorator.** Why not: it needs no new dependency and is already
  iterative, but its decorators produce Markdown-like text (no fenced code, tables as text). htmd's
  fidelity was preferred.
- **Plain part first, as before.** Why not: most mail carries both parts, so most bodies would stay
  plain and lose their link targets.
- **Inline links `[text](url)`.** Why not: footnotes keep the prose readable and put every URL in one
  visible list.
- **Inline images `![alt](src)`.** Why not: any client that renders the output would fetch tracking
  pixels and injected exfiltration URLs.
- **Keep htmd's CommonMark escapes.** Why not: a Markdown viewer hides them, but the agent reads the raw
  text, so `first\_last@example.com` and `…?a=1\&b=2` come out wrong when copied.
- **Unescape only the footnote URLs.** Why not: addresses, amounts and references in the text would stay
  escaped.
- **A bigger thread stack instead of a depth guard.** Why not: it only moves the cliff, and the sender
  controls the depth.

## Consequences

**Positive:**
- Bodies keep their structure and their links.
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
- The footnote list sits at the end, so a body cut at `max_chars` can lose its link targets.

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
