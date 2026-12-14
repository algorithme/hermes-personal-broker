//! The only code that talks to the mail server. It reads only: STARTTLS when configured,
//! LOGIN, LIST, EXAMINE (read-only select), UID SEARCH and UID FETCH with BODY.PEEK, then
//! LOGOUT. One connection per tool call. Every mailbox is opened through the folder gate
//! (`resolve_target`), which allows only the account's folders, under their listed names
//! (ADR-0004). async-imap errors are reduced to a static kind here and never shown or logged,
//! because their text can carry server data.

use std::sync::Arc;
use std::time::Duration;

use async_imap::imap_proto::{MailboxDatum, RequestId, Response, Status};
use async_imap::types::{Fetch, Flag, Name, NameAttribute};
use futures_util::TryStreamExt;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{self, CryptoProvider};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};

use crate::config::{AccountConfig, FolderRule, ServerConfig, SpecialUse, TlsMode};
use crate::criteria::Criteria;
use crate::id::MessageId;
use crate::message;
use crate::tools::{
    BrokerError, Folder, ListFoldersOutput, ReadInput, ReadOutput, SearchInput, SearchOutput,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

type Session = async_imap::Session<TlsStream<TcpStream>>;

/// Runs `search`: newest `limit` matches in one of the account's folders (INBOX by default),
/// metadata only.
pub async fn search(
    account: &AccountConfig,
    input: SearchInput,
) -> Result<SearchOutput, BrokerError> {
    let criteria = Criteria::build(&input)?;
    let limit = input.limit.unwrap_or(20).clamp(1, 50) as usize;
    let target = FolderRule::parse(input.folder.as_deref().unwrap_or("INBOX")).ok_or(
        BrokerError::InvalidInput(
            "folder: use a name from list_folders, or one of \\All, \\Archive, \\Drafts, \\Flagged, \\Junk, \\Sent, \\Trash",
        ),
    )?;

    let mut session = connect(&account.imap).await?;
    let mailbox = resolve_target(
        &mut session,
        &account.folders,
        &target,
        BrokerError::FolderNotAllowed,
    )
    .await?;
    let selected = session.examine(&mailbox).await.map_err(imap_error)?;
    let uid_validity = selected
        .uid_validity
        .ok_or(BrokerError::Imap("imap_no_uidvalidity"))?;

    let mut uids = uid_search(&mut session, &criteria).await?;
    uids.sort_unstable_by(|a, b| b.cmp(a));
    uids.dedup();
    let total = u32::try_from(uids.len()).unwrap_or(u32::MAX);
    uids.truncate(limit);

    let mut found = Vec::with_capacity(uids.len());
    if !uids.is_empty() {
        let set = uids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let fetches: Vec<Fetch> = session
            .uid_fetch(
                set,
                "(UID FLAGS INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT)])",
            )
            .await
            .map_err(imap_error)?
            .try_collect()
            .await
            .map_err(imap_error)?;
        for &uid in &uids {
            // async-imap also yields unsolicited FETCH responses, such as a flags-only update
            // for a UID we asked about: use the response that carries what we requested.
            let Some(fetch) = fetches
                .iter()
                .filter(|f| f.uid == Some(uid))
                .max_by_key(|f| (f.header().is_some(), f.bodystructure().is_some()))
            else {
                continue;
            };
            let id = MessageId {
                mailbox: mailbox.clone(),
                uid_validity,
                uid,
            }
            .encode();
            let seen = fetch.flags().any(|flag| matches!(flag, Flag::Seen));
            let internal_date = fetch.internal_date().map(|d| d.to_rfc3339());
            let summary = message::summary(
                id,
                fetch.header(),
                seen,
                fetch.bodystructure(),
                internal_date,
            );
            found.push(summary);
        }
    }
    let _ = session.logout().await;

    // `uids` is newest first, so `found` already is.
    Ok(SearchOutput {
        total,
        messages: found,
    })
}

/// Runs `read`: one message from one of the account's folders, never marking it seen.
pub async fn read(
    account: &AccountConfig,
    input: ReadInput,
    html_max_bytes: usize,
) -> Result<ReadOutput, BrokerError> {
    let id = MessageId::decode(&input.id)?;
    let max_chars = input.max_chars.unwrap_or(20_000).clamp(1, 50_000) as usize;

    let mut session = connect(&account.imap).await?;
    let mailbox = resolve_target(
        &mut session,
        &account.folders,
        &FolderRule::Name(id.mailbox.clone()),
        BrokerError::MailboxNotAllowed,
    )
    .await?;
    let selected = session.examine(&mailbox).await.map_err(imap_error)?;
    id.check_fresh(
        selected
            .uid_validity
            .ok_or(BrokerError::Imap("imap_no_uidvalidity"))?,
    )?;

    // shortcut: read downloads the whole message including attachments, revisit if large mails hit BROKER_CALL_TIMEOUT_SECS.
    let fetches: Vec<Fetch> = session
        .uid_fetch(id.uid.to_string(), "(UID INTERNALDATE BODY.PEEK[])")
        .await
        .map_err(imap_error)?
        .try_collect()
        .await
        .map_err(imap_error)?;
    let fetch = fetches
        .iter()
        .find(|f| f.uid == Some(id.uid) && f.body().is_some())
        .ok_or(BrokerError::NotFound)?;
    let raw = fetch.body().unwrap_or_default().to_vec();
    let internal_date = fetch.internal_date().map(|d| d.to_rfc3339());
    let _ = session.logout().await;

    // Parsing hostile HTML is CPU work: keep it off the async runtime, and turn a panic in a
    // parser into an ordinary error.
    tokio::task::spawn_blocking(move || {
        message::extract(input.id, &raw, internal_date, max_chars, html_max_bytes)
    })
    .await
    .map_err(|_| BrokerError::Unparseable)?
}

/// Runs `list_folders`: the account's folders as the server names them.
pub async fn list_folders(account: &AccountConfig) -> Result<ListFoldersOutput, BrokerError> {
    let mut session = connect(&account.imap).await?;
    let folders = reachable(&mut session, &account.folders).await?;
    let _ = session.logout().await;
    Ok(ListFoldersOutput { folders })
}

/// Opens a TLS connection (implicit, or STARTTLS first) and logs in. LOGIN is only ever sent
/// over TLS.
pub async fn connect(cfg: &ServerConfig) -> Result<Session, BrokerError> {
    let io = BrokerError::Imap("imap_io");
    let client = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let mut tcp = TcpStream::connect((cfg.host.as_str(), cfg.port))
            .await
            .map_err(|_| io)?;
        if cfg.tls == TlsMode::StartTls {
            tcp = starttls(tcp).await?;
        }
        let server_name = ServerName::try_from(cfg.host.clone()).map_err(|_| io)?;
        let tls = TlsConnector::from(Arc::new(tls_config(cfg)))
            .connect(server_name, tcp)
            .await
            .map_err(|_| BrokerError::Imap("imap_tls"))?;
        let mut client = async_imap::Client::new(tls);
        // After STARTTLS the server sends no second greeting.
        if cfg.tls == TlsMode::Implicit {
            client
                .read_response()
                .await
                .map_err(|_| io)?
                .ok_or(BrokerError::Imap("imap_closed"))?;
        }
        Ok::<_, BrokerError>(client)
    })
    .await
    .map_err(|_| BrokerError::Timeout)??;

    client
        .login(&cfg.login, cfg.password.expose())
        .await
        .map_err(|(e, _)| match e {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => {
                BrokerError::LoginFailed
            }
            other => imap_error(other),
        })
}

