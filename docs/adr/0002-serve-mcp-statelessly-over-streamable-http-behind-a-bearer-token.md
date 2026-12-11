---
adr: 2
title: Serve MCP statelessly over Streamable HTTP with rmcp, behind a bearer token
type: technology
status: accepted
date: 2026-12-10
deciders: [Olivier Morel]
supersedes: null
superseded-by: null
depends-on: []
tags: [mcp, transport, security, logging]
---

# ADR-0002: Serve MCP statelessly over Streamable HTTP with rmcp, behind a bearer token

## TL;DR

The broker serves MCP with rmcp 3.13 over Streamable HTTP at `/mcp`, statelessly for every
client, behind a constant-time bearer-token check and a Host allow-list
(`BROKER_ALLOWED_HOSTS`); Hermes therefore negotiates the 2026-07-28 protocol directly.

## Context

Hermes Agent v1.0.0 (Python `mcp` 2.3.0) calls `http://broker:8080/mcp` on the same Compose
network. It probes `server/discover` (MCP 2026-07-28, stateless) first and falls back to
`initialize`; a 401 or 403 on that probe is fatal for it. The broker must authenticate the agent
without OAuth, keep no state, and leak no mail content into logs.

## Decision

Mount rmcp's `StreamableHttpService` in axum with `legacy_session_mode(false)` and
`json_response(true)`, so every request, modern or classic, is served without a session. A
middleware requires `Authorization: Bearer <token>` (token read from a file, compared in constant
time); rmcp's Host check gets `BROKER_ALLOWED_HOSTS` (default `broker,localhost,127.0.0.1`). The
log filter is fixed in code (`info,rmcp=warn,rmcp::service=error`) and `RUST_LOG` is ignored.

## Rationale

- **rmcp's default per-client sessions** — Why not: in-memory state that gains nothing for two
  stateless tools.
- **rmcp's default Host list (loopback only)** — Why not: Hermes's `Host: broker:8080` would get
  a 403, which Hermes treats as fatal.
- **Disabling the Host check** — Why not: the owner chose the allow-list as defence in depth,
  behind the token check.
- **OAuth (MCP authorization)** — Why not: out of scope; one private client on a private network.
- **stdio transport** — Why not: the broker runs in its own container.
- **Honoring `RUST_LOG`** — Why not: rmcp logs payloads at TRACE and argument-quoting errors at
  WARN in `rmcp::service`, so a mis-set variable could put mail into the logs.

## Consequences

**Positive:** no session state; works with both negotiation paths (verified with Python `mcp`
2.3.0 in auto and legacy modes); only token holders on the `personal` network can call the tools;
logs are content-free by construction.
**Negative:** renaming the Compose service requires updating `BROKER_ALLOWED_HOSTS`; debugging
rmcp internals needs a code change to the filter; malformed tool arguments become JSON-RPC
errors, which Hermes counts toward its three-failures pause.
**Risks:** 2026-07-28 support in rmcp is recent, and an SDK upgrade could change these defaults;
a leaked token gives full read access to the mailbox (rotate it by replacing the file and
restarting both containers).

## Agent guidance

Keep `/mcp` behind `require_bearer` and the log filter fixed in code; do not enable rmcp
sessions, OAuth or `RUST_LOG`-driven filtering without superseding this ADR. After any rmcp
upgrade, check that the Host and `server/discover` tests still pass (`src/lib.rs`,
`tests/integration.rs`).

## References

- Approved plan: `docs/plans/mail-broker-mvp.md`
- PR: https://github.com/algorithme/hermes-personal-broker/pull/1
- Code: `src/lib.rs`, `src/http.rs`, `src/main.rs`
- MCP specification 2026-07-28, Streamable HTTP transport
- Hermes Agent MCP configuration reference (v1.0.0)

## Revision History

| Date | Change | By |
|---|---|---|
| 2026-12-11 | Created | Olivier Morel |
