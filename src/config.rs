//! Start-up configuration: one TOML file, named by `BROKER_CONFIG_FILE`, that defines every
//! account (ADR-0005), plus the secret and certificate files it points to. Read once at start-up.
//! Errors name the key path and never quote the file's text.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use serde::Deserialize;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

/// A value that must never be printed: `Debug` and `Display` show `[redacted]`.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw value, for the IMAP LOGIN command and the token comparison only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// A tool an account can expose. The serde names are the MCP tool names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Search,
    Read,
    ListFolders,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Search, Tool::Read, Tool::ListFolders];

    /// The MCP tool name.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Search => "search",
            Tool::Read => "read",
            Tool::ListFolders => "list_folders",
        }
    }
}

/// How a connection becomes TLS: from the first byte, or by STARTTLS on a plain connection
/// (Proton Bridge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    #[default]
    Implicit,
    StartTls,
}

/// A special-use mailbox role (RFC 6154), written `\All`, `\Sent`, … in config and tool input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialUse {
    All,
    Archive,
    Drafts,
    Flagged,
    Junk,
    Sent,
    Trash,
}

impl SpecialUse {
    pub const ALL: [SpecialUse; 7] = [
        SpecialUse::All,
        SpecialUse::Archive,
        SpecialUse::Drafts,
        SpecialUse::Flagged,
        SpecialUse::Junk,
        SpecialUse::Sent,
        SpecialUse::Trash,
    ];

    pub fn token(self) -> &'static str {
        match self {
            SpecialUse::All => "\\All",
            SpecialUse::Archive => "\\Archive",
            SpecialUse::Drafts => "\\Drafts",
            SpecialUse::Flagged => "\\Flagged",
            SpecialUse::Junk => "\\Junk",
            SpecialUse::Sent => "\\Sent",
            SpecialUse::Trash => "\\Trash",
        }
    }
}

/// One entry of an account's `folders`, or search's `folder` argument: a mailbox name exactly
/// as the server lists it, or a special-use token.
// shortcut: folder names are returned and matched raw (modified UTF-7; quoted names with " or \ are unreachable, fail-closed), revisit if real folder names hit it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderRule {
    Name(String),
    SpecialUse(SpecialUse),
}

impl FolderRule {
    /// Text starting with a backslash must be a known special-use token (any case); anything
    /// else is a mailbox name.
    pub fn parse(text: &str) -> Option<Self> {
        if text.starts_with('\\') {
            SpecialUse::ALL
                .into_iter()
                .find(|u| u.token().eq_ignore_ascii_case(text))
                .map(Self::SpecialUse)
        } else {
            Some(Self::Name(text.to_string()))
        }
    }
}

/// One mail server: where it is, how TLS starts, and how to log in.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    pub login: String,
    pub password: Secret,
    /// When set, the server must present exactly this certificate (e.g. Proton Bridge's
    /// self-signed one) instead of one that chains to a public root.
    pub pinned_cert: Option<CertificateDer<'static>>,
}

/// Hourly call caps, per tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub search: usize,
    pub read: usize,
    pub list_folders: usize,
}

/// One mailbox and what the agent may do with it: the unit of permission (ADR-0004).
#[derive(Clone, Debug)]
pub struct AccountConfig {
    /// The `[accounts.<name>]` key: the endpoint `/mcp/<name>` and the `account` log label.
    pub name: String,
    pub address: String,
    pub tools: BTreeSet<Tool>,
    pub folders: Vec<FolderRule>,
    pub imap: ServerConfig,
    pub caps: Caps,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen_addr: SocketAddr,
    /// Host header values rmcp accepts under `/mcp` (an entry without a port matches any port).
    pub allowed_hosts: Vec<String>,
    pub token: Secret,
    /// Upper bound on one tool call, mail server work included.
    pub call_timeout: Duration,
    /// Upper bound on the HTML handed to the HTML-to-Markdown converter per message (bytes).
    pub html_max_bytes: usize,
    /// Sorted by name.
    pub accounts: Vec<AccountConfig>,
}

