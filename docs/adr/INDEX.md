# ADR Index

Generated — do not hand-edit. Regenerate after any `new`, `supersede`,
`deprecate`, `accept`, or `implement` operation.
`/grumpy-senior-engineer-workflow:grumpy-adr audit` checks consistency
without modifying files.

| ADR | Title | Type | Status | Date | Supersedes | Superseded by |
|---|---|---|---|---|---|---|
| [0001](0001-keep-the-mail-broker-read-only-by-construction.md) | Keep the mail broker read-only by construction | technology | superseded | 2026-12-10 |  | [0004](0004-scope-mailbox-access-per-account.md) |
| [0002](0002-serve-mcp-statelessly-over-streamable-http-behind-a-bearer-token.md) | Serve MCP statelessly over Streamable HTTP with rmcp, behind a bearer token | technology | accepted | 2026-12-10 |  |  |
| [0003](0003-return-mail-bodies-as-markdown-with-htmd.md) | Return mail bodies as Markdown, converted from HTML with htmd behind a depth guard | technology | implemented | 2026-12-13 |  |  |
| [0004](0004-scope-mailbox-access-per-account.md) | Scope mailbox access per account | technology | accepted | 2026-12-13 | [0001](0001-keep-the-mail-broker-read-only-by-construction.md) |  |
| [0005](0005-configure-accounts-in-toml-one-mcp-endpoint-each.md) | Configure accounts in TOML, one MCP endpoint each | technology | accepted | 2026-12-13 |  |  |
