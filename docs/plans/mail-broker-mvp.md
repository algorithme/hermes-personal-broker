# Mail broker MVP (Rust): read-only Gmail over MCP

## Context
Hermes Agent (Docker Compose, Telegram) needs to read Gmail without holding credentials or being able to change mail. A new Rust service, the "broker", holds the IMAP app password and exposes two tools, `search` and `read`, over MCP Streamable HTTP at `/mcp`. "Cannot send or change mail" holds because that code does not exist: there is no SMTP crate, mailboxes are opened only with EXAMINE, bodies are fetched only with BODY.PEEK, and no STORE, MOVE, COPY, APPEND, EXPUNGE or DELETE path exists. Later stages (Proton through its IMAP bridge, then drafts and labels, then calendar) are out of scope; the module split below leaves room for them.

## 1. Non-negotiables

**Current state.** `algorithme/hermes-personal-broker` is **public on GitHub** and holds only `LICENSE` (MIT) and `README.md`. The Cargo project goes at the root, as the brief allows. There is no `AGENTS.md`, `CLAUDE.md`, `.contexts/` or `docs/adr/`. There is no code to audit and no `shortcut:`, TODO or FIXME marker. Rust 1.100.0 is already installed through rustup (default is 1.95). Docker 29.10 is running.

**Evidence base.**
- Current sources were read for rmcp 3.13.0, async-imap 0.12.0 / imap-proto 0.17.0, mail-parser 1.0.4, html2text 0.17.4, rustls 0.23.48, Dovecot 2.4.5, Hermes Agent v1.0.0 and Python `mcp` 2.3.0.
- A fresh read-only agent reviewed the plan against those sources. Its one must-fix (rustls panicking with two crypto providers under `cargo test`) and its should-fix items are folded in below.

**Constraints, and how this plan honors each:**
- **Read-only at the protocol level.** Only `examine`, `list`, `uid_search` (through our literal exchange) and `uid_fetch` with `BODY.PEEK` are called. A verification step greps `src/` for write commands, and `cargo tree` must show no SMTP crate.
- **Mail is untrusted.** Mail text appears only inside named JSON fields. html2text converts HTML to text with no network access, and links are never followed. Tool names, descriptions and server instructions are `&'static str`. Search terms always go as length-prefixed IMAP literals, so user text can never be parsed as IMAP syntax (async-imap passes `UID SEARCH` text through raw, which would otherwise allow command injection).
- **Secrets.** The password and token are read from files named by `*_FILE` env vars, held in a `Secret` type whose `Debug` prints `[redacted]`, and never appear in errors.
  - Tool errors are fixed strings that never echo input or server text.
  - async-imap errors are never displayed or logged. Their payloads can carry raw server bytes (mail) or server text, so they are mapped at the `imap.rs` boundary to a `BrokerError` plus a static kind (`io`, `no`, `bad`, `parse`, `closed`).
  - No `log`→`tracing` bridge is installed. async-imap's `log::trace!` of the encoded `LOGIN "user" "password"` line therefore never reaches the output.
- **Logs carry no mail content.** One line per tool call (`tool`, `outcome`, `count`, `duration_ms`). The filter is hard-coded to `info,rmcp=warn,rmcp::service=error` and RUST_LOG is ignored (user decision). rmcp logs payloads only at TRACE, and its WARN line at `service.rs:2024` logs `ErrorData`, which can quote argument values; the `rmcp::service=error` part of the filter drops that line.
- **Hourly caps**, in memory and configurable: 120 `search` and 60 `read` per sliding hour. Every call counts, failed ones included.
- **Simple.** One IMAP connection per call; a 10 s connect timeout and a 30 s whole-call timeout; no DB, cache or background jobs.
- **Public repo.** No real addresses, tokens or mail in tests, fixtures or README. `Cargo.toml` sets `license = "MIT"`.
- **Never use a real mail account.** All tests run against a local container.

**Success criteria.**
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass.
- `docker build` produces a non-root image under 25 MB that runs with `--read-only`.
- The ignored integration test passes against the documented container: search finds the seeded message, read returns its body, the message is still unseen afterwards, and requests without the token get 401.
- The final report covers what was built, the crates and why, the exact advertised tool schemas (dumped from `tools/list`), what was and wasn't verified, and suggested brief changes.