/// Reads the greeting and upgrades a plain connection with STARTTLS. Any failure here is
/// `imap_starttls`, and the caller never gets to LOGIN. Bytes the server sent after its OK are
/// dropped with the plaintext reader, so none can be read as if they came over TLS.
#[expect(
    clippy::disallowed_methods,
    reason = "ADR-0004: STARTTLS, a constant command, is the second raw-command path"
)]
async fn starttls(tcp: TcpStream) -> Result<TcpStream, BrokerError> {
    let refused = BrokerError::Imap("imap_starttls");
    let mut client = async_imap::Client::new(tcp);
    client
        .read_response()
        .await
        .map_err(|_| refused)?
        .ok_or(refused)?;
    client
        .run_command_and_check_ok("STARTTLS", None)
        .await
        .map_err(|_| refused)?;
    Ok(client.into_inner())
}

/// The folders the account may reach, as the server lists them (one LIST).
async fn reachable(
    session: &mut Session,
    rules: &[FolderRule],
) -> Result<Vec<Folder>, BrokerError> {
    let names: Vec<Name> = session
        .list(Some(""), Some("*"))
        .await
        .map_err(imap_error)?
        .try_collect()
        .await
        .map_err(imap_error)?;
    Ok(select_reachable(
        names.iter().map(|n| (n.name(), n.attributes())),
        rules,
    ))
}

