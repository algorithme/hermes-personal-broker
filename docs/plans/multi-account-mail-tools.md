# Plan: multiple mail accounts, per-account tools and auth, write tools

## Context

Today the broker exposes one IMAP mailbox (Gmail, app password) to Hermes Agent at `/mcp`, through two read-only tools: `search` and `read`. You want each email address configured on its own: how the broker authenticates to it, what it is called, and which tools the agent can see and call. You also want the missing tools (folders, mark read/unread, drafts, sending with a recipient allow-list), mail bodies returned as Markdown, and a way to try the broker from your Claude Code instance. The work happens in a git worktree and lands as four PRs: Markdown bodies first and independent, then three stacked PRs.

## 1. Non-negotiables

**How it works today (`src/`):**
- `config.rs` reads env vars and secret files into `Config`, which holds one `ImapConfig`.
- `lib.rs::app` mounts one stateless rmcp `StreamableHttpService` at `/mcp`, behind `http::require_bearer` (attached with `route_layer`) and the Host allow-list.
- `tools.rs::Broker` offers `search` and `read`. `tools::call` applies an hourly `caps::HourlyCap` and the call timeout, then logs one line.
- `imap.rs` opens one TLS connection per call (`connect`). It uses only LOGIN, LIST (`resolve_all`), EXAMINE, `uid_search` (the only raw-command path, with terms sent as literals) and UID FETCH with BODY.PEEK.
- `id.rs::MessageId` encodes the mailbox, its UIDVALIDITY and the UID. `read` accepts ids only for INBOX or the `\All` mailbox.
- `message.rs::extract` builds the `read` body:
  - it prefers the non-blank text/plain parts;
  - otherwise it converts up to `html_max_bytes` of HTML to plain text with html2text (`html_to_text`), keeping links as text footnotes;
  - it runs in `spawn_blocking`, and the panic hook withholds the panic message.
- `AcceptAnyCertForTests` plus the `IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS` flag exist only so the tests can run against Dovecot.

**Standing constraints, and how this plan honors them:**
- **ADR-0001 (read-only by construction).** It forbids SMTP, STORE, APPEND, SELECT and new raw-command paths until it is superseded. Mark read, drafts, send, STARTTLS and wider folder reach all need that. So **ADR-0004 is written and accepted first, in PR A, before any code** (§9). In PR A the reason strings in `clippy.toml`, `deny.toml` and the CI step names move to ADR-0004. PR M stays within ADR-0001: it changes only how HTML is turned into text, which ADR-0003 records.
  - COPY, MOVE, EXPUNGE, DELETE, CREATE, RENAME and CLOSE stay banned.
  - Each new write runs inside one named function with an `#[expect(clippy::disallowed_methods, reason = "ADR-0004: …")]`, and sends only constant queries and numeric UID sets.
- **ADR-0002 (stateless rmcp, bearer token, Host allow-list, fixed log filter).**
  - Kept. One token covers every account endpoint, and every path under `/mcp`, including unknown ones, sits behind it.
  - ADR-0002 gets an explicit revision note (§9).
- **Mail is untrusted; logs and errors carry no mail content and no secrets.**
  - The per-call log line gains `account=<name>`, a label the operator chooses. It never carries addresses, recipients, subjects, folder names or bodies.
  - Config parse errors print only a message plus line and column, never the source line, which could be a mistyped secret.
  - SMTP and IMAP server text is reduced to static kinds.
- **The repository is public.** README examples use placeholders, and `.gitignore` gains `*.local.toml`. `secrets/` is already ignored.
- **Docker and CI.** The image stays scratch-based with a read-only root and uid 65532. The CI smoke test writes a TOML config instead of env vars. The clippy guard-path check and `cargo deny` keep running.
- **Hostile HTML must not take the broker down.**
  - htmd walks the DOM recursively with no depth limit (`htmd-0.7.0/src/dom_walker.rs`). A deeply nested email could overflow the stack, and a stack overflow aborts the whole process; it isn't a catchable panic.
  - So the tree is parsed once (`html_to_tree`) and its depth measured iteratively before conversion. A tree past the limit is flattened to text instead.
  - The byte budget (`html_max_bytes`) still bounds the input.
- **Pre-PR gate (your request).** Before each PR is opened (M, A, B, C), I give you MCP Inspector instructions for that PR's changes, to run against your own Gmail account (§7, "Pre-PR gate"). The PR is opened only after you confirm. I don't run those checks against your real mailbox myself.
- **Git.**
  - Work in a worktree: `EnterWorktree`, or `git worktree add`, starting from `main`.
  - Branches: `feat/markdown-bodies` (PR M, from `main`, independent), then `feat/multi-account` (PR A, after M), then `feat/flags-and-drafts` (PR B, stacked on A), then `feat/send` (PR C, stacked on B).

**Scope.**

In:
- several accounts configured in one TOML file;
- per account:
  - a name, the address and an optional display name;
  - IMAP (and SMTP) auth: login plus a password file, TLS `implicit` or `starttls`, and an optional pinned certificate for Proton Bridge;
  - `tools` and `folders` permissions;
  - a recipient allow-list;
- new tools: `list_folders`, `mark_read`, `mark_unread`, `save_draft` and `send`;
- reply threading;
- `read` bodies as Markdown: the HTML part converted with htmd, with links as reference-style footnotes and images as alt text only;
- the Claude Code test instructions.

Out:
- OAuth2/XOAUTH2;
- attachments and HTML bodies in outgoing mail;
- move, archive, delete and labels;
- per-client tokens;
- saving sent mail to Sent (Gmail and Proton do that themselves);
- non-ASCII (SMTPUTF8/IDN) addresses.

