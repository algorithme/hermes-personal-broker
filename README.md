# hermes-personal-broker

Read-only mail broker that exposes a mailbox to an AI assistant over MCP, keeping the mail credentials out of the agent.

The broker is the only place the IMAP app password lives. It offers the agent two tools, `search` and `read`, over MCP (Streamable HTTP at `/mcp`). It cannot send, move, flag or delete mail, because that code does not exist: there is no SMTP dependency, mailboxes are opened with `EXAMINE` (read-only) and bodies are fetched with `BODY.PEEK`, so reading never marks a message as seen. Mail is treated as untrusted input: its text only ever appears inside named result fields, HTML is converted to Markdown locally (images reduced to their alt text, so nothing in a body can render as a remote image), and nothing is fetched or followed.

## Tools

| Tool | Inputs (all optional unless noted) | Returns |
|---|---|---|
| `search` | `from`, `subject`, `text`, `since`, `before` (`YYYY-MM-DD`; `since` inclusive, `before` exclusive), `unread_only`, `scope` (`inbox` default, or `all` for the mailbox flagged `\All`, e.g. Gmail's localized "All Mail"), `limit` (1–50, default 20) | `total` matches, and up to `limit` messages newest first: `id`, `date`, `from`, `to`, `subject`, `unread`, `has_attachments`. No body text. |
| `read` | `id` (required, from `search`), `max_chars` (1–50000, default 20000) | `date`, `from`, `to`, `cc`, `subject`, `body` (Markdown: the HTML part converted, with links as numbered footnotes (`[text][1]` … `[1]: url`) and images as `[image: alt]` without their URL; the plain-text part as it is when there is no usable HTML. Text keeps the mail's own characters, without Markdown backslash escapes, except `\|` in table cells and two safety escapes: `![` becomes `!\[` and a `<` that could open an HTML tag becomes `\<`; the footnote list comes last, so a body cut at `max_chars` may lose it; the safety escapes are added after the cut and can make the body a few characters longer), `truncated` (body cut at `max_chars`, or HTML cut at `BROKER_HTML_MAX_BYTES`), and `attachments` as `name`, `type`, `size` only: named parts, except inline images such as logos. |

Results are JSON in `structuredContent`, with the same JSON as a text block for clients that only read text. Errors are tool results with `isError: true` and a fixed sentence, for example "this id is stale because the mailbox changed; run search again".

Notes:
- An `id` encodes the mailbox, its UIDVALIDITY and the UID. `read` only accepts ids for INBOX or the `\All` mailbox, the two places `search` looks.
- Search uses standard IMAP `SEARCH` criteria. How `from`/`subject`/`text` match is up to the server: Gmail matches whole words and word prefixes rather than any substring.
- A malformed argument (for example `"limit": "ten"`) is rejected by the MCP layer as a protocol error, not as a tool result. Hermes counts protocol errors towards its "three failures, pause the server for 60 s" rule.
- Each tool has an in-memory hourly cap (sliding window, every call counts). Past it, calls fail with a clear message until the window frees up.

## Configuration

| Variable | Default | |
|---|---|---|
| `IMAP_USER` | — | Required. The mailbox login (your Gmail address). |
| `IMAP_PASSWORD_FILE` | — | Required. File holding the IMAP (app) password. |
| `BROKER_TOKEN_FILE` | — | Required. File holding the bearer token clients must send; at least 32 printable ASCII characters, no spaces. |
| `IMAP_HOST` | `imap.gmail.com` | IMAP server, implicit TLS. |
| `IMAP_PORT` | `993` | |
| `BROKER_LISTEN_ADDR` | `0.0.0.0:8080` | |
| `BROKER_ALLOWED_HOSTS` | `broker,localhost,127.0.0.1` | Host header values accepted on `/mcp` (an entry without a port matches any port). Change it if you rename the Compose service; any other Host gets 403. |
| `BROKER_SEARCH_CAP_PER_HOUR` | `120` | |
| `BROKER_READ_CAP_PER_HOUR` | `60` | |
| `BROKER_CALL_TIMEOUT_SECS` | `30` | Upper bound on one tool call, IMAP work included (1–600). |
| `BROKER_HTML_MAX_BYTES` | `524288` | At most this much of a message's HTML is converted to Markdown; beyond it the body is cut and `truncated` is true. Bounds the CPU a deeply nested hostile email can cost (up to about 15 s at the default, in a release build): the call timeout does not stop a conversion already running, so keep this near the default. HTML nested more than 256 levels deep is returned as plain text instead of Markdown (ADR-0003). |
| `IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS` | off | Test only. Accepts any server certificate; refused unless `IMAP_HOST` is loopback, and logged as a warning at start-up. |

Secret files are read once at start-up; a trailing newline is ignored. A missing or invalid setting stops the broker with a message naming the variable. `GET /healthz` answers `ok` without authentication; everything on `/mcp` needs `Authorization: Bearer <token>`.

Logs are one line per tool call (tool, outcome, result count, duration) and never contain subjects, addresses, bodies or secrets. The log filter is fixed in code; `RUST_LOG` is ignored on purpose.

### Gmail

Gmail needs 2-Step Verification and an [app password](https://myaccount.google.com/apppasswords) for IMAP; IMAP itself is always on. App passwords are not available for accounts with Advanced Protection or security-key-only 2-Step Verification.

## Running with Docker Compose

The image is a single static binary in an empty (`scratch`) image, running as uid 65532. It writes nothing, so it runs with a read-only root filesystem.

```yaml
services:
  broker:
    build: ./hermes-personal-broker          # path to this repository
    restart: unless-stopped
    read_only: true
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    environment:
      IMAP_USER: you@gmail.com
      IMAP_PASSWORD_FILE: /run/secrets/imap_password
      BROKER_TOKEN_FILE: /run/secrets/broker_token
    secrets: [imap_password, broker_token]
    networks: [personal]                     # no `ports:`; only containers on `personal` reach it

secrets:
  imap_password:
    file: ./secrets/imap_password            # the Gmail app password
  broker_token:
    file: ./secrets/broker_token             # e.g. openssl rand -hex 32 > secrets/broker_token

networks:
  personal: {}
```

- The `personal` network must allow outbound traffic (it must not be `internal: true`), or the broker cannot reach `imap.gmail.com:993`.
- Compose mounts file secrets with the host file's ownership and mode, so the files must be readable by uid 65532: for example `chmod 700 secrets && chmod 644 secrets/*`.
- Hermes needs the same token, as `BROKER_TOKEN` in its environment.

The matching entry in Hermes Agent's configuration:

```yaml
mcp_servers:
  broker:
    url: "http://broker:8080/mcp"
    headers:
      Authorization: "Bearer ${BROKER_TOKEN}"
    tools:
      include: [search, read]
```

If the Hermes container has `HTTP_PROXY`/`HTTPS_PROXY` set, add `broker` to its `NO_PROXY`.

The broker answers MCP 2026-07-28 stateless requests (Hermes's first choice) as well as the classic `initialize` handshake, and keeps no session state.

## Development

Requires the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it on first use) and Docker for the integration test.

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

The integration test runs the broker against a disposable Dovecot server; it never touches a real account:

```sh
docker compose -f tests/imap/compose.yaml up -d
cargo test -- --ignored --nocapture
docker compose -f tests/imap/compose.yaml down
```

It seeds messages over IMAP, then checks that `search` finds them, `read` returns the body without marking the message seen, an HTML newsletter comes back as Markdown with footnote links and no image URL, `scope: all` uses the `\All` mailbox, foreign and stale ids are refused, `/mcp` without the token gets 401, and the logs hold no mail content.

Build the image with `docker build -t hermes-personal-broker .`.

CI (`.github/workflows/ci.yml`) runs all of the above, integration test included, on every pull request, on pushes to `main` and weekly. It also:
- checks dependencies with cargo-deny against `deny.toml` (advisories, licenses, sources, and banned crates such as SMTP clients);
- builds the image, runs it read-only with no capabilities, and checks `/healthz`, the 401 on `/mcp` and a clean stop on SIGTERM;
- lints the workflows with actionlint and zizmor, and spelling with typos (`_typos.toml` lists accepted words).

`clippy.toml` turns ADR-0001 into lint errors: a direct call to one of async-imap's write or raw-command methods (`select`, `store`, `append`, `run_command`…) fails clippy, with `imap::uid_search` the one allowed raw path. It is a tripwire, not a sandbox; its header lists what it does not catch. Run the dependency and spelling checks locally with `cargo deny check` and `typos`.

## License

MIT