**Findings that change the brief** (to repeat in the final report):
- Gmail's IMAP SEARCH matches whole words and prefixes, not arbitrary substrings. "Substring" is server-dependent.
- The `personal` network must allow outbound traffic, or the broker cannot reach `imap.gmail.com:993`.
- rmcp's default Host allow-list would answer 403 to `Host: broker:8080` (see Decisions).
- Hermes v1.0.0 (Python `mcp==2.3.0`) probes `server/discover` first. rmcp 3.13 answers it, so Hermes will run on the stateless 2026-07-28 protocol, not the fallback.

## 2. Decisions

**Settled with the user:**
1. **`read` is restricted to INBOX and the `\All` mailbox.** A hand-edited id that names Spam, Trash or Sent is refused. This costs one LIST when the id isn't INBOX.
2. **`search` returns `total`**, the number of matches, next to the `limit`ed list.
3. **Log filter is hard-coded** and RUST_LOG is ignored. The filter string is from the research above.
4. **Toolchain pinned to 1.100.0** with `rust-toolchain.toml`, because mail-parser 1.0.x needs 1.98+. The global default is not changed. The Dockerfile uses `rust:1.100.0-alpine`.
5. **Search terms always go as IMAP literals.** `CHARSET UTF-8` is added only when a term is non-ASCII. There is one code path and no escaping. Each term costs one extra round trip (at most 3).
6. **HTML-only bodies are converted with html2text 0.17.** URLs are kept as text footnotes and never fetched.
7. **The Host check uses an env allow-list.** `BROKER_ALLOWED_HOSTS` defaults to `broker,localhost,127.0.0.1` and is passed to rmcp's `with_allowed_hosts`. An entry without a port matches any port, so Hermes's `Host: broker:8080` passes; any other Host gets 403. Renaming the Compose service then requires setting this variable, and the README says so.
8. **The integration test uses Dovecot 2.4.5 with an `\All` mailbox.** `docker compose -f tests/imap/compose.yaml up -d` mounts a small config that adds an "All Mail" mailbox flagged `\All`. Fallback if Dovecot 2.4's config refuses it: a plain `docker run`, the `\All` lookup covered by a unit test only, and you told.
9. **Every client is served statelessly.** rmcp runs with `legacy_session_mode(false)` and `json_response(true)`. Hermes (2026-07-28) is stateless anyway. Classic `initialize` clients are answered with no session kept.

**Decided here, from the brief, the research and the independent design review:**
- **Crate at the repo root.** The repo holds only LICENSE and README.
- **`limit` and `max_chars` are clamped** to [1, 50] and [1, 50000] rather than rejected. The schema advertises the bounds.
- **Unknown input fields are ignored, not rejected** (no `deny_unknown_fields`), which reverses my first draft.
  - rmcp answers a rejected field with a JSON-RPC invalid-params error. Hermes counts that as a failure: after three in a row it pauses the server for 60 s and tells the model the server is unreachable.
  - Such a call also never reaches the handler, so it would get no log line.
  - Type errors (e.g. `limit: "x"`) still take that path; the schema makes them unlikely. The README notes this.
- **mail-parser `full_encoding` is on**, adding encoding_rs. Without it, Shift_JIS, GBK, Big5, EUC-KR and ISO-2022-JP bodies decode to U+FFFD.
- **The test-only certificate flag is refused unless `IMAP_HOST` is a loopback address.** That's about three lines, and it removes a man-in-the-middle footgun in production. The WARN is emitted while loading config, so the in-process test logs it too.
- **The rustls crypto provider is `ring`, passed explicitly** (`ClientConfig::builder_with_provider(ring)`), and the dev-dependencies stay TLS-free.
  - aws-lc-rs would need cmake in the musl builder.
  - Relying on the default provider breaks `cargo test`: it merges reqwest's aws-lc-rs into rustls, and `ClientConfig::builder()` then panics with two providers.
- **Fixed timeouts** (10 s connect, 30 s per call) are constants, not env vars; the brief asked for timeouts, not knobs.
- **Root CAs come from webpki-roots.** The scratch image then needs no CA bundle.