**Success criteria (observable):**
1. One broker serves two accounts at `/mcp/<a>` and `/mcp/<b>`. Each endpoint lists exactly the tools in its account's `tools` setting, and calling any other tool fails as an unknown tool.
2. An account logs in either with implicit TLS (public CA) or with STARTTLS and a pinned certificate. A wrong pin fails. A server that refuses STARTTLS never receives LOGIN.
3. `search`, `read`, `mark_*` and `in_reply_to` reach only the account's configured `folders`, even when given forged ids.
4. `mark_read` and `mark_unread` change `\Seen` on the server, and a refused STORE is an error, not a success. `save_draft` puts a message in `\Drafts`. `send` delivers only when every To, Cc and Bcc recipient is on the allow-list, and the same rule applies to draft recipients. If any recipient fails, nothing is sent or saved.
5. Logs hold no addresses, subjects, bodies, folder names or secrets. The integration test checks this.
6. After following the README section "Testing with Claude Code", `claude mcp list` shows the endpoint connected and `/mcp` lists its tools.
7. On a message with both HTML and plain parts, `read` returns the HTML converted to Markdown:
   - headings, emphasis and lists are kept;
   - links are `[text][n]` with `[n]: url` definitions at the end;
   - an image becomes `[image: alt]`, with no URL anywhere in the body;
   - no raw HTML remains.

   A message nested 100 000 levels deep within the byte budget returns flattened text, and the broker keeps running.

**Evidence (audit and challenge).**
- **Scoped audit:** I read in full all of `src/` and `tests/` and the config and CI files this plan touches. The one deferral marker is `src/imap.rs:132` (`shortcut: read downloads the whole message`). It is unchanged, and the reply path fetches headers only.
- **API facts checked in the local crate sources:**
  - rmcp 3.13: `ToolRouter` with a public `map`, and `#[tool_handler(router = …)]`.
  - async-imap 0.12:
    - `examine` and `append` quote mailbox names;
    - `uid_store` formats its query unescaped and drops the tagged NO/BAD reply;
    - `Client::into_inner` drops the read buffer.
  - mail-send 0.7:
    - `new_with_tls_connector`;
    - a `connect()` whose return type guarantees TLS;
    - `RCPT TO:<…>` written unescaped;
    - `connect_plain` and `allow_invalid_certs` exist;
    - it always pulls in `rustls-platform-verifier`.
  - toml: its error `Display` echoes the source line.
  - axum `route_layer`: unmatched paths skip the layer.
  - rustls-pki-types `PemObject`, and `base64` 0.23, are already in `Cargo.lock`.
- **Claude Code docs:**
  - `.mcp.json` expands `${VAR}` in `headers`;
  - tool names have the form `mcp__<server>__<tool>`;
  - `permissions.deny` accepts them.
- **Independent design challenge:** done by a fresh read-only agent, and its findings are reconciled below. They led to:
  - fixes: parse errors that could leak secrets, a fail-closed tool filter, STORE verification, auth on unknown routes, strict ASCII address validation, the mail-send insecure-method tripwire, a separate timeout message for send, and a check that the reply headers taken from hostile mail are well formed;
  - simplifications: the subject is no longer derived for replies, the insecure-cert flag is removed in favor of pinning in tests, instructions are static, and `scope` is merged into `folder`;
  - splitting the accounts and write work into three PRs (the Markdown PR was added later, at your request).
- **htmd 0.7 sources:**
  - recursive `dom_walker` with no depth limit;
  - public `html_to_tree`, and `convert(&Tree)`;
  - `Node::first_child/next_sibling/parent`, so walks can be iterative;
  - `LinkStyle::Referenced`, `skip_tags`, `add_handler`;
  - `TranslationMode::Pure` by default;
  - depends on html5ever 0.40, the version already in `Cargo.lock`.

## 2. Decisions

Settled with you in this session:

| # | Fork | Chosen |
|---|---|---|
| D1 | New tools | `list_folders`, `mark_read`, `mark_unread`, `save_draft`, `send` |
| D2 | Exposing accounts | One endpoint per account, `/mcp/<name>`, with unchanged tool names |
| D3 | Config source | A TOML file at `BROKER_CONFIG_FILE`. The old `IMAP_*`/`BROKER_*` env vars are removed (breaking; you are the only deployer) |
| D4 | Auth | Password LOGIN (app password), and Proton Bridge (STARTTLS plus pinned cert). OAuth2 later |
| D5 | Allow-list matching | Exact addresses and `@domain` entries, ASCII case-insensitive. Subdomains are not included |
| D6 | Folder reach | A per-account `folders` list of names or special-use tokens (`\All`, `\Sent`, …). Junk and Trash are reachable only when listed |
| D7 | SMTP crate | `mail-send` 0.7 with `mail-builder` |
| D8 | Replies | Optional `in_reply_to` on `save_draft` and `send` |
| D9 | Draft recipients | Every draft recipient (To, Cc, Bcc) must pass the allow-list, the same rule as `send` |
| D10 | Markdown converter | `htmd` 0.7 (Apache-2.0, on the html5ever 0.40 we already use), behind an iterative depth guard. html2text is removed |
| D11 | Body source | HTML first, converted to Markdown, falling back to the plain part. If the HTML yields only blank text, the plain part is used |
| D12 | Links and images | Links become reference footnotes (`LinkStyle::Referenced`, `Full`). An image becomes its alt text, `[image: alt]`, or nothing, and never carries a URL |

