---
adr: 4
title: Scope mailbox access per account
type: technology
status: accepted
date: 2026-12-13
deciders: [Olivier Morel]
supersedes: 1
superseded-by: null
depends-on: []
tags: [security, imap, smtp, permissions]
---

# ADR-0004: Scope mailbox access per account

## TL;DR

Each account's config decides what the broker may do with that mailbox: which tools it exposes,
which folders they reach, and which recipients its drafts and sent mail may name. Beyond
ADR-0001's read commands, the only writes are `\Seen` changes (checked after the STORE), APPEND
to `\Drafts`, and SMTP through mail-send to allow-listed recipients; COPY, MOVE, EXPUNGE, CREATE,
DELETE, RENAME and CLOSE stay banned.

## Context

ADR-0001 made the broker read-only, for one Gmail account, with `read` limited to INBOX and All
Mail. The owner now wants several accounts (Gmail, and Proton through Proton Bridge), each with
its own tools, plus listing folders, marking mail read or unread, saving drafts and sending.
Mail is still untrusted and may be written to manipulate the agent, so the limits must hold when
the agent is compromised: the config sets them, not the prompt. Proton Bridge serves IMAP and
SMTP over STARTTLS with a self-signed certificate issued for 127.0.0.1.

## Decision

- **Folders.** Each account lists the folders it may reach (`folders`: names, or special-use
  tokens such as `\All`). One LIST resolves them. Search, read, mark and reply go through one
  gate that opens only a name exactly as the server listed it, never a name decoded from an id.
  Junk and Trash are reachable only when listed.
- **Tools.** Each account lists its tools (`tools`). Its endpoint's tool router keeps only those,
  so any other tool is unknown.
- **IMAP writes.** SELECT, then `UID STORE <uids> ±FLAGS.SILENT (\Seen)`, then a UID FETCH that
  checks the flags changed; APPEND only to the `\Drafts` mailbox, with `(\Seen \Draft)`; LOGOUT,
  never CLOSE. STARTTLS is the second raw-command path, constant text only. Each write sits in
  one named function with `#[expect(clippy::disallowed_methods, reason = "ADR-0004: …")]` and
  sends only constant text and numeric UID sets.
- **TLS.** Implicit TLS or STARTTLS; LOGIN is never sent before TLS. Certificates are checked
  against the webpki roots or, when configured, one pinned certificate (exact DER match, the
  handshake signature still verified). The accept-any-certificate test path is removed.
- **Sending.** Only through mail-send 0.7 (its TLS-typed `connect`, an explicit envelope), and
  only when every To, Cc and Bcc address is on the account's allow-list (exact addresses or
  `@domain`). Draft recipients follow the same rule. mail-send's insecure entry points
  (`connect_plain`, `allow_invalid_certs`, `SmtpClientBuilder::new`) join the clippy tripwire.

## Rationale

- **Keep ADR-0001's INBOX and All Mail for every account** — Why not: labels stay out of reach,
  and Proton Bridge's All Mail may include Spam (unverified).
- **Every folder except those flagged `\Junk` or `\Trash`** — Why not: a server that doesn't flag
  its Spam folder would expose it; an explicit list fails closed.
- **Open the mailbox named in the id** — Why not: a forged id could reach Spam or Trash
  (ADR-0001's reason, unchanged).
- **Trust the STORE reply** — Why not: async-imap's `uid_store` drops a tagged NO or BAD, so a
  refused change would look like success.
- **CLOSE after SELECT** — Why not: CLOSE expunges messages flagged `\Deleted`.
- **Accept any certificate for Proton Bridge, or keep the test-only flag** — Why not: an
  accept-any path in the binary is one config mistake away from production; pinning serves both
  Bridge and the tests.
- **Pin a CA, or check name and expiry** — Why not: Bridge's certificate is self-signed and issued
  for 127.0.0.1; an exact match is simpler and stricter.
- **lettre** — Why not: its TLS options add roots or accept invalid certificates, with no exact
  pinning, and its tree is heavier; mail-builder (same author as mail-parser) also builds drafts.
- **Allow-list only draft Bcc, or no Bcc on drafts** — Why not: a compromised agent could still
  address a draft to an attacker that the owner then sends; one rule for drafts and sends is
  simpler to reason about.
- **Exact addresses only** — Why not: the owner chose to allow `@domain` entries as well; the
  README warns that `@gmail.com` allows every Gmail user.

## Consequences

**Positive:** the limits hold under prompt injection; each account gets only what it needs;
Proton Bridge works without disabling certificate checks; a refused flag change is an error.
**Negative:** several guarded call sites to audit instead of one raw path (search literals,
STARTTLS, SELECT, STORE, APPEND, SMTP); `tools` and `folders` must be written out for every
account; one more LIST per call; folder names are matched raw (modified UTF-7), so names
containing `"` or `\` are unreachable.
**Risks:** a leaked token now allows sending, though only to allow-listed recipients; a `send`
that times out may have been delivered (reported as uncertain, not failed); Proton Bridge's All
Mail contents are unverified, so the README suggests `["INBOX"]` until checked; mail-send always
pulls in rustls-platform-verifier, which must stay unreachable.

## Agent guidance

Reach mailboxes only through the folder gate (`imap::resolve_target`, `imap::reachable`), and run
the allow-list check before any APPEND or SMTP connection. A new IMAP or SMTP write needs its own
`#[expect(clippy::disallowed_methods, reason = "ADR-0004: …")]` with constant text or numeric
sets only; COPY, MOVE, EXPUNGE, CREATE, DELETE, RENAME and CLOSE need a new ADR.

## References

- Approved plan: `docs/plans/multi-account-mail-tools.md` (PRs A, B and C)
- Supersedes ADR-0001
- Code: `src/imap.rs`, `src/config.rs`, `src/tools.rs`, `src/compose.rs`, `src/smtp.rs`,
  `clippy.toml`, `deny.toml`
- RFC 3501 §6.2.1 (STARTTLS), §6.3.1 (SELECT), §6.3.11 (APPEND), §6.4.6 (STORE); RFC 6154
  (SPECIAL-USE)

## Revision History

| Date | Change | By |
|---|---|---|
| 2026-12-13 | Created | Olivier Morel |