**Hermes facts this design relies on** (v1.0.0 source):
- Hermes sends the configured `headers`, including the bearer token, on its HEAD/GET pre-connect check, on `server/discover` and on every later request.
- On the pre-connect check, our `HEAD`/`GET` → 405 is ignored, and so is a 401.
- A 401 or 403 on `server/discover` is fatal: Hermes reads it as rejected credentials and does not fall back to `initialize`. A Host-check 403 would therefore break the connection, not just slow it.
- `Host` is `broker:8080`, and no `Origin` header is sent.

## 3. Models
All of these are new.

- **`Config`** (`config.rs`): `listen_addr`, `allowed_hosts: Vec<String>`, `imap: ImapConfig`, `token: Secret`, `search_cap`, `read_cap`. Built from env through a lookup function, so tests don't touch the process environment.
  - **Env vars** (defaults in parentheses):
    - `BROKER_LISTEN_ADDR` (`0.0.0.0:8080`)
    - `BROKER_ALLOWED_HOSTS` (`broker,localhost,127.0.0.1`)
    - `BROKER_TOKEN_FILE` (required)
    - `BROKER_SEARCH_CAP_PER_HOUR` (120)
    - `BROKER_READ_CAP_PER_HOUR` (60)
    - `IMAP_HOST` (`imap.gmail.com`)
    - `IMAP_PORT` (993)
    - `IMAP_USER` (required)
    - `IMAP_PASSWORD_FILE` (required)
    - `IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS` (off; test only)
  - `ImapConfig { host, port, user, password: Secret, insecure_accept_any_cert: bool }`. This is the unit a second account (Proton bridge) would duplicate later. Nothing more is built for that now.
  - **Rules:**
    - `IMAP_USER`, `IMAP_PASSWORD_FILE` and `BROKER_TOKEN_FILE` are required.
    - Secret files are trimmed of trailing whitespace and must not be empty.
    - The token must be at least 32 characters.
    - Caps must be at least 1.
    - The insecure flag requires a loopback `IMAP_HOST` (`127.0.0.1`, `::1` or `localhost`).
    - `BROKER_ALLOWED_HOSTS` is split on commas, trimmed, empty entries dropped, and must not end up empty.
    - Every error names the variable (and the path), never the content.
- **`Secret`**: wraps `String`. `Debug` and `Display` print `[redacted]`; `expose()` is used only by LOGIN and the token compare.
- **`MessageId`** (`id.rs`): `{ mailbox, uid_validity: u32, uid: u32 }`.
  - Wire form: `"{uid_validity}.{uid}.{hex(mailbox)}"`. The mailbox is the raw name exactly as LIST returned it (modified UTF-7 included), so it round-trips into EXAMINE unchanged. Hex needs no extra crate.
  - **Rules:** malformed id → `BadId`; UIDVALIDITY mismatch → `StaleId`; mailbox not INBOX and not the current `\All` → `MailboxNotAllowed`.
- **`Scope`**: `inbox` (the default) or `all`. `all` resolves through LIST to the mailbox flagged `\All`; if none exists, the error is `NoAllMailbox`.
- **`Criteria`** (`criteria.rs`): the validated search as an ordered list of `Atom(&str | date)` and `Text(String)` parts, plus a `needs_utf8` flag.
  - `to_lines()` yields the command split at each literal: `["UID SEARCH CHARSET UTF-8 FROM {5}", "Café SUBJECT {3}", "foo UNSEEN"]`. No criteria at all gives `UID SEARCH ALL`.
  - **Rules:** terms containing control characters are rejected; empty terms count as absent; dates are `YYYY-MM-DD`, calendar-checked, and rendered as `5-Mar-2026`; `since` is inclusive and `before` exclusive (IMAP INTERNALDATE semantics).
- **Tool I/O** (serde + schemars; these shapes are the advertised schemas):
  - `SearchInput { from?, subject?, text?, since?, before?, unread_only?: bool, scope?: Scope, limit?: u32 }`
  - `SearchOutput { total: u32, messages: [MessageSummary] }`, where `MessageSummary { id, date?, from?, to: [string], subject?, unread: bool, has_attachments: bool }`
  - `ReadInput { id, max_chars?: u32 }`
  - `ReadOutput { id, date?, from?, to: [string], cc: [string], subject?, body, truncated: bool, attachments: [Attachment { name?, type, size }] }`
  - `date` is RFC 3339 from the Date header when `DateTime::is_valid()` passes, falling back to INTERNALDATE. Both tools fetch INTERNALDATE. Addresses are formatted `"Name <addr>"`.
  - **Attachment rule (one rule for both tools):** a leaf part counts if its disposition is `attachment`, or if it has a filename/name and its disposition is not `inline`. Inline newsletter logos therefore don't count. `search` applies the rule to BODYSTRUCTURE and `read` to the mail-parser parts, so `has_attachments == !read.attachments.is_empty()` for ordinary mail.