/// The folder gate: the listed name of the reachable folder `target` designates, or `refused`.
/// Callers open that name, never the text they were given.
async fn resolve_target(
    session: &mut Session,
    rules: &[FolderRule],
    target: &FolderRule,
    refused: BrokerError,
) -> Result<String, BrokerError> {
    designated(reachable(session, rules).await?, target).ok_or(refused)
}

/// The listed name of the folder among `folders` that `target` designates.
fn designated(folders: Vec<Folder>, target: &FolderRule) -> Option<String> {
    folders
        .into_iter()
        .find(|f| f.matches(target))
        .map(|f| f.name)
}

/// The listed mailboxes that one of `rules` names, skipping those that cannot be opened.
fn select_reachable<'a>(
    listed: impl Iterator<Item = (&'a str, &'a [NameAttribute<'a>])>,
    rules: &[FolderRule],
) -> Vec<Folder> {
    listed
        .filter(|(_, attributes)| {
            !attributes.iter().any(|a| match a {
                NameAttribute::NoSelect => true,
                NameAttribute::Extension(e) => e.eq_ignore_ascii_case("\\NonExistent"),
                _ => false,
            })
        })
        .map(|(name, attributes)| Folder {
            name: name.to_string(),
            special_use: SpecialUse::ALL
                .into_iter()
                .find(|u| attributes.contains(&name_attribute(*u)))
                .map(|u| u.token().to_string()),
        })
        .filter(|folder| rules.iter().any(|rule| folder.matches(rule)))
        .collect()
}

fn name_attribute(special_use: SpecialUse) -> NameAttribute<'static> {
    match special_use {
        SpecialUse::All => NameAttribute::All,
        SpecialUse::Archive => NameAttribute::Archive,
        SpecialUse::Drafts => NameAttribute::Drafts,
        SpecialUse::Flagged => NameAttribute::Flagged,
        SpecialUse::Junk => NameAttribute::Junk,
        SpecialUse::Sent => NameAttribute::Sent,
        SpecialUse::Trash => NameAttribute::Trash,
    }
}

impl Folder {
    /// True if `rule` designates this folder: the same name (INBOX in any case), or its role.
    fn matches(&self, rule: &FolderRule) -> bool {
        match rule {
            FolderRule::Name(name) => {
                *name == self.name
                    || (name.eq_ignore_ascii_case("INBOX")
                        && self.name.eq_ignore_ascii_case("INBOX"))
            }
            FolderRule::SpecialUse(u) => self.special_use.as_deref() == Some(u.token()),
        }
    }
}

/// What one server response means to the literal exchange below.
enum Step {
    Continue,
    Search(Vec<u32>),
    Done(bool),
    Other,
}

async fn next_step(session: &mut Session, tag: &RequestId) -> Result<Step, BrokerError> {
    let response = session
        .read_response()
        .await
        .map_err(|_| BrokerError::Imap("imap_io"))?
        .ok_or(BrokerError::Imap("imap_closed"))?;
    Ok(match response.parsed() {
        Response::Continue(_) => Step::Continue,
        Response::MailboxData(MailboxDatum::Search(uids)) => Step::Search(uids.clone()),
        Response::Done {
            tag: done, status, ..
        } if done == tag => Step::Done(*status == Status::Ok),
        _ => Step::Other,
    })
}