Chosen without asking: each is the smaller option, or repository convention already settles it. Object at approval if any is wrong.
- **`folders` is required** and has no default, just like `tools`. Proton Bridge's `\All` may include Spam (unverified), so a universal default could expose it. The README shows `["INBOX", "\\All"]` for Gmail and `["INBOX"]` for Proton.
- **`search.folder` replaces `scope`.** `folder` takes a name from `list_folders` or a special-use token, and defaults to `"INBOX"`. The deploy breaks anyway, and one parameter is simpler than two.
- **`subject` is required on `save_draft` and `send`**, including for replies: the agent writes its own "Re: …". Deriving the subject would copy hostile, decoded header text into a new message.
- **`IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS` and `AcceptAnyCertForTests` are removed.** The tests pin the certificates they capture from Dovecot and Mailpit, so there is no longer an "accept any certificate" code path.
- **Instructions stay static and generic** (`#[tool_handler(instructions = …)]`), because `tools/list` already shows each endpoint's tools.
- **One bearer token** for all endpoints, per ADR-0002. A leaked token now also allows sending, but only to allow-listed recipients, and the README says so.
- **Pinning matches exact DER bytes.** The handshake signature is still verified; name and expiry are not, because Bridge's self-signed cert is issued for 127.0.0.1.
- **Markdown output details:**
  - **The depth limit is a code constant**, `MAX_HTML_DEPTH = 256`, not a setting. A deeper tree falls back to flattened text, collected iteratively from the same parsed tree with blank lines between block elements. The mail stays readable and the call doesn't fail.
  - **Plain-text parts are returned as they are**, except that `![` is escaped to `!\[`. Without that, text written in a plain-text mail could still render as a remote image in a Markdown client.
  - **The HTML is parsed in "pure" mode** (htmd's default). `script`, `style` and `head` are skipped, and no raw HTML is ever emitted.
- **Settings that don't apply are ignored, with a warning at start-up.** `smtp` is required only when `send` is enabled; the allow-list only when `send` or `save_draft` is. Removing a tool from `tools` therefore needs no other config edit.

## 3. Models

**Changed: `config::Config`.**
- Fields: `listen_addr`, `allowed_hosts`, `token: Secret`, `call_timeout`, `html_max_bytes`, `accounts: Vec<AccountConfig>`.
- It is built only from the TOML file and the secret and cert files it names.
- `#[serde(deny_unknown_fields)]` is set on every table.
- Errors name the key path, e.g. `accounts.proton.imap.password_file: cannot read …`. A TOML syntax error gives only a message and the line and column.
- `search_cap`, `read_cap`, `imap` and the insecure flag are gone from this struct.

**New: `config::AccountConfig`** is one mailbox, and it is the unit of permission.

| Field | Rules |
|---|---|
| `name` | The TOML table key, matching `[a-z0-9][a-z0-9-]{0,31}`. It becomes the URL segment and the log label |
| `address` | Required. It is checked by the same strict ASCII validator as recipients, because it becomes MAIL FROM, the From header and the login default |
| `display_name` | Optional. Control characters are rejected |
| `tools: BTreeSet<Tool>` | Required, non-empty |
| `folders: Vec<FolderRule>` | Required, non-empty |
| `recipient_allowlist: AllowList` | Required and non-empty when `send` or `save_draft` is in `tools`; otherwise ignored, with a warning |
| `imap: ServerConfig` | Required |
| `smtp: Option<ServerConfig>` | Required when `send` is enabled; otherwise ignored, with a warning |
| `caps: Caps` | Hourly caps per tool. Defaults: search 120, read 60, list_folders 60, mark_read 60, mark_unread 60, save_draft 20, send 10. Each is at least 1 |

**Changed: `config::ImapConfig` becomes `config::ServerConfig`**, because SMTP uses it too.
- Fields: `host` and `port` (both required), `tls: TlsMode`, `login` (defaults to `address`), `password: Secret`, and `pinned_cert: Option<CertificateDer<'static>>`, loaded from a PEM file that must hold exactly one certificate.
- In the `smtp` section, `login`, `password_file` and `pinned_cert_file` default to the values from `imap`.

**New small types:**
- `TlsMode { Implicit (default), StartTls }`.
- `Tool { Search, Read, ListFolders, MarkRead, MarkUnread, SaveDraft, Send }`. Its serde names are the MCP tool names. A unit test checks that this set equals the names in `Broker::tool_router()`.
- `FolderRule { Name(String), SpecialUse(SpecialUse) }`.
  - A `\All`/`\Sent`/`\Drafts`/`\Archive`/`\Flagged`/`\Junk`/`\Trash` string becomes a special-use token. Anything else is a raw mailbox name.
  - The same parser handles `search.folder`.
  - An INBOX name matches case-insensitively.
- `compose::Address`: a validated ASCII `local@domain`.
  - The local part allows `[A-Za-z0-9.!#$&'*+/=?^_`{|}~-]` and excludes `%`. Domain labels allow `[A-Za-z0-9-]`, joined by dots.
  - The whole address is at most 254 characters.
  - It is lowercased with `to_ascii_lowercase`.
  - The same string is used for the allow-list check, the header and the SMTP envelope.
- `compose::AllowList { addresses, domains }`. `permits(&Address)` returns true on an exact match, or when the address's domain equals a listed domain.

**Tool input and output (`tools.rs`):**
- `SearchInput`: `scope` becomes `folder: Option<String>`.
- `ListFoldersOutput { folders: [Folder { name, special_use: Option<String> }] }` returns only the folders this account can reach. `name` is the server's name, exactly as listed.
- `MarkInput { ids: Vec<String> }` takes 1–50 ids and returns `MarkOutput { updated: u32 }`.
- `ComposeInput { to, cc, bcc: Vec<String>, subject: String, body: String, in_reply_to: Option<String> }`:
  - at most 20 recipients in total, and at least one for `send`;
  - subject: 1–500 characters, no control characters;
  - body: at most 100 000 characters; only `\n` and `\t` among control characters; normalized to CRLF.
- Outputs: `SaveDraftOutput { folder }` and `SendOutput { recipients: u32 }`.

**Changed: `tools::BrokerError`.**
- `MailboxNotAllowed`: the message now says the id "is not in a folder available to this account; use list_folders".
- New variants, each with a fixed sentence that never echoes input:
  - `FolderNotAllowed`;
  - `NoDraftsMailbox`;
  - `RecipientNotAllowed`;
  - `StoreFailed`;
  - `SendUncertain`: "the mail server did not confirm in time; the message may have been sent, check Sent before retrying". It is used when `send` times out;
  - `Smtp(&'static str)`, with kinds `smtp_io`, `smtp_tls`, `smtp_auth`, `smtp_rejected` and `smtp_other`.

**Changed: `tools::State` becomes a per-account `Account`**, holding the config and one `HourlyCap` per tool. It is shared with `Limits { call_timeout, html_max_bytes }`.

**Changed: `tools::ReadOutput.body`** (PR M). Its meaning becomes "Markdown: the HTML part converted, or the plain part as is". `truncated` still covers both the HTML budget cut and the `max_chars` cut. The field names stay the same, so the schema doesn't change.

**Reused unchanged:** `MessageId` (ids are scoped by their endpoint), `Criteria`, `message::{summary, truncate_chars, counts_as_attachment}`, `HourlyCap`, `Secret`, `http::require_bearer`.

**Recorded limitations:**
- `// shortcut: folder names are returned and matched raw (modified UTF-7; quoted names with " or \ are unreachable, fail-closed), revisit if real folder names hit it.`
- `// shortcut: ASCII-only addresses (no SMTPUTF8/IDN), revisit if a needed recipient is non-ASCII.`

## 4. Functions

| Owner | Operation | Purpose / contract |
|---|---|---|
| `message` | `extract` (changed, PR M) | HTML first: every non-blank HTML part within the byte budget goes through `html_to_markdown`. If that yields only blank text, the plain parts are used, each through `escape_images`. Still runs in `spawn_blocking` |
| `message` | `html_to_markdown(html) -> String` (new; replaces `html_to_text`) | Builds one `htmd::HtmlToMarkdown` (`Referenced`/`Full` links, skips `script`/`style`/`head`, its own `img` handler gives alt text only), then `html_to_tree`. If `max_depth(tree) > MAX_HTML_DEPTH` it returns `flatten_text(tree)`, otherwise `convert(&tree)`. A conversion error gives the flattened text |
| `message` | `max_depth(root)`, `flatten_text(root)` (new) | Iterative walks using `first_child`/`next_sibling`/`parent`; no recursion |
| `message` | `escape_images(plain)` (new) | Replaces `![` with `!\[` |
| `config` | `Config::from_env()` (changed) | Reads `BROKER_CONFIG_FILE` and calls `from_toml` |
| `config` | `Config::from_toml(text, read_file)` (new) | Parses, validates, and reads the secret and cert files through `read_file`, which tests can inject. Builds error text from `toml::de::Error::message()` plus the line and column |
| `config` | `read_secret` (reused); `read_pinned_cert` (new) | `read_pinned_cert` uses `PemObject` and requires exactly one certificate |
| `lib` | `app(&Config)` (changed) | Builds an inner router: one `route_service("/<name>", svc)` per account, then `.fallback(404)`, then `.layer(require_bearer)` (not `route_layer`). It is mounted with `nest("/mcp", inner)`. Without a token, `/mcp`, `/mcp/x` and `/mcp/<name>` all get 401. With a token, an unknown name gets 404 |
| `tools` | `Broker::new(account, limits)` (changed) | Takes `Broker::tool_router()` and runs `router.map.retain(\|n, _\| allowed.contains(n))`, which denies by default. The result is stored in an `Arc` and used through `#[tool_handler(router = …, instructions = …)]` |
| `tools` | `search`, `read` (changed); `list_folders`, `mark_read`, `mark_unread`, `save_draft`, `send` (new) | Thin wrappers over `call()`, using the account's cap for that tool |
| `tools` | `call()` (changed) | Adds `account` to the log line. For `send`, a timeout becomes `SendUncertain` |
| `imap` | `connect(cfg)` (changed) | Implicit TLS, or StartTls: TCP, then the greeting, then `starttls`, then TLS (no second greeting), then LOGIN. Any failure before TLS gives `imap_starttls`, and LOGIN is never sent |
| `imap` | `starttls(client)` (new) | Sends the constant `STARTTLS` with `run_command_and_check_ok`, then `into_inner()`, which drops any buffered plaintext. This is the second raw-command path, constant text only |
| `imap` | `tls_config(cfg)` (changed) | Uses webpki roots, or the `PinnedCert` verifier: exact DER match, plus the rustls handshake-signature checks. Shared with SMTP. Replaces `AcceptAnyCertForTests` |
| `imap` | `reachable(session, rules) -> Vec<Folder>` (new; replaces `resolve_all`) | Runs one LIST and resolves the rules to the names the server lists. Callers EXAMINE or SELECT the name exactly as listed, never the string decoded from an id |
| `imap` | `resolve_target(session, rules, mailbox_or_token)` (new) | Gate shared by search, read, mark and reply. A target that is not reachable gives `FolderNotAllowed` or `MailboxNotAllowed`, and it returns the listed name |
| `imap` | `search`, `read`, `list_folders` | Go through the gate |
| `imap` | `set_seen(cfg, rules, ids, seen)` (new, PR B) | Groups ids by mailbox. Per mailbox: gate, SELECT, freshness check, then `UID STORE <set> ±FLAGS.SILENT (\Seen)`. Then `UID FETCH <set> (UID FLAGS)` and counts the requested UIDs whose `\Seen` state matches. A UID that exists but doesn't match gives `StoreFailed`. Ends with LOGOUT, never CLOSE |
| `imap` | `reply_headers(session, rules, id)` (new, PR B) | Gate, then a BODY.PEEK of MESSAGE-ID and REFERENCES only, parsed by mail-parser. Keeps only bare ids that are printable ASCII without `<>` or space, at most 20 references |
| `imap` | `append_draft(cfg, bytes)` (new, PR B) | LIST for `\Drafts` (none gives `NoDraftsMailbox`), then APPEND with `(\Seen \Draft)` |
| `compose` | `Address::parse`, `AllowList::permits`, `validate(input, for_send)` (new, PR B) | Every recipient must pass, or nothing happens |
| `compose` | `build(account, input, reply, include_bcc) -> Vec<u8>` (new, PR B) | Built with mail-builder. The Message-ID domain is the account's domain. Bcc is kept in drafts and left out of the bytes for sends |
| `smtp` | `send(cfg, from, envelope_rcpts, bytes)` (new, PR C) | mail-send with `new_with_tls_connector(tls_config)`, `implicit_tls(mode == Implicit)` and `helo_host(account domain)`, so the machine's hostname never leaks. The explicit envelope holds exactly the validated recipients. Errors become static `Smtp` kinds |

## 5. Diagram

Component view:

```
 Hermes Agent ─┐  Authorization: Bearer <one token>  (ADR-0002)
 Claude Code ──┤  POST /mcp/<name>
               ▼
 ┌──────────────────────────── broker (axum) ────────────────────────────────┐
 │ nest("/mcp"): require_bearer (all paths, fallback 404) ─▶ rmcp Host check │
 │   /mcp/personal ─▶ Broker{personal}     /mcp/proton ─▶ Broker{proton}     │
 │   Broker{acct}: ToolRouter retained to acct.tools · HourlyCap per tool    │
 │        │ search/read/list_folders/mark_*         │ save_draft · send      │
 │        ▼                                         ▼                        │
 │  imap.rs: resolve_target() gate on acct.folders  compose.rs: Address +    │
 │  connect: implicit TLS | STARTTLS                AllowList gate (all rcpt)│
 │  verifier: webpki roots | PinnedCert ◀── shared ──▶ smtp.rs (mail-send)   │
 └──────────┼──────────────────────────────────────────────┼─────────────────┘
            ▼                                              ▼
   imap.gmail.com:993 · Bridge:1143              smtp.gmail.com:465 · Bridge:1025
```

Config model:

```
Config 1──* AccountConfig ──1 ServerConfig(imap)
                         └──0..1 ServerConfig(smtp)          [used iff Tool::Send]
AccountConfig: name · address · display_name · tools{Tool} · folders[FolderRule]
               · recipient_allowlist(AllowList) [used iff Send|SaveDraft] · caps
```

`read` body pipeline (PR M):

```
raw message ─mail-parser─▶ HTML parts?
   ├─ yes ─▶ cut at html_max_bytes ─▶ htmd::html_to_tree (iterative parse)
   │            └─ max_depth ≤ 256 ? ─ yes ─▶ htmd convert (footnote links, img → [image: alt])
   │                                   └ no ──▶ flatten_text (iterative)
   │         result blank? ─ yes ─▶ plain path
   └─ no  ─▶ plain parts ─▶ escape_images ("![" → "!\[")
 ─▶ truncate_chars(max_chars) ─▶ ReadOutput.body (Markdown)
```

Sequence for `send` (`save_draft` is the same up to `build`, with `include_bcc = true`, then `append_draft`):

```
agent ─send{to,cc,bcc,subject,body,in_reply_to?}─▶ Broker{acct}
  cap.try_take(send) ─ no ─▶ RateLimited
  compose::validate (Address::parse each rcpt, sizes) ─ bad ─▶ InvalidInput
  ∀ rcpt ∈ to∪cc∪bcc: allowlist.permits ─ any no ─▶ RecipientNotAllowed  (no connection made)
  [in_reply_to] imap::connect → resolve_target gate → reply_headers (BODY.PEEK) → logout
  compose::build(include_bcc = false)
  smtp::send(envelope = to∪cc∪bcc) ─ TLS-typed connect ─▶ SMTP server
  ◀─ {recipients: n} | SendUncertain on timeout     log: account, tool, outcome, count, ms
```

## 6. File tree

**PR M: `feat/markdown-bodies`.** From `main`; independent, and merged first.
```
docs/adr/0003-return-mail-bodies-as-markdown-with-htmd.md   # new via adr skill; depends on 0001
docs/adr/0001-…md, INDEX.md       # revision note: html2text in the stack → htmd; regenerated
docs/plans/multi-account-mail-tools.md   # this plan, saved after approval
src/message.rs       # HTML-first extract, html_to_markdown, depth guard, flatten_text, escape_images
src/tools.rs         # ReadOutput.body doc and the read tool description: "Markdown"
Cargo.toml / .lock   # + htmd; − html2text
deny.toml            # unsound comment: html2text → htmd/html5ever on the hostile-mail path
tests/integration.rs # seed a multipart/alternative HTML message; check Markdown, footnotes, no image URL
README.md            # read row, BROKER_HTML_MAX_BYTES text, "HTML is converted to Markdown"
inventory.md         # refreshed manifest hash
```

**PR A: `feat/multi-account`.** Accounts, auth, permissions, folders: the read side. Branches from `main` after PR M merges.
```
docs/adr/0004-scope-mailbox-access-per-account.md          # new via adr skill; supersedes 0001
docs/adr/0005-accounts-in-toml-one-mcp-endpoint-each.md     # new via adr skill; depends on 0002
docs/adr/0001-…md, 0002-…md, INDEX.md   # 0001 → superseded; 0002 revision note; regenerated
src/config.rs        # TOML model and validation, error formatting, TlsMode/Tool/FolderRule/Caps; insecure flag removed
src/lib.rs           # nest("/mcp") with a bearer layer and a 404 fallback; one service per account
src/main.rs          # BROKER_CONFIG_FILE; the start-up log lists account names only
src/tools.rs         # per-account Broker, retained router, list_folders, folder param
src/imap.rs          # STARTTLS, PinnedCert, reachable/resolve_target; AcceptAnyCertForTests removed
Cargo.toml / .lock   # + toml; dev + base64 (PEM in tests); description updated
clippy.toml          # reasons cite ADR-0004; header names starttls as the second raw path
deny.toml            # reason strings cite ADR-0004 (the SMTP bans stay until PR C)
tests/integration.rs # two accounts (implicit TLS, STARTTLS with a captured pin), folders, permissions, logs
tests/imap/compose.yaml      # publish Dovecot 31143 (STARTTLS) as well
tests/imap/all-mail.conf → mailboxes.conf   # + a folder named by a nonce at run time, Junk (\Junk), Drafts (\Drafts)
.github/workflows/ci.yml     # smoke test writes broker.toml; checks 401 on /mcp/<name>; step names
.gitignore           # *.local.toml
README.md            # TOML config, Proton Bridge, Hermes URL, Testing with Claude Code
.contexts/index.md   # read-only sentence → ADR-0004 scoped-access rules
inventory.md         # manifest hash refreshed (update-manager)
```

**PR B: `feat/flags-and-drafts`.** IMAP writes; stacked on A.
```
src/compose.rs       # new: Address, AllowList, validation, mail-builder message
src/imap.rs          # set_seen (STORE plus verifying FETCH), reply_headers, append_draft
src/tools.rs         # mark_read, mark_unread, save_draft, plus their I/O types and errors
src/lib.rs           # mod compose
Cargo.toml / .lock   # + mail-builder
tests/integration.rs # mark, draft, reply, forged ids, allow-list on draft recipients
README.md            # tool table, allow-list
inventory.md
```

**PR C: `feat/send`.** SMTP; stacked on B.
```
src/smtp.rs          # new: mail-send with the shared TLS config and explicit envelope
src/tools.rs         # send tool, SendUncertain
src/lib.rs           # mod smtp
Cargo.toml / .lock   # + mail-send (default-features off; builder, aws_lc_rs, tls12)
clippy.toml          # + mail-send connect_plain, allow_invalid_certs, SmtpClientBuilder::new
deny.toml            # unban mail-send; keep lettre and async-smtp banned; any new licenses it pulls in
tests/integration.rs # send: allowed, mixed allowed+refused, refused; Mailpit API checks
tests/imap/compose.yaml      # + Mailpit (requires STARTTLS), digest-pinned
README.md            # send, the leaked-token note, Gmail @domain caveat
docs/adr/0004-…md, INDEX.md  # → implemented
inventory.md
```

## 7. Tests

The existing tests are adapted to the TOML config (`lib.rs::test_app`, `integration::test_config`) and must keep passing.

**Unit tests (`cargo test`):**

| PR | Area | Scenario | Risk covered | Expected |
|---|---|---|---|---|
| M | message | multipart/alternative with `<h1>`, `<b>`, `<ul>` and two `<a>` elements | wrong source part; lost structure | HTML part used; `# `, `**`, `- `, `[text][1]` and `[1]: url` |
| M | message | `<img src="https://t/p.gif" alt="Logo">`, an image without alt, and a link wrapping an image | tracking-pixel or exfiltration URL in the output | `[image: Logo]`; the body contains no `https://t` |
| M | message | `<script>`, `<style>`, inline `<span style>`, `<table>` | raw HTML or CSS leaking into the output | text only; no `<` tag in the output |
| M | message | HTML text node `![x](https://e/a)` and `[y](https://e/b)` | hostile text becoming a live image or link | escaped by htmd; no unescaped `![` |
| M | message | plain-only mail containing `![x](https://e/a)` | image syntax in a plain-text mail | `!\[x](…)` |
| M | message | HTML that converts to blank (image-only) next to a plain part | empty body | plain part used |
| M | message | 100 000 nested `<div>` within 512 KiB, run on a test thread with the default 2 MiB stack | stack overflow aborting the broker | returns flattened text; the test process survives |
| M | message | Depth exactly 256, and 257 | an off-by-one in the guard | 256 converts; 257 is flattened |
| M | message | HTML cut at the byte budget in the middle of a tag; multibyte text at the cut | panic; broken UTF-8 | `truncated` true; valid output |
| A | config | Two accounts (Gmail + Bridge) | defaults and inheritance | smtp inherits login, password and pin; caps default |
| A | config | Unknown key; bad name; unknown tool; empty tools or folders | silent typos | error naming the key path |
| A | config | A TOML syntax error on a line holding `password = "s3cret"` | secret in the logs | error has line and column, not `s3cret` |
| A | config | `send` without smtp or allow-list; `smtp` present without `send` | half-configured send; brittle edits | the first is an error; the second starts with a warning |
| A | config | Missing password or cert file; a PEM with 0 or 2 certs; Debug output | secret leaks, wrong pin source | error names the path; `[redacted]` |
| A | tools | The `Tool` name set equals the `Broker::tool_router()` names | a tool exposed on every account (fail-open) | sets are equal |
| A | folders | Rules checked against a fake LIST: INBOX case, the `\All` token, an unlisted Junk, a forged name | a forged id reaching Spam | only configured folders resolve, under their listed names |
| A | tls | `PinnedCert` with the same DER and with another DER | the pin not enforced | accept, reject |
| A | imap | A fake server in the process answers `STARTTLS` with `BAD` | plaintext LOGIN downgrade | `imap_starttls`; the server never sees `LOGIN` |
| A | lib | No token: `/mcp`, `/mcp/x`, `/mcp/a` give 401. Token: `/mcp/x` gives 404. Evil Host gives 403 | auth hole on the new routes | as listed |
| A | lib | `tools/list` on an account with `["search","read"]`, then a call to `list_folders` | the filter missing | exactly 2 tools; unknown-tool error |
| B | compose | CR/LF in the subject; `a@b@c`; `x%y@d`; `"q"@d`; `<a@d>`; U+212A; more than 20 recipients; oversized body | header or SMTP-command injection | `InvalidInput` |
| B | compose | Allow-list: exact, case, `@domain`, `x@sub.domain`, `x@domain.evil` | allow-list bypass | only exact and same-domain matches pass |
| B | compose | Reply: References and In-Reply-To set; ids with spaces, `<>` or CRLF dropped; references capped | header injection from hostile mail | as listed |
| B | compose | Draft bytes keep Bcc; send bytes don't; LF becomes CRLF | Bcc leak; malformed message | as listed |

**Integration tests (`cargo test -- --ignored`; Dovecot, plus Mailpit in PR C).** The test captures each server's leaf certificate over TLS and pins it, so no "accept any certificate" code remains.
- **PR M:**
  - A seeded multipart/alternative message (HTML with a link and a remote image) comes back from `read` as Markdown with a footnote link and no image URL.
  - The existing plain-text seed still reads the same.
  - The logs hold no link URLs.
  - Manually, once in `--release`: time `read` on a 512 KiB pathological HTML message and note the duration in the PR. It must stay well inside the 30 s call timeout, because a conversion already running is not interrupted by the timeout.
- **PR A:**
  - Two accounts:
    - `alpha`: implicit TLS on 31993; folders `INBOX`, `\All` and a folder named by a nonce at run time.
    - `beta`: STARTTLS on 31143, with `search` and `read` only.
  - `tools/list` per account matches its config.
  - `list_folders(alpha)` lists INBOX, All Mail and the nonce folder, but not Junk or Drafts.
  - `folder: <nonce>` and `folder: "\\All"` find the seeded messages. `folder: "Junk"` and a forged Junk id are refused.
  - `beta` with a wrong pin fails with a TLS error.
  - The existing search, read, unseen, stale-id and log assertions still hold. The logs also exclude the nonce folder name.
- **PR B:**
  - `mark_read` then `mark_unread`, with `\Seen` checked directly on the server.
  - `mark_read` with a forged Junk id is refused, and the Junk message's `\Seen` is unchanged.
  - `save_draft` with `in_reply_to` and an allow-listed Bcc lands in Drafts with `\Draft`, In-Reply-To and a Bcc header.
  - `save_draft` with one recipient that isn't allowed is refused, and Drafts is unchanged.
  - `in_reply_to` pointing to a forged Junk id is refused.
  - The logs hold no recipients or subjects.
- **PR C:**
  - `send` with an allow-listed To and Bcc over Mailpit with STARTTLS required (the Proton path): Mailpit's API shows one message, no Bcc header, and both envelope recipients.
  - An allowed To with a refused Bcc is refused, and nothing reaches Mailpit.
  - A To that isn't allowed is refused.

**Pre-PR gate: MCP Inspector against your Gmail.** I post these instructions, filled in for the PR, after its automated checks and completion review pass and before `gh pr create`. Then I wait for your OK.

Common setup:
- Node 22.23.4 or later (the Inspector's requirement).
- It reuses your existing `secrets/imap_password` (the Gmail app password) and `secrets/broker_token`.
- The broker listens on loopback only.

```sh
export BROKER_TOKEN=$(cat secrets/broker_token)
# PR M (env-var config, endpoint /mcp):
IMAP_USER=you@gmail.com IMAP_PASSWORD_FILE=secrets/imap_password \
BROKER_TOKEN_FILE=secrets/broker_token BROKER_LISTEN_ADDR=127.0.0.1:8080 cargo run --release
# PR A onwards (TOML, endpoint /mcp/<name>):
BROKER_CONFIG_FILE=broker.local.toml cargo run --release      # broker.local.toml is gitignored
# CLI form used below; $EP is the endpoint URL, $ARGS the tool arguments:
npx @modelcontextprotocol/inspector --cli "$EP" --transport http \
  --header "Authorization: Bearer $BROKER_TOKEN" --method tools/list
npx @modelcontextprotocol/inspector --cli "$EP" --transport http \
  --header "Authorization: Bearer $BROKER_TOKEN" --method tools/call --tool-name search --tool-args-json "$ARGS"
```

The UI alternative is `npx @modelcontextprotocol/inspector`. Open the URL it prints (it carries a session token), add a Streamable HTTP server with the endpoint URL and an `Authorization: Bearer …` header, connect, and use the Tools tab. The UI saves headers in plaintext in its catalog, so the CLI form is the default here.

Exit codes make the refusals easy to see: 3 means auth (401), 4 unreachable, 5 a tool error or unknown tool. What to check for each PR:

- **PR M (`EP=http://localhost:8080/mcp`):**
  - `tools/list` shows `search` and `read`.
  - `search` with `{"text":"<a sender of an HTML newsletter>","limit":3}`, then `read` with `{"id":"…"}`. The body is Markdown, with `[text][n]` links, `[n]: url` lines at the end, `[image: …]` where images were, and no image URLs or HTML tags.
  - A plain-text mail still reads correctly.
  - In Gmail, the message is still unread.
- **PR A:** `broker.local.toml` defines your Gmail twice:
  - `gmail`: `tools = ["search","read","list_folders"]`, `folders = ["INBOX","\\All","<one of your labels>"]`;
  - `gmail-limited`: `tools = ["search","read"]`, `folders = ["INBOX"]`.

  Then check:
  - `tools/list` on each endpoint matches its config.
  - `list_folders` on `gmail-limited` exits 5 (unknown tool).
  - `list_folders` on `gmail` returns exactly the three folders.
  - `search` with `{"folder":"\\All"}` and with your label works.
  - `{"folder":"[Gmail]/Spam"}` is refused.
  - Take an id for an archived message from `gmail`'s `\All` results: `read` works on `gmail`, and `read` of the same id on `gmail-limited` is refused (folder not available).
  - No `--header`: exit 3. `…/mcp/nope` with the token: not found.
  - The broker's stdout shows `account=` and `tool=` and no subjects or addresses.
- **PR B:** add `"mark_read","mark_unread","save_draft"` and `recipient_allowlist = ["you@gmail.com"]`.
  - `mark_read`, then `mark_unread`, on an unread message, watching it change in Gmail.
  - `save_draft` with `{"to":["you@gmail.com"],"subject":"Re: …","body":"test","in_reply_to":"<id>"}`: the draft appears in Gmail Drafts, threaded under the original.
  - `save_draft` to `someone@example.com`, or with that address as Bcc: refused, and no draft is created.
- **PR C:** add `"send"` and an `[accounts.gmail.smtp]` section: `smtp.gmail.com`, port 465, `implicit` (login and password inherited).
  - `send` to `you@gmail.com`: it arrives, and it shows in Sent.
  - `send` with an allowed To and Bcc `someone@example.com`: refused, and nothing is sent.

**Manual check with your Claude Code instance.** This is the README section; PR A writes it and PR C extends it.
1. Copy the README example into `broker.local.toml` (gitignored).
   - Set `listen_addr = "127.0.0.1:8080"`.
   - Configure one account with `tools = ["search","read","list_folders"]` first.
   - Use your own address as the only allow-list entry.
   - Run `BROKER_CONFIG_FILE=broker.local.toml cargo run --release`, or use Docker with `ports: ["127.0.0.1:8080:8080"]`.
2. Run `export BROKER_TOKEN=$(cat secrets/broker_token)`. Then use either:
   - `claude mcp add --transport http mail-personal http://localhost:8080/mcp/personal --header "Authorization: Bearer $BROKER_TOKEN"`. This is the local scope, and it stores the token in `~/.claude.json`.
   - Or a `.mcp.json` in a scratch directory with `"headers": {"Authorization": "Bearer ${BROKER_TOKEN}"}`. Claude Code expands the variable and asks for approval on first use.
3. Check the connection:
   - `claude mcp list` shows `✔ Connected`.
   - In a session, `/mcp` lists the server and its tools (`mcp__mail-personal__search`, …).
4. Try these prompts:
   - "list my mail folders";
   - "search unread mail from the last 3 days";
   - "read the newest one";
   - after enabling `mark_*`: "mark it read, then unread";
   - after enabling `save_draft`: "draft a reply to me", then check Drafts in Gmail;
   - after enabling `send`: "send a test mail to <your allow-listed address>", then "…to someone@else.example", which should be refused.
5. Permission check: remove a tool from `tools` and restart; `/mcp` no longer lists it. While testing, add a second guard in Claude Code: `"permissions": {"deny": ["mcp__mail-personal__send"]}`.
6. The broker's stdout shows one line per call, with `account` and `tool` and no content.

**Review checkpoints.** Each PR gets one completion review of its whole diff after its checks pass: `ponytail-review` if available, otherwise a fresh read-only reviewer. The pre-PR Inspector gate comes after this review, and your OK is the last step before the PR is opened.
- PR M must confirm that nothing recursive runs before the depth guard, and that no image URL can reach the body.
- PR A must confirm the no-LOGIN-before-TLS path and the 401 on every `/mcp` path.
- PR B must confirm that every `#[expect(disallowed_methods)]` site sends only constant queries or numeric sets, and that the allow-list runs before APPEND.
- PR C must confirm that the allow-list runs before any SMTP connection, and that no insecure mail-send path is reachable.

## 8. Size check

The total is about 3 800 changed lines, so it is split into four PRs, each of which can be merged on its own:
- **PR M: Markdown bodies.** About 300 lines (message.rs about 60 lines of code and 120 of tests, integration about 40, README and ADR about 80). It is independent of the rest, so it goes first.
- **PR A: accounts, auth, permissions, folders.** About 1 800 lines (config.rs about 600 with tests, integration about 300, README and ADRs about 400). Merged alone, it gives a working multi-account, read-only broker with Proton Bridge support and the Claude Code instructions. If it passes 2 000 during implementation, STARTTLS and pinning split off into their own PR, A2.
- **PR B: mark read/unread and drafts.** About 900 lines.
- **PR C: send.** About 700 lines.

## 9. ADR check

Each PR's ADRs are written before its code, using `/grumpy-senior-engineer-workflow:grumpy-adr` (in `docs/adr/`, named `NNNN-kebab-title.md`, with INDEX regenerated):
- **New ADR-0003 (PR M; depends on ADR-0001): return mail bodies as Markdown with htmd.** It records:
  - HTML first;
  - reference-style links, and images reduced to their alt text;
  - the iterative depth guard with a flattening fallback, and why it exists: htmd's recursive walker, and a stack overflow aborting the whole process;
  - `![` escaped in plain-text parts.

  Rejected alternatives: an html2text Markdown decorator, plain text first, inline links, inline images. ADR-0001 gets a revision note because its stack line names html2text. ADR-0003 is `implemented` when PR M merges.
- **New ADR-0004 (PR A), superseding ADR-0001: scope mailbox access per account.** It records:
  - folder reach set by config, and the gate that opens only listed names;
  - STARTTLS as a second raw path, constant text only;
  - exact-DER pinning, with the accept-any-cert test path removed;
  - SELECT plus `UID STORE ±FLAGS.SILENT (\Seen)` with a verifying FETCH;
  - APPEND only to `\Drafts`;
  - sending only through mail-send, to allow-listed recipients, with that allow-list also applying to draft recipients;
  - the mail-send insecure methods added to the clippy tripwire;
  - COPY/MOVE/EXPUNGE/DELETE/CLOSE still banned.

  Rejected alternatives: lettre, Junk/Trash reachable by default, a draft Bcc outside the allow-list. ADR-0001 moves to `superseded`. ADR-0004 moves to `implemented` when PR C merges.
- **New ADR-0005 (PR A; depends on ADR-0002): accounts configured in TOML, one MCP endpoint per account.** Rejected alternatives: an env-var scheme, an `account` argument, prefixed tool names. It keeps the one-token rule.
- **ADR-0002 revision note** (an explicit step): `/mcp` becomes `/mcp/<name>`; `BROKER_ALLOWED_HOSTS` becomes the TOML `allowed_hosts`; the risk line now reads "a leaked token allows reading and allow-listed sending".

## 10. Documentation check

- **`README.md`**, rewritten across PRs M, A, B and C:
  - PR M: the `read` row and the intro say the body is Markdown (HTML converted, links as footnotes, images as alt text); the `BROKER_HTML_MAX_BYTES` text mentions the depth fallback;
  - intro: scoped per account, no longer read-only;
  - tools table;
  - TOML configuration with a full example;
  - Proton Bridge:
    - SSL/STARTTLS mode;
    - exporting the certificate;
    - Bridge listens on 127.0.0.1, so a container needs host networking or Bridge on the same network;
    - `folders = ["INBOX"]` until its `\All` is checked;
  - Docker Compose: mounting `broker.toml`;
  - Hermes: `url: …/mcp/<name>` and `tools.include`;
  - migration from the env vars;
  - "Manual testing", with two parts: MCP Inspector (the CLI commands and the UI caveat from §7's pre-PR gate) and Claude Code (§7);
  - integration test description (Mailpit);
  - clippy tripwire;
  - caveats:
    - an `@gmail.com` entry allows every Gmail user;
    - a leaked token allows allow-listed sending;
    - a `send` timeout may still have delivered the mail.
- **`.contexts/index.md`:** the read-only sentence becomes ADR-0004's rules, staying under 500 characters.
- **Other files:** `Cargo.toml` `description` and the `src/lib.rs` module doc; the comments in `clippy.toml` and `deny.toml` (including the html2text → htmd unsound note in PR M).
- **`docs/adr`:**
  - 0001 gets a revision note (PR M) and is then superseded (PR A);
  - 0002 gets a revision note;
  - 0003, 0004 and 0005 are created, then implemented;
  - INDEX is regenerated each time.
- **`inventory.md`:** refresh after each Cargo.toml change (`/update-manager refresh`). Pin the Mailpit image by digest.
- **Outside this repository:** your Hermes deployment needs the new URL for each account (the README covers it).
