# hermes-personal-broker

Mail broker that exposes mail accounts to an AI assistant over MCP, keeping the mail credentials out of the agent. Each account gets its own endpoint, with only the tools and folders its configuration allows.

The broker is the only place the mail passwords live. It serves each configured account over MCP (Streamable HTTP at `/mcp/<name>`) with up to three tools, `search`, `read` and `list_folders`, all of which only read: mailboxes are opened with `EXAMINE` (read-only) and bodies are fetched with `BODY.PEEK`, so reading never marks a message as seen, and there is no SMTP dependency. Each account lists the folders its tools may reach, and anything else, including an id forged to point elsewhere, is refused (ADR-0004). Mail is treated as untrusted input: its text only ever appears inside named result fields, HTML is converted to Markdown locally (images reduced to their alt text, so nothing in a body can render as a remote image), and nothing is fetched or followed.

## Tools

| Tool | Inputs (all optional unless noted) | Returns |
|---|---|---|
| `search` | `from`, `subject`, `text`, `since`, `before` (`YYYY-MM-DD`; `since` inclusive, `before` exclusive), `unread_only`, `folder` (default `INBOX`; a name from `list_folders`, or a special-use token such as `\All` for all mail or `\Sent`; it must be one of the account's folders), `limit` (1–50, default 20) | `total` matches, and up to `limit` messages newest first: `id`, `date`, `from`, `to`, `subject`, `unread`, `has_attachments`. No body text. |
| `read` | `id` (required, from `search`), `max_chars` (1–50000, default 20000) | `date`, `from`, `to`, `cc`, `subject`, `body` (Markdown: the parts in order, HTML converted with links inline (`[text](url)`) and images as `[image: alt]` without their URL, plain text as it is; of a plain/HTML alternative, the HTML side unless it was cut at `html_max_bytes` or has no text of its own. Text keeps the mail's own characters, without Markdown backslash escapes, except `\|` in table cells and two safety escapes: `![` becomes `!\[` and a `<` that could open an HTML tag becomes `\<`; the escapes count toward `max_chars`), `truncated` (body cut at `max_chars`, or HTML cut at `html_max_bytes`), and `attachments` as `name`, `type`, `size` only: named parts, except inline images such as logos. |
| `list_folders` | none | `folders`: the account's folders as the server names them, each with `name` and `special_use` (`\All`, `\Sent`, `\Drafts`, … or `null`). |

Results are JSON in `structuredContent`, with the same JSON as a text block for clients that only read text. Errors are tool results with `isError: true` and a fixed sentence, for example "this id is stale because the mailbox changed; run search again".

Notes:
- Each endpoint lists only the tools its account allows; calling another one fails as an unknown tool, a protocol error.
- An `id` encodes the mailbox, its UIDVALIDITY and the UID. `read` accepts it only if the mailbox is one of the account's folders. Every call resolves those folders with one `LIST`, and the broker opens the name the server listed, never a name taken from the input.
- Search uses standard IMAP `SEARCH` criteria. How `from`/`subject`/`text` match is up to the server: Gmail matches whole words and word prefixes rather than any substring.
- A malformed argument (for example `"limit": "ten"`) is rejected by the MCP layer as a protocol error, not as a tool result. Hermes counts protocol errors towards its "three failures, pause the server for 60 s" rule.
- Each account has an in-memory hourly cap per tool (sliding window, every call counts). Past it, calls fail with a clear message until the window frees up.

## Configuration

All settings come from one TOML file, named by the `BROKER_CONFIG_FILE` environment variable (ADR-0005). Secrets stay in separate files that it names. Relative paths, in the variable and in the file, are relative to the working directory.

```toml
token_file = "/run/secrets/broker_token"          # required
# listen_addr = "0.0.0.0:8080"
# allowed_hosts = ["broker", "localhost", "127.0.0.1"]
# call_timeout_secs = 30
# html_max_bytes = 524288

[accounts.personal]                               # served at /mcp/personal
address = "you@gmail.com"
tools = ["search", "read", "list_folders"]
folders = ["INBOX", "\\All"]

[accounts.personal.imap]
host = "imap.gmail.com"
port = 993
password_file = "/run/secrets/gmail_password"     # the Gmail app password

[accounts.proton]                                 # served at /mcp/proton
address = "you@proton.me"
tools = ["search", "read"]
folders = ["INBOX"]
caps = { search = 60 }

[accounts.proton.imap]
host = "127.0.0.1"
port = 1143
tls = "starttls"
password_file = "/run/secrets/bridge_password"
pinned_cert_file = "/run/secrets/bridge_cert.pem"
```

| Key | Default | |
|---|---|---|
| `token_file` | — | Required. File holding the bearer token clients must send; at least 32 printable ASCII characters, no spaces. One token covers every account. |
| `listen_addr` | `"0.0.0.0:8080"` | |
| `allowed_hosts` | `["broker", "localhost", "127.0.0.1"]` | Host header values accepted on the account endpoints (an entry without a port matches any port). Change it if you rename the Compose service; any other Host gets 403. |
| `call_timeout_secs` | `30` | Upper bound on one tool call, mail server work included (1–600). |
| `html_max_bytes` | `524288` | At most this much of a message's HTML is converted to Markdown; beyond it the body is cut and `truncated` is true. Bounds the CPU a deeply nested hostile email can cost (up to about 15 s at the default, in a release build): the call timeout does not stop a conversion already running, so keep this near the default. HTML nested more than 256 levels deep is returned as plain text instead of Markdown (ADR-0003). |
| `[accounts.<name>]` | — | At least one. `<name>` is 1–32 characters of `a-z`, `0-9` and `-`, starting with a letter or digit; it becomes the endpoint `/mcp/<name>` and the `account` label in the logs. |
| `address` | — | Required. The account's address, and the default IMAP login. |
| `tools` | — | Required, at least one of `search`, `read`, `list_folders`. The endpoint offers only these. |
| `folders` | — | Required, at least one. Mailbox names exactly as the server lists them (`INBOX` in any case), or the special-use tokens `\All`, `\Archive`, `\Drafts`, `\Flagged`, `\Junk`, `\Sent`, `\Trash` (written `"\\All"` in TOML). The tools reach these folders only: Spam and Trash stay out unless listed. |
| `caps` | `{ search = 120, read = 60, list_folders = 60 }` | Hourly calls per tool, each at least 1; unset ones keep their default. |
| `imap.host`, `imap.port` | — | Required. |
| `imap.tls` | `"implicit"` | `"implicit"` (TLS from the first byte, usually port 993) or `"starttls"` (a plain connection upgraded with STARTTLS; the login is only ever sent after TLS). |
| `imap.login` | `address` | |
| `imap.password_file` | — | Required. File holding the IMAP (app) password. |
| `imap.pinned_cert_file` | none | A PEM file with exactly one certificate. The server must present exactly that certificate; its name and expiry are not checked. Without it, the certificate must chain to a public root. |

Secret and certificate files are read once at start-up; a trailing newline is ignored. A missing or invalid setting, or an unknown key, stops the broker with a message naming the key, or the line and column of a TOML error. Apart from key and account names, the message never repeats the file's text or the paths it names, in case a secret was typed in the wrong place. `GET /healthz` answers `ok` without authentication. Every other path needs `Authorization: Bearer <token>`, and an unknown one then gets 404.

Logs are one line per tool call (account, tool, outcome, result count, duration) and never contain subjects, addresses, folder names, bodies or secrets. The log filter is fixed in code; `RUST_LOG` is ignored on purpose.

### Gmail

Gmail needs 2-Step Verification and an [app password](https://myaccount.google.com/apppasswords) for IMAP; IMAP itself is always on. App passwords are not available for accounts with Advanced Protection or security-key-only 2-Step Verification.

`folders = ["INBOX", "\\All"]` covers the inbox and All Mail. Add a label by its IMAP name: the name Gmail shows, with `/` between nested labels (`"Receipts"`, `"Work/Invoices"`), and Gmail's own folders under `[Gmail]/` (`"[Gmail]/Sent Mail"` in English; the names follow the account's language), or by role instead (`"\\Sent"`). A label with non-ASCII characters has a modified UTF-7 IMAP name (`é` is written `&AOk-`), and that is the name to use. `list_folders` shows which configured folders the server actually has.

### Proton Mail, through Proton Mail Bridge

Proton Mail speaks IMAP only through [Proton Mail Bridge](https://proton.me/mail/bridge), which runs on your machine and serves IMAP on 127.0.0.1 with its own self-signed certificate.

- Use the IMAP port, security mode, username and password that Bridge shows for the account (not your Proton password): `tls = "starttls"` for Bridge's STARTTLS mode, `"implicit"` for its SSL mode.
- Export Bridge's TLS certificate (Bridge's advanced settings offer an export) and point `pinned_cert_file` at the certificate's PEM file. The broker then accepts exactly that certificate, and nothing else, on that account.
- Bridge listens on 127.0.0.1 only, so a broker in a container cannot reach it over a Compose network. Run the broker on the same host, or give its container host networking (`network_mode: host`) and set `listen_addr` to an address only Hermes can reach.
- Start with `folders = ["INBOX"]`. Bridge's All Mail may include Spam, so check what it holds in a mail client before adding `"\\All"`.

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
      BROKER_CONFIG_FILE: /run/secrets/broker_toml
    secrets: [broker_toml, gmail_password, broker_token]
    networks: [personal]                     # no `ports:`; only containers on `personal` reach it

secrets:
  broker_toml:
    file: ./broker.toml                      # the configuration above, without the proton account
  gmail_password:
    file: ./secrets/gmail_password           # the Gmail app password
  broker_token:
    file: ./secrets/broker_token             # e.g. openssl rand -hex 32 > secrets/broker_token

networks:
  personal: {}
```

- The `personal` network must allow outbound traffic (it must not be `internal: true`), or the broker cannot reach `imap.gmail.com:993`.
- Compose mounts file secrets with the host file's ownership and mode, so the files must be readable by uid 65532: for example `chmod 700 secrets && chmod 644 secrets/* broker.toml`.
- Hermes needs the same token, as `BROKER_TOKEN` in its environment.

In Hermes Agent's configuration, each account is its own MCP server:

```yaml
mcp_servers:
  mail_personal:
    url: "http://broker:8080/mcp/personal"
    headers:
      Authorization: "Bearer ${BROKER_TOKEN}"
    tools:
      include: [search, read, list_folders]
  mail_proton:
    url: "http://broker:8080/mcp/proton"
    headers:
      Authorization: "Bearer ${BROKER_TOKEN}"
    tools:
      include: [search, read]
```

The broker already offers each endpoint only its account's tools; `tools.include` is a second filter on the Hermes side. If the Hermes container has `HTTP_PROXY`/`HTTPS_PROXY` set, add `broker` to its `NO_PROXY`.

The broker answers MCP 2026-07-28 stateless requests (Hermes's first choice) as well as the classic `initialize` handshake, and keeps no session state.

### Migrating from the environment variables

Earlier versions read environment variables and served one mailbox at `/mcp`. They are no longer read:

| Before | Now |
|---|---|
| `IMAP_USER` | `accounts.<name>.address` (and the default `imap.login`) |
| `IMAP_PASSWORD_FILE` | `accounts.<name>.imap.password_file` |
| `IMAP_HOST`, `IMAP_PORT` (defaults `imap.gmail.com`, `993`) | `accounts.<name>.imap.host`, `.port`, now required |
| `BROKER_TOKEN_FILE` | `token_file` |
| `BROKER_LISTEN_ADDR` | `listen_addr` |
| `BROKER_ALLOWED_HOSTS` (comma-separated) | `allowed_hosts` (a list) |
| `BROKER_SEARCH_CAP_PER_HOUR`, `BROKER_READ_CAP_PER_HOUR` | `accounts.<name>.caps` |
| `BROKER_CALL_TIMEOUT_SECS` | `call_timeout_secs` |
| `BROKER_HTML_MAX_BYTES` | `html_max_bytes` |
| `IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS` | removed; pin the certificate with `imap.pinned_cert_file` |

Clients change too: Hermes's `url` becomes `…/mcp/<name>`, and `search`'s `scope: "all"` becomes `folder: "\\All"`, with `"\\All"` listed in the account's `folders`.

## Manual testing

Run the broker on your machine with a configuration that is not committed: files named `*.local.toml` are ignored by git. For example `broker.local.toml`, with `listen_addr = "127.0.0.1:8080"`, `token_file = "secrets/broker_token"`, and one account whose `password_file` is under `secrets/`:

```sh
BROKER_CONFIG_FILE=broker.local.toml cargo run --release
```

The broker's output shows one line per call, with `account` and `tool` and no content.

### With the MCP Inspector

The [MCP Inspector](https://github.com/modelcontextprotocol/inspector) calls the tools directly. Its command line (Node.js required):

```sh
export BROKER_TOKEN=$(cat secrets/broker_token)
EP=http://localhost:8080/mcp/personal
npx -y @modelcontextprotocol/inspector@2.19.0 --cli "$EP" --transport http \
  --header "Authorization: Bearer $BROKER_TOKEN" --method tools/list
npx -y @modelcontextprotocol/inspector@2.19.0 --cli "$EP" --transport http \
  --header "Authorization: Bearer $BROKER_TOKEN" --method tools/call \
  --tool-name search --tool-args-json '{"folder": "\\All", "unread_only": true, "limit": 5}'
```

It exits with 3 when authentication fails, 4 when the broker is unreachable, and 5 on a tool error or an unknown tool. Its web UI, with the endpoint and header filled in, opens in the browser:

```sh
npx -y @modelcontextprotocol/inspector@2.19.0 --web --transport http \
  --server-url http://localhost:8080/mcp/personal \
  --header "Authorization: Bearer $(cat secrets/broker_token)"
```

Either way the token is on the command line, where other local users can see it in the process list.

### With Claude Code

1. Add the endpoint as an HTTP MCP server. This stores the token in `~/.claude.json` (local scope):

   ```sh
   claude mcp add --transport http mail-personal http://localhost:8080/mcp/personal \
     --header "Authorization: Bearer $(cat secrets/broker_token)"
   ```

   Or, to keep the token out of Claude Code's files, put a `.mcp.json` in a scratch directory and start `claude` there after `export BROKER_TOKEN=$(cat secrets/broker_token)`; Claude Code expands the variable, and asks before it uses a project's servers the first time:

   ```json
   {
     "mcpServers": {
       "mail-personal": {
         "type": "http",
         "url": "http://localhost:8080/mcp/personal",
         "headers": { "Authorization": "Bearer ${BROKER_TOKEN}" }
       }
     }
   }
   ```
2. `claude mcp list` shows `mail-personal` as connected. In a session, `/mcp` lists it with its tools (`mcp__mail-personal__search`, …).
3. Try "list my mail folders", "search my unread mail from the last 3 days", then "read the newest one".
4. Remove a tool from the account's `tools` and restart the broker: `/mcp` no longer lists it. To also block a tool on Claude Code's side, add its name to `permissions.deny` in `.claude/settings.json`, for example `"mcp__mail-personal__read"`.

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

It seeds messages over IMAP and serves the test mailbox as two accounts: `alpha` over implicit TLS with all three tools and the folders `INBOX`, `\All` and a label, and `beta` over STARTTLS with `search` and `read` on `INBOX`, both pinned to the certificate the test captures from the server. It then checks that each endpoint lists only its tools, `list_folders` returns the configured folders only, `search` finds messages in each of them, `read` returns the body without marking the message seen, an HTML newsletter comes back as Markdown with inline links and no image URL, unconfigured folders and ids pointing at them are refused (Junk and Drafts exist on the server), a wrong pin fails the TLS handshake, stale ids are refused, `/mcp` paths without the token get 401 and an unknown account 404, and the logs hold no mail content or folder names.

Build the image with `docker build -t hermes-personal-broker .`.

CI (`.github/workflows/ci.yml`) runs all of the above, integration test included, on every pull request, on pushes to `main` and weekly. It also:
- checks dependencies with cargo-deny against `deny.toml` (advisories, licenses, sources, and banned crates such as SMTP clients);
- builds the image, runs it read-only with no capabilities from a TOML configuration, and checks `/healthz`, the 401 on an account endpoint and a clean stop on SIGTERM;
- lints the workflows with actionlint and zizmor, and spelling with typos (`_typos.toml` lists accepted words).

`clippy.toml` turns ADR-0004's limits into lint errors: a direct call to one of async-imap's write or raw-command methods (`select`, `store`, `append`, `run_command`…) fails clippy unless it sits in a named function with its own `#[expect]`; today the two raw-command paths are `imap::uid_search` and `imap::starttls`. It is a tripwire, not a sandbox; its header lists what it does not catch. Run the dependency and spelling checks locally with `cargo deny check` and `typos`.

## License

MIT