pub const CONFIG_FILE_VAR: &str = "BROKER_CONFIG_FILE";
const MIN_TOKEN_CHARS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    listen_addr: Option<SocketAddr>,
    allowed_hosts: Option<Vec<String>>,
    token_file: String,
    call_timeout_secs: Option<u64>,
    html_max_bytes: Option<usize>,
    #[serde(default)]
    accounts: BTreeMap<String, RawAccount>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAccount {
    address: String,
    tools: Vec<Tool>,
    folders: Vec<String>,
    imap: RawServer,
    #[serde(default)]
    caps: RawCaps,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServer {
    host: String,
    port: u16,
    #[serde(default)]
    tls: TlsMode,
    login: Option<String>,
    password_file: String,
    pinned_cert_file: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCaps {
    search: Option<usize>,
    read: Option<usize>,
    list_folders: Option<usize>,
}

/// Reads a file the configuration names (a secret or a certificate).
pub type ReadFile<'a> = &'a dyn Fn(&str) -> io::Result<String>;

impl Config {
    /// Reads the file named by `BROKER_CONFIG_FILE`. Relative paths, there and inside it, are
    /// relative to the working directory.
    pub fn from_env() -> Result<Self, String> {
        let path = std::env::var(CONFIG_FILE_VAR)
            .ok()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| {
                format!("{CONFIG_FILE_VAR} is required: the path of the TOML configuration file")
            })?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("{CONFIG_FILE_VAR}: cannot read the file: {}", e.kind()))?;
        Self::from_toml(&text, &|p| std::fs::read_to_string(p))
    }

    /// Parses and validates `text`, reading the files it names through `read_file`.
    pub fn from_toml(text: &str, read_file: ReadFile<'_>) -> Result<Self, String> {
        let raw: RawConfig = toml::from_str(text).map_err(|e| toml_error(text, &e))?;

        let allowed_hosts: Vec<String> = raw
            .allowed_hosts
            .unwrap_or_else(|| vec!["broker".into(), "localhost".into(), "127.0.0.1".into()])
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .map(String::from)
            .collect();
        if allowed_hosts.is_empty() {
            return Err("allowed_hosts: list at least one host".into());
        }

        // Whitespace and non-ASCII cannot survive the trip through an Authorization header,
        // so such a token would start the broker yet never authenticate anyone.
        let token = read_secret("token_file", &raw.token_file, read_file)?;
        let t = token.expose();
        if t.len() < MIN_TOKEN_CHARS || !t.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "token_file: the token must be at least {MIN_TOKEN_CHARS} printable ASCII characters, without spaces"
            ));
        }

        let call_timeout_secs = raw.call_timeout_secs.unwrap_or(30);
        if !(1..=600).contains(&call_timeout_secs) {
            return Err("call_timeout_secs: must be between 1 and 600".into());
        }
        let html_max_bytes = raw.html_max_bytes.unwrap_or(512 * 1024);
        if html_max_bytes == 0 {
            return Err("html_max_bytes: must be at least 1".into());
        }

        if raw.accounts.is_empty() {
            return Err("accounts: define at least one [accounts.<name>] table".into());
        }
        let accounts = raw
            .accounts
            .into_iter()
            .map(|(name, account)| account_config(name, account, read_file))
            .collect::<Result<_, _>>()?;

        Ok(Self {
            listen_addr: raw
                .listen_addr
                .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 8080))),
            allowed_hosts,
            token,
            call_timeout: Duration::from_secs(call_timeout_secs),
            html_max_bytes,
            accounts,
        })
    }
}