- **`HourlyCap`** (`caps.rs`): `{ limit, calls: Mutex<VecDeque<Instant>> }`. This is a sliding 1-hour window.
- **`BrokerError`**: `RateLimited{tool,limit}`, `InvalidInput(&'static str)`, `BadId`, `StaleId`, `NotFound`, `MailboxNotAllowed`, `NoAllMailbox`, `Timeout`, `LoginFailed`, `Imap(&'static str /*kind*/)`, `Unparseable`.
  - `Display` is a fixed, actionable sentence, for example "this id is stale because the mailbox changed; run search again".
  - `kind()` gives the static name used as the log `outcome`.

## 4. Functions
All of these are new.

- **`config::Config::from_lookup(f)` / `from_env()`**: parse and validate; `Err(String)` names the offending variable. `main` prints the error and exits 1.
- **`lib::app(config) -> axum::Router`**:
  - `GET /healthz` returns `ok`, unauthenticated.
  - `/mcp` is a `route_service(StreamableHttpService)` with the `require_bearer` route layer.
  - rmcp config: `StreamableHttpServerConfig::default().with_legacy_session_mode(false).with_json_response(true).with_allowed_hosts(config.allowed_hosts)`. The default `supported_protocol_versions()` stays, so the server answers both `server/discover` (2026-07-28) and `initialize` (2025-x).
  - The service factory clones an `Arc<Broker>`; the stateless path builds one per request.
  - `main` binds `BROKER_LISTEN_ADDR` and serves with graceful shutdown on SIGTERM/SIGINT. As PID 1 in a container the binary would otherwise ignore SIGTERM.
  - `main` builds tracing with `tracing_subscriber::fmt` and a `filter::Targets` parsed from the fixed string. That needs no `env-filter` feature and never reads RUST_LOG.
- **`http::require_bearer` (middleware) / `token_matches(header, &Secret) -> bool`**:
  - The scheme `Bearer` is matched case-insensitively; the compare is constant-time via `subtle::ConstantTimeEq`, which leaks only the length.
  - On failure: 401 with `WWW-Authenticate: Bearer`, an empty body, and one WARN line with no header data.
- **`tools::Broker`** (`#[tool_router]` / `#[tool_handler]`, tools capability only, fixed `instructions`):
  - `search(Parameters<SearchInput>) -> Result<Json<SearchOutput>, String>`
  - `read(Parameters<ReadInput>) -> Result<Json<ReadOutput>, String>`

  rmcp fills `structuredContent`, adds the same JSON as a text block, and advertises `outputSchema`. Each handler:
  1. takes the cap, or returns `RateLimited`;
  2. runs the IMAP work under the 30 s timeout;
  3. logs one line on every path, including `RateLimited`;
  4. maps `BrokerError` to `Err(display)`, which becomes an `is_error` result. rmcp does not log that.
- **`imap::connect(&ImapConfig) -> Session`**: TCP and rustls TLS under the 10 s timeout, then greeting and LOGIN. A login failure maps to `LoginFailed` without server text.
  - TLS uses `ClientConfig::builder_with_provider(Arc::new(ring::default_provider())).with_safe_default_protocol_versions()`, webpki-roots, and SNI = host.
  - When `insecure_accept_any_cert` is set, a custom `ServerCertVerifier` (which must also implement `Debug`) is installed through `.dangerous()`.
- **`imap::resolve_all(&mut Session) -> Option<String>`**: `LIST "" "*"`, returning the name whose attributes contain `NameAttribute::All`.
- **`imap::uid_search(&mut Session, &Criteria) -> Vec<u32>`**:
  1. `run_command(lines[0])`, which returns our tag.
  2. For each further line: read responses, skipping untagged ones such as `* 5 EXISTS`, until `Response::Continue(_)` arrives; then `run_command_untagged(line)` (CRLF is added). If our tagged `Done` arrives instead, the literal was refused: NO or BAD gives `Imap("no"/"bad")`.
  3. Collect `MailboxDatum::Search` until our tagged `Done`. Only OK counts as success.

  This is the only place `run_command*` is used, and the only hand-rolled protocol code. The integration test covers it with ASCII and non-ASCII terms.
