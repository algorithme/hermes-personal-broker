//! Start-up configuration, read once from environment variables and secret files.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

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

/// One IMAP account. A second account type (e.g. a Proton bridge) would be another value of this.
#[derive(Clone, Debug)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Secret,
    /// Test only: accept any server certificate. Refused unless `host` is loopback.
    pub insecure_accept_any_cert: bool,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen_addr: SocketAddr,
    /// Host header values rmcp accepts on `/mcp` (an entry without a port matches any port).
    pub allowed_hosts: Vec<String>,
    pub imap: ImapConfig,
    pub token: Secret,
    pub search_cap: usize,
    pub read_cap: usize,
    /// Upper bound on the HTML handed to the HTML-to-Markdown converter per message (bytes).
    pub html_max_bytes: usize,
    /// Upper bound on one tool call, IMAP work included.
    pub call_timeout: Duration,
}

pub const INSECURE_FLAG: &str = "IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS";
const MIN_TOKEN_CHARS: usize = 32;

impl Config {
    /// Reads the configuration from the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads the configuration through `lookup`, which returns an env var's value if set.
    /// Errors name the variable (and file path), never a secret's content.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        let required =
            |name: &str| get(name).ok_or_else(|| format!("{name} is required but not set"));

        let listen_addr = parse_or(&get, "BROKER_LISTEN_ADDR", "0.0.0.0:8080")?;
        let allowed_hosts: Vec<String> = get("BROKER_ALLOWED_HOSTS")
            .unwrap_or_else(|| "broker,localhost,127.0.0.1".into())
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(String::from)
            .collect();
        if allowed_hosts.is_empty() {
            return Err("BROKER_ALLOWED_HOSTS must list at least one host".into());
        }

        // Whitespace and non-ASCII cannot survive the trip through an Authorization header,
        // so such a token would start the broker yet never authenticate anyone.
        let token = read_secret("BROKER_TOKEN_FILE", &required("BROKER_TOKEN_FILE")?)?;
        let raw = token.expose();
        if raw.len() < MIN_TOKEN_CHARS || !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "BROKER_TOKEN_FILE: the token must be at least {MIN_TOKEN_CHARS} printable ASCII characters, without spaces"
            ));
        }

        let host = get("IMAP_HOST").unwrap_or_else(|| "imap.gmail.com".into());
        let insecure_accept_any_cert = match get(INSECURE_FLAG).as_deref().map(str::trim) {
            None | Some("0") | Some("false") => false,
            Some("1") | Some("true") => true,
            Some(_) => return Err(format!("{INSECURE_FLAG} must be true or false")),
        };
        if insecure_accept_any_cert && !matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost") {
            return Err(format!(
                "{INSECURE_FLAG} is only allowed with a loopback IMAP_HOST (127.0.0.1, ::1 or localhost)"
            ));
        }
        if insecure_accept_any_cert {
            tracing::warn!(
                "!!! IMAP TLS CERTIFICATE VERIFICATION IS DISABLED by {INSECURE_FLAG}: any server certificate is accepted. For tests only, never in production !!!"
            );
        }

        let imap = ImapConfig {
            port: parse_or(&get, "IMAP_PORT", "993")?,
            user: required("IMAP_USER")?,
            password: read_secret("IMAP_PASSWORD_FILE", &required("IMAP_PASSWORD_FILE")?)?,
            host,
            insecure_accept_any_cert,
        };

        let search_cap: usize = parse_or(&get, "BROKER_SEARCH_CAP_PER_HOUR", "120")?;
        let read_cap: usize = parse_or(&get, "BROKER_READ_CAP_PER_HOUR", "60")?;
        if search_cap == 0 || read_cap == 0 {
            return Err(
                "BROKER_SEARCH_CAP_PER_HOUR and BROKER_READ_CAP_PER_HOUR must be at least 1".into(),
            );
        }
        let html_max_bytes: usize = parse_or(&get, "BROKER_HTML_MAX_BYTES", "524288")?;
        if html_max_bytes == 0 {
            return Err("BROKER_HTML_MAX_BYTES must be at least 1".into());
        }
        let call_timeout_secs: u64 = parse_or(&get, "BROKER_CALL_TIMEOUT_SECS", "30")?;
        if !(1..=600).contains(&call_timeout_secs) {
            return Err("BROKER_CALL_TIMEOUT_SECS must be between 1 and 600".into());
        }

        Ok(Self {
            listen_addr,
            allowed_hosts,
            imap,
            token,
            search_cap,
            read_cap,
            html_max_bytes,
            call_timeout: Duration::from_secs(call_timeout_secs),
        })
    }
}

fn parse_or<T: std::str::FromStr>(
    get: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: &str,
) -> Result<T, String> {
    let raw = get(name).unwrap_or_else(|| default.to_string());
    raw.trim()
        .parse()
        .map_err(|_| format!("{name} is not valid: {raw:?}"))
}

