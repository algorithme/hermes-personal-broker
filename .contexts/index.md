# Project Context

## Context
Rust MCP server (rmcp) giving the Hermes agent read-only IMAP access; it holds the only mail credentials. Read-only is structural: only LOGIN, LIST, EXAMINE, UID SEARCH, UID FETCH with BODY.PEEK; adding SMTP, STORE, APPEND, COPY, MOVE, EXPUNGE or DELETE needs an ADR first. imap::uid_search is the only raw-command path (terms as literals). Mail is untrusted; logs and errors never carry mail content or secrets. Integration test needs Docker (README).
