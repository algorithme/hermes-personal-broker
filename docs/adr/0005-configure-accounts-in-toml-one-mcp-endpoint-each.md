---
adr: 5
title: Configure accounts in TOML, one MCP endpoint each
type: technology
status: accepted
date: 2026-12-13
deciders: [Olivier Morel]
supersedes: null
superseded-by: null
depends-on: [2]
tags: [config, mcp, accounts]
---

# ADR-0005: Configure accounts in TOML, one MCP endpoint each

## TL;DR

All settings come from one TOML file (`BROKER_CONFIG_FILE`) with an `[accounts.<name>]` table per
mailbox. Each account is served at `/mcp/<name>` with the usual tool names, filtered to that
account's tools, behind ADR-0002's single bearer token; the `IMAP_*` and `BROKER_*` env vars are
removed.

## Context

The broker served one mailbox configured by env vars and secret files. It now serves several
accounts, each with nested settings (IMAP and SMTP servers, lists of tools, folders and
recipients) that env vars express badly. Hermes Agent (`tools.include`) and Claude Code
(`permissions.deny` on `mcp__<server>__<tool>`) filter tools per MCP server, so an account should
be one server. The owner is the only deployer, so a breaking config change is acceptable.

## Decision

`BROKER_CONFIG_FILE` names a TOML file holding the listen address, `allowed_hosts`, the token
file, limits and the accounts; secrets and pinned certificates stay in files it names (`*_file`).
Every table rejects unknown keys, errors name the key path, and a syntax error prints only the
message, line and column, never the source line. Each account gets its own rmcp service at
`/mcp/<name>`; the whole `/mcp` tree sits behind `require_bearer`, and an unknown name returns
404 after the token check.

## Rationale

- **Env vars with a naming scheme** (`BROKER_ACCOUNTS=…`, `ACCOUNT_<NAME>_IMAP_USER`, …) — Why
  not: lists and nested sections become string parsing, and a typo is silently ignored.
- **One endpoint, an `account` argument on every tool** — Why not: the tool list is the union of
  all accounts, so a disallowed call is refused only when it runs, and clients can't filter tools
  per account.
- **One endpoint, prefixed tool names** (`personal_search`) — Why not: the list grows with
  accounts × tools, and tool names change with the config.
- **Secrets inline in the TOML** — Why not: the whole file would become a secret; `*_file` keeps
  the existing `secrets/` layout and Docker secrets.
- **A token per account** — Why not: per-client tokens are out of scope for now; ADR-0002's
  single token stays.

## Consequences

**Positive:** `tools/list` on each endpoint shows exactly what that account allows; clients pick
an account by URL and can filter tools per server; the whole config is checked at start-up.
**Negative:** a breaking change for the existing deployment (the README has a migration
section); a new dependency (`toml`); changing permissions needs a restart.
**Risks:** one token covers every account, so a leak exposes all endpoints; renaming an account
changes its URL, and clients get 404 until updated.

## Agent guidance

Add new settings to the TOML model (`deny_unknown_fields`, errors naming the key path), never as
new env vars, and never echo TOML source text in an error. Scope account-specific behavior by
endpoint (`/mcp/<name>`) and the per-account tool filter, not by a tool argument.

## References

- Approved plan: `docs/plans/multi-account-mail-tools.md` (PR A)
- Depends on ADR-0002 (transport, bearer token, Host allow-list)
- Code: `src/config.rs`, `src/lib.rs`, `src/main.rs`; README "Configuration"

## Revision History

| Date | Change | By |
|---|---|---|
| 2026-12-13 | Created | Olivier Morel |