fn account_config(
    name: String,
    raw: RawAccount,
    read_file: ReadFile<'_>,
) -> Result<AccountConfig, String> {
    let key = format!("accounts.{name}");
    let mut chars = name.bytes();
    let valid_name = name.len() <= 32
        && chars
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && chars.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_name {
        return Err(format!(
            "{key}: account names are 1 to 32 characters of a-z, 0-9 and -, starting with a letter or digit"
        ));
    }

    let address = raw.address;
    let well_formed = address.bytes().all(|b| b.is_ascii_graphic())
        && address.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        });
    if !well_formed {
        return Err(format!(
            "{key}.address: must be an email address (ASCII, without spaces)"
        ));
    }

    if raw.tools.is_empty() {
        return Err(format!(
            "{key}.tools: list at least one tool (search, read, list_folders)"
        ));
    }
    if raw.folders.is_empty() {
        return Err(format!(
            "{key}.folders: list at least one folder, for example [\"INBOX\"]"
        ));
    }
    let folders = raw
        .folders
        .iter()
        .map(|f| match FolderRule::parse(f) {
            Some(FolderRule::Name(n)) if n.is_empty() => {
                Err(format!("{key}.folders: a folder name is empty"))
            }
            Some(rule) => Ok(rule),
            None => Err(format!(
                "{key}.folders: an entry starting with \\ is not a special-use folder; use one of {}",
                special_use_tokens()
            )),
        })
        .collect::<Result<_, _>>()?;

    let caps = Caps {
        search: cap(&key, "search", raw.caps.search, 120)?,
        read: cap(&key, "read", raw.caps.read, 60)?,
        list_folders: cap(&key, "list_folders", raw.caps.list_folders, 60)?,
    };
    let imap = server_config(&format!("{key}.imap"), raw.imap, &address, read_file)?;

    Ok(AccountConfig {
        name,
        address,
        tools: raw.tools.into_iter().collect(),
        folders,
        imap,
        caps,
    })
}

fn cap(key: &str, tool: &str, value: Option<usize>, default: usize) -> Result<usize, String> {
    match value.unwrap_or(default) {
        0 => Err(format!("{key}.caps.{tool}: must be at least 1")),
        n => Ok(n),
    }
}

fn server_config(
    key: &str,
    raw: RawServer,
    address: &str,
    read_file: ReadFile<'_>,
) -> Result<ServerConfig, String> {
    if raw.host.trim().is_empty() {
        return Err(format!("{key}.host: must not be empty"));
    }
    if raw.port == 0 {
        return Err(format!("{key}.port: must be between 1 and 65535"));
    }
    let password = read_secret(
        &format!("{key}.password_file"),
        &raw.password_file,
        read_file,
    )?;
    let pinned_cert = raw
        .pinned_cert_file
        .map(|path| read_pinned_cert(&format!("{key}.pinned_cert_file"), &path, read_file))
        .transpose()?;
    Ok(ServerConfig {
        host: raw.host,
        port: raw.port,
        tls: raw.tls,
        login: raw.login.unwrap_or_else(|| address.to_string()),
        password,
        pinned_cert,
    })
}

// File errors name the key, never the path: a secret pasted in place of the path would
// otherwise reach the log.
fn read_secret(key: &str, path: &str, read_file: ReadFile<'_>) -> Result<Secret, String> {
    let content =
        read_file(path).map_err(|e| format!("{key}: cannot read the file: {}", e.kind()))?;
    let value = content.trim_end();
    if value.is_empty() {
        return Err(format!("{key}: the file is empty"));
    }
    Ok(Secret::new(value))
}

fn read_pinned_cert(
    key: &str,
    path: &str,
    read_file: ReadFile<'_>,
) -> Result<CertificateDer<'static>, String> {
    let pem = read_file(path).map_err(|e| format!("{key}: cannot read the file: {}", e.kind()))?;
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("{key}: the file is not valid PEM"))?;
    match <[_; 1]>::try_from(certs) {
        Ok([cert]) => Ok(cert),
        Err(certs) => Err(format!(
            "{key}: the file must hold exactly one certificate, found {}",
            certs.len()
        )),
    }
}

fn special_use_tokens() -> String {
    SpecialUse::ALL.map(SpecialUse::token).join(", ")
}