/// Sends `UID SEARCH` with its terms as synchronizing literals: each line after the first
/// is sent only once the server has answered `+`. One of the two raw-command paths (with
/// `starttls`).
#[expect(
    clippy::disallowed_methods,
    reason = "ADR-0004: a raw-command path; terms go as literals"
)]
async fn uid_search(session: &mut Session, criteria: &Criteria) -> Result<Vec<u32>, BrokerError> {
    let refused = BrokerError::Imap("imap_search_refused");
    let lines = criteria.to_lines();
    let tag = session.run_command(&lines[0]).await.map_err(imap_error)?;
    for line in &lines[1..] {
        loop {
            match next_step(session, &tag).await? {
                Step::Continue => break,
                Step::Done(_) => return Err(refused),
                Step::Search(_) | Step::Other => {}
            }
        }
        session
            .run_command_untagged(line)
            .await
            .map_err(imap_error)?;
    }
    let mut uids = Vec::new();
    loop {
        match next_step(session, &tag).await? {
            Step::Search(found) => uids.extend(found),
            Step::Done(true) => return Ok(uids),
            Step::Done(false) => return Err(refused),
            Step::Continue | Step::Other => {}
        }
    }
}

fn imap_error(e: async_imap::error::Error) -> BrokerError {
    use async_imap::error::Error;
    BrokerError::Imap(match e {
        Error::Io(_) => "imap_io",
        Error::No(_) => "imap_no",
        Error::Bad(_) => "imap_bad",
        Error::Parse(_) => "imap_parse",
        Error::ConnectionLost => "imap_closed",
        _ => "imap_other",
    })
}

/// Server certificates are checked against the public roots, or against the pinned
/// certificate when the account sets one. Shared by every mail connection.
fn tls_config(cfg: &ServerConfig) -> ClientConfig {
    // Name the provider explicitly: if another crate in the build enables a second rustls
    // provider, `ClientConfig::builder()` would panic.
    let provider = Arc::new(crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions");
    if let Some(cert) = &cfg.pinned_cert {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCert {
                cert: cert.clone(),
                provider,
            }))
            .with_no_client_auth()
    } else {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    }
}

