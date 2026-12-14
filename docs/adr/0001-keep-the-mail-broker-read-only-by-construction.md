---
adr: 1
title: Keep the mail broker read-only by construction
type: technology
status: superseded
date: 2026-12-10
deciders: [Olivier Morel]
supersedes: null
superseded-by: 4
depends-on: []
tags: [security, imap, read-only]
---

# ADR-0001: Keep the mail broker read-only by construction

## TL;DR

The broker can only read mail: it speaks IMAP using only LOGIN, LIST, EXAMINE, UID SEARCH
(terms as literals) and UID FETCH with BODY.PEEK, has no SMTP dependency or write path, and
`read` only opens INBOX or the `\All` mailbox.

## Context

Hermes Agent reads untrusted mail, and anyone can send mail written to manipulate an AI model.
The assistant must be unable to send, change or delete mail even if it is tricked, so the
guarantee cannot rest on a prompt. The broker is the only holder of the Gmail app password.
Later stages (drafts, archive, labels) will need write commands, so the boundary has to be
explicit.

## Decision

Enforce read-only at the protocol level: open mailboxes with EXAMINE and fetch with BODY.PEEK;
send every search term as a length-prefixed IMAP literal through one hand-written exchange
(`imap::uid_search`, the only raw-command path); carry no SMTP crate; accept `read` ids only for
INBOX or the special-use `\All` mailbox. Stack: async-imap 0.12 on tokio with tokio-rustls
(aws-lc-rs), mail-parser 1.0 (Rust pinned to 1.100.0), html2text.

## Rationale

- **Restriction by prompt or instruction** — Why not: injected mail could override it; the
  guarantee must hold when the agent is compromised.
- **Gmail API with a read-only OAuth scope** — Why not: Gmail-only, while the Proton IMAP bridge
  comes next; IMAP with an app password serves both.
- **Gmail's X-GM-RAW search** — Why not: Gmail-only, same reason.
- **Quote and escape ASCII terms, literals only for non-ASCII** — Why not: two code paths;
  literals alone make injection structurally impossible, for at most three extra round trips.
- **Let `read` open any mailbox named in the id** — Why not: a forged id could read Spam, Trash
  or Sent, where hostile mail collects.
- **The `imap` crate** — Why not: blocking, 3.0 still alpha, native-tls by default.
- **`io-imap`** — Why not: first released in June 2026, too young.
- **rustls's ring provider** — Why not: deprecated in rustls 0.23.48 (no post-quantum key
  exchange).

## Consequences

**Positive:** "cannot send or modify" holds even under prompt injection, and the server itself
refuses changes; messages stay unread; one small, auditable raw-command path.
**Negative:** a hand-written literal exchange to maintain (async-imap has no literal support);
one extra round trip per search term and one extra LIST for All Mail ids; `read` downloads the
whole message.
**Risks:** drafts, archive and labels need write paths, so this ADR must be superseded, not
quietly bypassed; an async-imap upgrade (its unreleased error-type change) could break the error
mapping; Gmail's handling of `CHARSET UTF-8` literals is covered only by manual testing, as the
automated tests run against Dovecot.

## Agent guidance

Never add SMTP, STORE, COPY, MOVE, APPEND, EXPUNGE, CREATE, DELETE or RENAME, and never SELECT a
mailbox, in `src/`; a feature that needs one must first supersede this ADR. Keep
`imap::uid_search` the only place raw IMAP is sent, and send user-supplied text only as literals.

## References

- Approved plan: `docs/plans/mail-broker-mvp.md`
- PR: https://github.com/algorithme/hermes-personal-broker/pull/1
- Code: `src/imap.rs`, `src/criteria.rs`, `src/id.rs`
- RFC 3501 §6.3.2 (EXAMINE), §6.4.4 (SEARCH, literals); RFC 6154 (SPECIAL-USE)

## Revision History

| Date | Change | By |
|---|---|---|
| 2026-12-11 | Created | Olivier Morel |
| 2026-12-13 | Stack: html2text replaced by htmd for HTML conversion (ADR-0003) | Olivier Morel |
| 2026-12-13 | Superseded by ADR-0004 (per-account access, verified flag writes, drafts, allow-listed sending) | Olivier Morel |