/// The parser's message and position, without text from the file: toml's `Display` quotes
/// the offending line, and serde's messages quote values, unknown keys and unknown variants,
/// any of which could be a mistyped secret.
fn toml_error(text: &str, error: &toml::de::Error) -> String {
    let message = withhold_file_text(error.message());
    let Some(span) = error.span() else {
        return format!("{CONFIG_FILE_VAR}: {message}");
    };
    let before = text.get(..span.start).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    format!("{CONFIG_FILE_VAR}: line {line}, column {column}: {message}")
}

/// Cuts `message` at its first quote. Only "missing field `name`" is kept whole: serde builds
/// it from this program's own field names.
fn withhold_file_text(message: &str) -> String {
    let missing = message
        .strip_prefix("missing field `")
        .and_then(|rest| rest.strip_suffix('`'))
        .is_some_and(|field| field.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    match message.find(['"', '`', '\'']) {
        Some(quote) if !missing => format!("{} (file text withheld)", message[..quote].trim_end()),
        _ => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    /// Any base64 body parses as PEM; the bytes are compared, never parsed as X.509.
    const PEM: &str = "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";

    fn files(path: &str) -> io::Result<String> {
        match path {
            "token" => Ok(format!("{TOKEN}\n")),
            "short-token" => Ok("short-token".into()),
            "gmail-pw" => Ok("very-secret-app-password\n".into()),
            "bridge-pw" => Ok("bridge-password".into()),
            "empty" => Ok("  \n".into()),
            "bridge.pem" => Ok(PEM.into()),
            "two.pem" => Ok(format!("{PEM}{PEM}")),
            "none.pem" => Ok("not a certificate\n".into()),
            _ => Err(io::ErrorKind::NotFound.into()),
        }
    }

    const TWO_ACCOUNTS: &str = r#"
token_file = "token"

[accounts.personal]
address = "you@gmail.com"
tools = ["search", "read", "list_folders"]
folders = ["INBOX", "\\All", "Receipts"]

[accounts.personal.imap]
host = "imap.gmail.com"
port = 993
password_file = "gmail-pw"

[accounts.proton]
address = "you@proton.me"
tools = ["search", "read"]
folders = ["inbox"]
caps = { search = 5 }

[accounts.proton.imap]
host = "127.0.0.1"
port = 1143
tls = "starttls"
login = "bridge-user"
password_file = "bridge-pw"
pinned_cert_file = "bridge.pem"
"#;

    fn load(text: &str) -> Result<Config, String> {
        Config::from_toml(text, &files)
    }

    /// `TWO_ACCOUNTS` with `from` replaced wherever it occurs.
    fn load_with(from: &str, to: &str) -> Result<Config, String> {
        assert!(TWO_ACCOUNTS.contains(from), "{from:?}");
        load(&TWO_ACCOUNTS.replace(from, to))
    }

    #[test]
    fn two_accounts_with_defaults() {
        let c = load(TWO_ACCOUNTS).unwrap();
        assert_eq!(c.listen_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(c.allowed_hosts, ["broker", "localhost", "127.0.0.1"]);
        assert_eq!(c.call_timeout, Duration::from_secs(30));
        assert_eq!(c.html_max_bytes, 512 * 1024);
        assert_eq!(c.token.expose(), TOKEN);

        let [personal, proton] = &c.accounts[..] else {
            panic!("two accounts expected");
        };
        assert_eq!(personal.name, "personal");
        assert_eq!(
            personal.tools,
            BTreeSet::from([Tool::Search, Tool::Read, Tool::ListFolders])
        );
        assert_eq!(
            personal.folders,
            [
                FolderRule::Name("INBOX".into()),
                FolderRule::SpecialUse(SpecialUse::All),
                FolderRule::Name("Receipts".into()),
            ]
        );
        let imap = &personal.imap;
        assert_eq!((imap.host.as_str(), imap.port), ("imap.gmail.com", 993));
        assert_eq!(imap.tls, TlsMode::Implicit);
        assert_eq!(imap.login, "you@gmail.com");
        assert_eq!(imap.password.expose(), "very-secret-app-password");
        assert!(imap.pinned_cert.is_none());
        assert_eq!(
            personal.caps,
            Caps {
                search: 120,
                read: 60,
                list_folders: 60
            }
        );

        assert_eq!(proton.imap.tls, TlsMode::StartTls);
        assert_eq!(proton.imap.login, "bridge-user");
        assert_eq!(
            proton.imap.pinned_cert.as_ref().map(|c| c.as_ref()),
            Some(&[1u8, 2, 3][..])
        );
        assert_eq!(proton.caps.search, 5);
        assert_eq!(proton.caps.read, 60);
    }

    #[test]
    fn top_level_settings_are_validated() {
        let c = load(&format!(
            "listen_addr = \"127.0.0.1:9000\"\nallowed_hosts = [\" broker \", \" \", \"x\"]\ncall_timeout_secs = 45\nhtml_max_bytes = 65536\n{TWO_ACCOUNTS}"
        ))
        .unwrap();
        assert_eq!(c.listen_addr.to_string(), "127.0.0.1:9000");
        assert_eq!(c.allowed_hosts, ["broker", "x"]);
        assert_eq!(
            (c.call_timeout, c.html_max_bytes),
            (Duration::from_secs(45), 65536)
        );
        for (line, key) in [
            ("allowed_hosts = [\" \"]", "allowed_hosts:"),
            ("call_timeout_secs = 0", "call_timeout_secs:"),
            ("call_timeout_secs = 601", "call_timeout_secs:"),
            ("html_max_bytes = 0", "html_max_bytes:"),
        ] {
            let err = load(&format!("{line}\n{TWO_ACCOUNTS}")).unwrap_err();
            assert!(err.starts_with(key), "{line}: {err}");
        }
        assert!(
            load("token_file = \"token\"\n")
                .unwrap_err()
                .starts_with("accounts:")
        );
    }

    #[test]
    fn mistakes_are_reported_by_key_path() {
        for (from, to, expected) in [
            (
                "[accounts.proton",
                "[accounts.Proton",
                "accounts.Proton: account names",
            ),
            (
                "[accounts.proton",
                "[accounts.-x",
                "accounts.-x: account names",
            ),
            (
                "address = \"you@proton.me\"",
                "address = \"you at proton\"",
                "accounts.proton.address:",
            ),
            (
                "tools = [\"search\", \"read\"]",
                "tools = []",
                "accounts.proton.tools:",
            ),
            (
                "folders = [\"inbox\"]",
                "folders = []",
                "accounts.proton.folders:",
            ),
            (
                "folders = [\"inbox\"]",
                "folders = [\"\\\\Spam\"]",
                "accounts.proton.folders: an entry starting with \\ is not a special-use folder",
            ),
            (
                "folders = [\"inbox\"]",
                "folders = [\"\"]",
                "accounts.proton.folders: a folder name is empty",
            ),
            (
                "caps = { search = 5 }",
                "caps = { search = 0 }",
                "accounts.proton.caps.search:",
            ),
            ("port = 1143", "port = 0", "accounts.proton.imap.port:"),
            (
                "password_file = \"bridge-pw\"",
                "password_file = \"missing\"",
                "accounts.proton.imap.password_file: cannot read the file",
            ),
            (
                "password_file = \"bridge-pw\"",
                "password_file = \"empty\"",
                "accounts.proton.imap.password_file: the file is empty",
            ),
            (
                "pinned_cert_file = \"bridge.pem\"",
                "pinned_cert_file = \"missing\"",
                "accounts.proton.imap.pinned_cert_file: cannot read the file",
            ),
            (
                "pinned_cert_file = \"bridge.pem\"",
                "pinned_cert_file = \"two.pem\"",
                "accounts.proton.imap.pinned_cert_file: the file must hold exactly one certificate, found 2",
            ),
            (
                "pinned_cert_file = \"bridge.pem\"",
                "pinned_cert_file = \"none.pem\"",
                "accounts.proton.imap.pinned_cert_file: the file must hold exactly one certificate, found 0",
            ),
        ] {
            let err = load_with(from, to).unwrap_err();
            assert!(err.starts_with(expected), "{to}: {err}");
        }
    }

    #[test]
    fn unknown_keys_and_values_are_errors_with_a_position() {
        for (from, to, expected) in [
            (
                "tls = \"starttls\"",
                "tls = \"starttls\"\nusername = \"x\"",
                "line 24, column 1: unknown field (file text withheld)",
            ),
            (
                "tools = [\"search\", \"read\"]",
                "tools = [\"search\", \"send\"]",
                "line 16, column 20: unknown variant (file text withheld)",
            ),
            (
                "tls = \"starttls\"",
                "tls = \"ssl\"",
                "line 23, column 7: unknown variant (file text withheld)",
            ),
        ] {
            let err = load_with(from, to).unwrap_err();
            assert!(
                err.starts_with(&format!("{CONFIG_FILE_VAR}: {expected}")),
                "{to}: {err}"
            );
        }
    }

    #[test]
    fn a_missing_field_is_named() {
        let err = load_with("port = 1143\n", "").unwrap_err();
        assert!(err.ends_with("missing field `port`"), "{err}");
    }

    #[test]
    fn errors_never_quote_the_file() {
        // A secret typed where a path, a number, a key or a choice belongs, or on a line that
        // does not parse; with quotes inside, to defeat naive redaction.
        for (from, to) in [
            ("port = 1143", "port = \"s3cret-value\""),
            ("port = 1143", "port = \"ab\\\"s3cret-value\""),
            ("port = 1143", "port = 'x\"y\"s3cret-value'"),
            ("port = 1143", "port = 70000 # s3cret-value"),
            ("tls = \"starttls\"", "tls = \"s3cret-value\""),
            (
                "tools = [\"search\", \"read\"]",
                "tools = [\"s3cret-value\"]",
            ),
            ("tls = \"starttls\"", "s3cret-value = 1"),
            (
                "password_file = \"bridge-pw\"",
                "password_file = \"s3cret-value\"",
            ),
            (
                "login = \"bridge-user\"",
                "login = \"bridge-user\" s3cret-value",
            ),
            (
                "password_file = \"bridge-pw\"",
                "password = \"s3cret-value\n",
            ),
        ] {
            let err = load_with(from, to).unwrap_err();
            assert!(!err.contains("s3cret"), "{to}: {err}");
        }
    }

    #[test]
    fn token_must_be_long_printable_ascii() {
        let err = load(&TWO_ACCOUNTS.replacen("\"token\"", "\"short-token\"", 1)).unwrap_err();
        assert!(err.starts_with("token_file:") && !err.contains("short-token"));
        let err = load(&TWO_ACCOUNTS.replacen("\"token\"", "\"missing\"", 1)).unwrap_err();
        assert!(err.starts_with("token_file: cannot read the file"));
    }

    #[test]
    fn folder_rules_parse_tokens_in_any_case() {
        assert_eq!(
            FolderRule::parse("\\all"),
            Some(FolderRule::SpecialUse(SpecialUse::All))
        );
        assert_eq!(
            FolderRule::parse("\\JUNK"),
            Some(FolderRule::SpecialUse(SpecialUse::Junk))
        );
        assert_eq!(FolderRule::parse("\\Important"), None);
        assert_eq!(
            FolderRule::parse("[Gmail]/Spam"),
            Some(FolderRule::Name("[Gmail]/Spam".into()))
        );
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let shown = format!("{:?}", load(TWO_ACCOUNTS).unwrap());
        assert!(!shown.contains(TOKEN) && !shown.contains("very-secret-app-password"));
        assert!(!shown.contains("bridge-password") && shown.contains("[redacted]"));
    }
}