- **`imap::search(cfg, input) -> SearchOutput`**:
  1. Resolve the scope and EXAMINE the mailbox; keep UIDVALIDITY.
  2. `uid_search`; `total` = the number of matches.
  3. Take the highest `limit` UIDs.
  4. `UID FETCH` them with `(UID FLAGS INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT)])`.
  5. Drop any fetch whose UID isn't in the requested set (async-imap also yields unsolicited FETCHes).
  6. Build summaries and sort by UID, newest arrival first. Log out best-effort.
- **`imap::read(cfg, id, max_chars) -> ReadOutput`**:
  1. Decode the id and check the mailbox: INBOX, compared case-insensitively per RFC 3501, or byte-equal to `resolve_all`.
  2. EXAMINE and compare UIDVALIDITY.
  3. `UID FETCH uid (UID INTERNALDATE BODY.PEEK[])`. Keep only the fetch where `uid == Some(uid)` and the body is present; none gives `NotFound`, the only failure signal async-imap provides here.
  4. `message::extract`, run in `spawn_blocking`, so CPU-heavy HTML can't stall the runtime. A panic (a `JoinError`) maps to `Unparseable`, still with its log line.

  `shortcut: read downloads the whole message including attachments, revisit if large mails hit the 30 s timeout.`
- **`message::summary(header_bytes, flags, bodystructure, internal_date) -> MessageSummary`**: mail-parser `parse_headers` decodes RFC 2047. `has_attachments` walks the BODYSTRUCTURE leaves with `counts_as_attachment`.
- **`message::counts_as_attachment(disposition, has_name) -> bool`**: the shared attachment rule from Models.
- **`message::extract(raw, max_chars) -> ReadOutput`**:
  - Parse with mail-parser; failure gives `Unparseable`.
  - **Body:** the first `root().text_body()` part whose `kind()` is `PartKind::Text`. Otherwise, the first `html_body()` part whose kind is `PartKind::Html`, converted with `html2text::config::plain().allow_width_overflow().raw_mode(true).string_from_read(.., 100)`. Otherwise empty.
    - Naive `text_body()` would return raw HTML, because mail-parser copies HTML parts into it.
    - The plain html2text `from_read` fails on wide tables.
    - A conversion error falls back to the empty body.
  - Charset decoding is done by mail-parser.
  - **Attachments:** the mail-parser parts accepted by `counts_as_attachment`, as name, `type/subtype` and decoded length.
- **`message::truncate_chars(s, max) -> (String, bool)`**: counts Unicode scalar values, never splitting a character.
- **`id::{encode, decode}`, `MessageId::check_fresh(current_uid_validity)`**.
- **`criteria::Criteria::build(&SearchInput) -> Result<Criteria, BrokerError>`, `to_lines()`, `parse_date(&str)`**.
- **`caps::HourlyCap::try_take(now: Instant) -> bool`**: drops entries older than an hour, then pushes if under the limit.

## 5. Diagram

Context and trust boundaries:
```
 Telegram ──► Hermes Agent ──(docker net "personal")──► broker :8080
              holds BROKER_TOKEN only                   │  GET /healthz → "ok" (no auth)
                                                        │  /mcp → bearer check → rmcp (tools: search, read)
                                                        │  secrets: /run/secrets/{imap_password,broker_token}
                                                        ▼
                                         imap.gmail.com:993 (TLS, LOGIN, EXAMINE, UID SEARCH, UID FETCH BODY.PEEK)
```