/// Accepts exactly one certificate, byte for byte, and checks the handshake signatures made
/// with it. Name and expiry are not checked: Proton Bridge's self-signed certificate is issued
/// for 127.0.0.1 and pinned by the owner.
#[derive(Debug)]
struct PinnedCert {
    cert: CertificateDer<'static>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, tokio_rustls::rustls::Error> {
        if end_entity.as_ref() == self.cert.as_ref() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(tokio_rustls::rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::Secret;

    fn name(n: &str) -> FolderRule {
        FolderRule::Name(n.into())
    }

    /// What Gmail's LIST looks like, plus a non-selectable and a non-existent name.
    fn gmail_reachable(rules: &[FolderRule]) -> Vec<Folder> {
        let ext = |e: &'static str| NameAttribute::Extension(Cow::Borrowed(e));
        let listed: Vec<(&str, Vec<NameAttribute<'static>>)> = vec![
            ("INBOX", vec![ext("\\HasNoChildren")]),
            ("[Gmail]", vec![NameAttribute::NoSelect]),
            ("[Gmail]/All Mail", vec![NameAttribute::All]),
            ("[Gmail]/Spam", vec![NameAttribute::Junk]),
            ("[Gmail]/Drafts", vec![NameAttribute::Drafts]),
            ("Receipts", vec![]),
            ("Gone", vec![ext("\\NonExistent")]),
        ];
        select_reachable(listed.iter().map(|(n, a)| (*n, a.as_slice())), rules)
    }

    #[test]
    fn only_configured_folders_are_reachable_under_their_listed_names() {
        let rules = [
            name("inbox"),
            FolderRule::SpecialUse(SpecialUse::All),
            name("Receipts"),
            name("[Gmail]"),
            name("Gone"),
        ];
        let folders = gmail_reachable(&rules);
        let folder = |name: &str, special_use: Option<&str>| Folder {
            name: name.into(),
            special_use: special_use.map(String::from),
        };
        assert_eq!(
            folders,
            [
                folder("INBOX", None),
                folder("[Gmail]/All Mail", Some("\\All")),
                folder("Receipts", None),
            ]
        );

        let target = |t: FolderRule| designated(folders.clone(), &t);
        assert_eq!(target(name("Inbox")).as_deref(), Some("INBOX"));
        assert_eq!(
            target(FolderRule::SpecialUse(SpecialUse::All)).as_deref(),
            Some("[Gmail]/All Mail")
        );
        assert_eq!(
            target(name("[Gmail]/All Mail")).as_deref(),
            Some("[Gmail]/All Mail")
        );
        // A forged id naming Spam, Spam by its role, and a name in another case.
        assert_eq!(target(name("[Gmail]/Spam")), None);
        assert_eq!(target(FolderRule::SpecialUse(SpecialUse::Junk)), None);
        assert_eq!(target(name("receipts")), None);

        // Spam is reachable once it is listed.
        let with_junk = gmail_reachable(&[FolderRule::SpecialUse(SpecialUse::Junk)]);
        assert_eq!(with_junk, [folder("[Gmail]/Spam", Some("\\Junk"))]);
    }

    #[test]
    fn the_pin_accepts_only_its_own_certificate() {
        let pin = PinnedCert {
            cert: CertificateDer::from(vec![1, 2, 3]),
            provider: Arc::new(crypto::aws_lc_rs::default_provider()),
        };
        let server = ServerName::try_from("127.0.0.1").unwrap();
        let accepts = |der: &[u8]| {
            pin.verify_server_cert(
                &CertificateDer::from(der.to_vec()),
                &[],
                &server,
                &[],
                UnixTime::now(),
            )
            .is_ok()
        };
        assert!(accepts(&[1, 2, 3]));
        assert!(!accepts(&[1, 2, 4]) && !accepts(&[1, 2, 3, 0]) && !accepts(&[]));
    }

    /// A plaintext server that greets, answers the first command with `reply`, then answers
    /// anything else (a TLS ClientHello) with bytes that are not TLS. Returns all it received.
    async fn fake_server(reply: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(b"* OK ready\r\n").await.unwrap();
            let (mut seen, mut buf, mut replied) = (Vec::new(), [0u8; 4096], false);
            loop {
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
                if !replied && seen.ends_with(b"\r\n") {
                    let tag = String::from_utf8_lossy(&seen)
                        .split(' ')
                        .next()
                        .unwrap()
                        .to_string();
                    let _ = stream.write_all(format!("{tag} {reply}").as_bytes()).await;
                    replied = true;
                } else if replied {
                    let _ = stream.write_all(b"not tls\r\n").await;
                }
            }
            String::from_utf8_lossy(&seen).into_owned()
        });
        (port, server)
    }

    #[tokio::test]
    async fn login_is_never_sent_before_tls() {
        for (reply, expected) in [
            ("BAD not now\r\n", "imap_starttls"),
            ("NO disabled\r\n", "imap_starttls"),
            // OK, then more plaintext: TLS must still be negotiated, with no plaintext fallback.
            ("OK begin TLS\r\n* OK injected\r\n", "imap_tls"),
        ] {
            let (port, server) = fake_server(reply).await;
            let cfg = ServerConfig {
                host: "127.0.0.1".into(),
                port,
                tls: TlsMode::StartTls,
                login: "someone".into(),
                // Long and distinctive: the ClientHello the server records is random bytes.
                password: Secret::new("never-sent-before-tls-0123456789"),
                pinned_cert: None,
            };
            assert_eq!(
                connect(&cfg).await.err(),
                Some(BrokerError::Imap(expected)),
                "{reply:?}"
            );
            let seen = server.await.unwrap();
            assert!(seen.contains("STARTTLS"), "{seen:?}");
            assert!(
                !seen.contains("LOGIN") && !seen.contains("never-sent-before-tls"),
                "{seen:?}"
            );
        }
    }
}