fn read_secret(var: &str, path: &str) -> Result<Secret, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("{var}: cannot read {path}: {}", e.kind()))?;
    let value = content.trim_end();
    if value.is_empty() {
        return Err(format!("{var}: {path} is empty"));
    }
    Ok(Secret::new(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Env {
        vars: HashMap<String, String>,
        _dir: TempDir,
    }

    /// A throwaway directory under the system temp dir, removed on drop.
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn env(token: &str, password: &str) -> Env {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("broker-config-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("token"), token).unwrap();
        std::fs::write(dir.join("password"), password).unwrap();
        let mut vars = HashMap::new();
        vars.insert(
            "BROKER_TOKEN_FILE".into(),
            dir.join("token").display().to_string(),
        );
        vars.insert(
            "IMAP_PASSWORD_FILE".into(),
            dir.join("password").display().to_string(),
        );
        vars.insert("IMAP_USER".into(), "someone@example.com".into());
        Env {
            vars,
            _dir: TempDir(dir),
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn load(e: &Env) -> Result<Config, String> {
        Config::from_lookup(|k| e.vars.get(k).cloned())
    }

    #[test]
    fn defaults_and_trimmed_secrets() {
        let e = env(&format!("{TOKEN}\n"), "app-password\n");
        let c = load(&e).unwrap();
        assert_eq!(c.listen_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(c.allowed_hosts, ["broker", "localhost", "127.0.0.1"]);
        assert_eq!((c.imap.host.as_str(), c.imap.port), ("imap.gmail.com", 993));
        assert_eq!((c.search_cap, c.read_cap), (120, 60));
        assert_eq!(c.html_max_bytes, 512 * 1024);
        assert_eq!(c.call_timeout, Duration::from_secs(30));
        assert_eq!(c.token.expose(), TOKEN);
        assert_eq!(c.imap.password.expose(), "app-password");
        assert!(!c.imap.insecure_accept_any_cert);
    }

    #[test]
    fn missing_required_variable_is_named() {
        let mut e = env(TOKEN, "pw");
        e.vars.remove("IMAP_USER");
        assert!(load(&e).unwrap_err().contains("IMAP_USER"));
    }

    #[test]
    fn unreadable_empty_and_short_secrets_are_rejected_by_name() {
        let mut e = env(TOKEN, "pw");
        e.vars.insert(
            "IMAP_PASSWORD_FILE".into(),
            "/nonexistent/broker/password".into(),
        );
        assert!(
            load(&e)
                .unwrap_err()
                .starts_with("IMAP_PASSWORD_FILE: cannot read")
        );

        let e = env(TOKEN, "  \n");
        assert!(load(&e).unwrap_err().starts_with("IMAP_PASSWORD_FILE:"));

        let e = env("short-token", "pw");
        let err = load(&e).unwrap_err();
        assert!(err.starts_with("BROKER_TOKEN_FILE:") && !err.contains("short-token"));
    }

    #[test]
    fn token_must_be_printable_ascii_without_spaces() {
        let (head, tail) = TOKEN.split_at(16);
        for bad in [
            format!(" {TOKEN}"),
            format!("{head}\n{tail}"),
            format!("{head} {tail}"),
            format!("\u{feff}{TOKEN}"),
            format!("{TOKEN}é"),
        ] {
            let e = env(&bad, "pw");
            let err = load(&e).unwrap_err();
            assert!(err.starts_with("BROKER_TOKEN_FILE:"), "{bad:?}: {err}");
            assert!(!err.contains(head) && !err.contains(tail), "{bad:?}: {err}");
        }
    }

    #[test]
    fn allowed_hosts_are_trimmed() {
        let mut e = env(TOKEN, "pw");
        e.vars
            .insert("BROKER_ALLOWED_HOSTS".into(), " broker , ,x".into());
        assert_eq!(load(&e).unwrap().allowed_hosts, ["broker", "x"]);
        e.vars.insert("BROKER_ALLOWED_HOSTS".into(), " , ".into());
        assert!(load(&e).unwrap_err().contains("BROKER_ALLOWED_HOSTS"));
    }

    #[test]
    fn limits_are_validated() {
        let mut e = env(TOKEN, "pw");
        e.vars
            .insert("BROKER_HTML_MAX_BYTES".into(), "65536".into());
        e.vars
            .insert("BROKER_CALL_TIMEOUT_SECS".into(), "45".into());
        let c = load(&e).unwrap();
        assert_eq!(
            (c.html_max_bytes, c.call_timeout),
            (65536, Duration::from_secs(45))
        );
        for (name, bad) in [
            ("BROKER_HTML_MAX_BYTES", "0"),
            ("BROKER_HTML_MAX_BYTES", "-1"),
            ("BROKER_CALL_TIMEOUT_SECS", "0"),
            ("BROKER_CALL_TIMEOUT_SECS", "601"),
            ("BROKER_SEARCH_CAP_PER_HOUR", "0"),
        ] {
            let mut e = env(TOKEN, "pw");
            e.vars.insert(name.into(), bad.into());
            assert!(load(&e).unwrap_err().contains(name), "{name}={bad}");
        }
    }

    #[test]
    fn insecure_flag_requires_loopback_host() {
        let mut e = env(TOKEN, "pw");
        e.vars.insert(INSECURE_FLAG.into(), "true".into());
        assert!(load(&e).unwrap_err().contains(INSECURE_FLAG));
        e.vars.insert("IMAP_HOST".into(), "127.0.0.1".into());
        assert!(load(&e).unwrap().imap.insecure_accept_any_cert);
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let e = env(TOKEN, "very-secret-app-password");
        let shown = format!("{:?}", load(&e).unwrap());
        assert!(!shown.contains(TOKEN) && !shown.contains("very-secret-app-password"));
        assert!(shown.contains("[redacted]"));
    }
}