One `read` call:
```
Hermes        axum/require_bearer   rmcp     Broker.read        HourlyCap   imap              Gmail
  │ POST /mcp tools/call │            │           │                 │          │                  │
  ├─────────────────────►│ token ok   │           │                 │          │                  │
  │                      ├───────────►│ Parameters│                 │          │                  │
  │                      │            ├──────────►│ try_take ──────►│ ok       │                  │
  │                      │            │           ├─ timeout 30s ───────────── ►│ TLS+LOGIN ──────►│
  │                      │            │           │                 │          │ [LIST if ≠INBOX] │
  │                      │            │           │                 │          │ EXAMINE mbox ───►│ UIDVALIDITY
  │                      │            │           │                 │          │ (≠ id → StaleId) │
  │                      │            │           │                 │          │ UID FETCH uid (UID INTERNALDATE BODY.PEEK[]) ►│
  │                      │            │           │◄─ ReadOutput (extract in spawn_blocking, truncate) ─┤ LOGOUT │
  │                      │            │◄── Json   │ log: tool=read outcome=ok count=1 duration_ms │
  │◄── structuredContent + same JSON as text ─────┤                                              │
```

The search literal exchange (`from: "Café"`, `subject: "foo"`, `unread_only`):
```
C: A3 UID SEARCH CHARSET UTF-8 FROM {5}
S: + go ahead
C: Café SUBJECT {3}
S: + go ahead
C: foo UNSEEN
S: * SEARCH 41 57 90
S: A3 OK SEARCH completed
```

