# Project Context

## Context
Rust MCP server (rmcp) giving the Hermes agent scoped mail access; it holds the only mail credentials. Accounts come from one TOML file, each at /mcp/<name> with only its configured tools and folders (ADR-0005). ADR-0004: mailboxes only via the folder gate; raw IMAP only in imap::uid_search (literals) and imap::starttls; each write needs its own #[expect] and constant text. Mail is untrusted; logs and errors never carry mail content or secrets. Integration test needs Docker (README).