## 6. File tree
```
Cargo.toml                 # new: package hermes-personal-broker, license MIT, deps below
Cargo.lock                 # new: generated, committed (binary crate)
rust-toolchain.toml        # new: channel 1.100.0 + rustfmt, clippy
.gitignore                 # new: /target
.dockerignore              # new: target/, .git/
Dockerfile                 # new: rust:1.100.0-alpine (+musl-dev) builds static binary from Cargo.toml/lock + src only (no rust-toolchain.toml, so rustup fetches nothing) → scratch, USER 65532, /broker
README.md                  # extend: what/why, config table, Gmail app-password note, Compose + Hermes snippets, tests
.contexts/index.md         # new: grumpy-context init (≤500 chars: read-only invariant, untrusted mail, no-log rule)
src/
  main.rs                  # config load, tracing init (fixed filter), bind, graceful shutdown
  lib.rs                   # app(config) router; module exports for tests
  config.rs                # Config, ImapConfig, Secret, env + secret-file loading
  http.rs                  # require_bearer middleware, token_matches, /healthz
  caps.rs                  # HourlyCap sliding window
  tools.rs                 # rmcp Broker: tool I/O types, search/read handlers, BrokerError, per-call log
  imap.rs                  # connect (rustls, test-only verifier), resolve_all, uid_search literal exchange, search, read
  criteria.rs              # Criteria build/validate, dates, to_lines
  id.rs                    # MessageId encode/decode/check_fresh
  message.rs               # header summary, has_attachments, body extraction, truncation
tests/
  integration.rs           # #[ignore]: broker in-process vs container IMAP, rmcp client + raw HTTP
  imap/
    compose.yaml           # new: dovecot/dovecot:2.4.5, 127.0.0.1:31993, USER_PASSWORD, mounts all-mail.conf
    all-mail.conf          # new: adds an "All Mail" mailbox flagged \All (auto-created)
```
**Dependencies:**
- `rmcp 3.13`: no default features; `server`, `macros`, `transport-streamable-http-server`. schemars comes through rmcp's re-export, with `#[schemars(crate = "rmcp::schemars")]`.
- `axum 0.8`.
- `tokio`: rt-multi-thread, macros, net, time, signal.
- `async-imap 0.12`: no defaults, `runtime-tokio`.
- `tokio-rustls 0.26`: no defaults, `ring`, `tls12`.
- `webpki-roots 1`, `futures-util`.
- `mail-parser 1` with `full_encoding`.
- `html2text 0.17`, `subtle 2`, `serde`, `serde_json`, `tracing`.
- `tracing-subscriber`: no defaults, `fmt` (+ `std`).
- Dev, all TLS-free because tests use plain `http://127.0.0.1` (the test's own IMAP TLS uses the same explicit ring provider):
  - `rmcp` with `client` and `transport-streamable-http-client-reqwest`, but without its `reqwest` TLS feature;
  - `reqwest` with no default features, plus `json`;
  - `tower` (`oneshot` in router tests).

## 7. Tests
**Unit tests** (in-module `#[cfg(test)]`; plain `cargo test`, no network):

| Area | Scenario | Risk covered | Expected |
|---|---|---|---|
| criteria | none given | wrong default | `["UID SEARCH ALL"]` |
| criteria | `from` = `a"b\c` | quote/backslash breaking syntax or injecting commands | sent verbatim as a literal `{5}`; no escaping, no CHARSET |
| criteria | `subject` = `Café ☕` | char vs byte length; missing charset | `CHARSET UTF-8 … {9}` (byte length) |
| criteria | term containing `\r\n` or NUL | command injection | `InvalidInput` |
| criteria | dates `2026-03-05`, `2028-02-29`, `2026-02-30`, `2026-13-01`, `05/03/2026` | bad IMAP dates sent to the server | `5-Mar-2026`, `29-Feb-2028`, then three rejections |
| criteria | all fields together | ordering and joins | exact `to_lines()` |
| criteria | every combination built in the tests | a stray verb on the raw command path | `to_lines()[0]` starts with `"UID SEARCH "` |
| id | round trip with `INBOX`, `[Gmail]/All Mail`, a modified-UTF-7 name | lossy encoding | equal after decode |
| id | missing part, non-hex, odd length, uid 0, overflow | panics or garbage reads | `BadId` |
| id | `check_fresh` mismatch | stale UIDs reading the wrong mail | `StaleId` |
| message | text/plain only | — | body = text |
| message | HTML only, with a link | raw HTML returned via mail-parser's copied body; tags leaking; URL lost | no tags; link URL present as text |
| message | HTML only with a wide nested table and `rowspan=0` | html2text `TooNarrow` error or panic | non-empty text, no panic |
| message | multipart/alternative | HTML picked over plain | plain part used |
| message | multipart/mixed with a PDF and an inline `name=logo.png` image | attachment bytes in body; inline image counted | body is text only; exactly the PDF `{name, application/pdf, size}` |
| message | ISO-8859-1 body `caf\xe9` | mojibake | `café` |
| message | Date header missing or invalid | bad or absent `date` | falls back to INTERNALDATE |
| message | full `* 1 FETCH (UID 1 BODYSTRUCTURE (...))` lines parsed via `async_imap::imap_proto::Response::parse`: Gmail-style with a PDF; inline image only; plain text | wrong `has_attachments` | true / false / false |
| message | truncate at, below and above `max`, multibyte at the boundary | panic on a char boundary; wrong flag | correct text and `truncated` |
| caps | limit 3: three calls ok, the fourth refused, ok again at +1 h | cap ineffective or permanent lockout | true ×3, false, true |
| http | `token_matches`: equal, same length but wrong, prefix, longer, `Basic`, lowercase `bearer` | auth bypass | only the equal token passes |
| http | router `oneshot`: `/mcp` without a token or with a wrong one → 401; `/healthz` → 200 `ok`; an authorized `server/discover` POST with `Host: broker:8080` → 200; the same with `Host: evil:8080` → 403 | middleware wiring; the Host trap breaking Hermes | as stated |
| config | missing `IMAP_USER`; unreadable secret file; empty secret; short token; `BROKER_ALLOWED_HOSTS=" broker , ,x"`; insecure flag with `IMAP_HOST=imap.gmail.com` | unclear startup failure; sloppy list parsing; production man-in-the-middle footgun | error names the variable; the list trims to `["broker","x"]`; the insecure flag is refused |
| config | `format!("{config:?}")` | secret leaks into debug output | contains neither the password nor the token |

**Integration test** (`tests/integration.rs`, `#[ignore]`). Start the server with `docker compose -f tests/imap/compose.yaml up -d`, then run `cargo test -- --ignored`. Stop it with `docker compose -f tests/imap/compose.yaml down`. The test uses a unique token per run, so reruns against the same container still pass.
1. **Seed.** The test's first IMAP connection retries (about 20 × 250 ms), because `compose up -d` returns before Dovecot is listening. It then appends via async-imap APPEND, test code only, never in `src/`. It adds a `multipart/mixed` message with a unique token, the subject `Rapport café <token>`, a text body and a small attachment, plus one message in another mailbox for the scope check.
2. **Start.** The broker runs in-process on `127.0.0.1:0` with the test-only certificate flag on.
3. **Raw HTTP.**
   - `/mcp` with no token → 401; with a wrong token → 401.
   - `/healthz` → `ok`.
   - An authorized POST with `Host: broker:8080` → not 403.
4. **rmcp client** with the auth header:
   - `tools/list` returns exactly `{search, read}`, and the schemas are dumped for the report.
   - `search {text: token}` finds the message with `unread: true` and `has_attachments: true`.
   - `search {subject: "café"}` finds it, which exercises the CHARSET and literal path on a real server.
   - `read(id)` returns a body containing the token and lists the attachment.
5. **Still unseen.** A direct IMAP `EXAMINE` plus `UID FETCH FLAGS` shows no `\Seen`, and `search {unread_only: true}` still finds the message.
6. **Refusals.**
   - An id forged for `Junk` → "not a searchable mailbox".
   - The id with UIDVALIDITY+1 → "stale".
   - `scope: all` finds a message appended to "All Mail", and `read` of its id succeeds (the `\All` lookup and the read-scope check). With the plain-`docker run` fallback, it asserts `NoAllMailbox` instead.

**Manual verification** (reported, not committed):
- A Python `mcp==2.3.0` client (Hermes's SDK, run via `uv run --with mcp==2.3.0`) runs `server/discover`, `tools/list`, `search` and `read` against the running container. That SDK checks structured results against `outputSchema`, so `read` must be exercised too.
- `docker build`. Then `docker run --read-only -p 127.0.0.1:18080:8080` with the secrets mounted: curl `/healthz`, and `docker inspect` shows user 65532. The image must be **under 25 MB**.
- `cargo tree | grep -iE 'smtp|lettre'` prints nothing.
- `grep -nE '\.(uid_)?(store|append|expunge|mv|copy|delete|rename|create)\(' src/` prints nothing.
- `grep -n run_command src/` matches only inside `imap::uid_search`.
- A log sample from the integration run contains no subject, address or body.

**Not verified:** real Gmail (by design; you will test it), and real Hermes against the broker. The Python `mcp` 2.3.0 check is the closest stand-in.

**Review checkpoint.** This lands as a single stage, so there is one completion review (`ponytail-review` if available, otherwise a fresh read-only reviewer) of the whole diff, after all checks above pass and before the final report.

## 8. Size check
About 1,200 lines of Rust in `src/` (roughly 40% of that unit tests), about 280 for the integration test, about 160 of README, and about 60 for the Dockerfile, compose and config files: **~1,700–1,950 hand-written lines**, plus a generated `Cargo.lock`. This is under the ~2,000 threshold, so it lands as one change, in two commits:
1. Core: config, auth, healthz, caps, criteria, id and message, with their unit tests.
2. IMAP, tools, integration test, Dockerfile, README and context.

## 9. ADR check
`docs/adr/` doesn't exist yet. Two decisions are worth recording after approval with `/grumpy-senior-engineer-workflow:grumpy-adr new`, which bootstraps `docs/adr/`:
- **Read-only by construction.** async-imap, EXAMINE plus BODY.PEEK, search terms only as literals, and no write paths. Stage 3 (drafts and labels) must supersede this deliberately.
- **MCP transport.** rmcp 3.13 Streamable HTTP with bearer auth, the Host allow-list, stateless serving for all clients, and the reason Hermes ends up on 2026-07-28.

The crate choices (mail-parser 1.0 with toolchain 1.100, html2text) fit inside the first ADR's context rather than needing their own.

## 10. Documentation check
- **README:** purpose and threat model in three lines; the env var table with defaults; secret file handling (the trailing newline is trimmed; host-file permissions must be readable by uid 65532); a Gmail note (2-Step Verification and an app password; IMAP is always on; word-based search); the Compose snippet (`broker`, network `personal` only, no ports, `read_only: true`, `cap_drop: [ALL]`, `no-new-privileges`, two file secrets, and a note that `personal` needs egress); the Hermes `mcp_servers` entry from the brief, plus a note to add `broker` to `NO_PROXY` if the Hermes container has a proxy set; `BROKER_ALLOWED_HOSTS` and when to change it; a note that a malformed tool argument comes back as a protocol error, which Hermes counts toward its three-strikes pause; the test commands.
- **`.contexts/index.md`:** created as the grumpy-context init you asked for.
- **`Cargo.toml`:** `license = "MIT"`.
- **ADRs:** as flagged in section 9.
