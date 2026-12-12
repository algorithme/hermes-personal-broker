//! The only code that talks to the mail server, and it only reads: LOGIN, LIST, EXAMINE
//! (read-only select), UID SEARCH and UID FETCH with BODY.PEEK, then LOGOUT. One connection
//! per tool call. async-imap errors are reduced to a static kind here and never shown or
//! logged, because their text can carry server data.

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
use tokio_rustls::rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::config::ImapConfig;
use crate::criteria::Criteria;
use crate::id::MessageId;
use crate::message;
use crate::tools::{BrokerError, ReadInput, ReadOutput, Scope, SearchInput, SearchOutput};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

type Session = async_imap::Session<TlsStream<TcpStream>>;

/// Runs `search`: newest `limit` matches in INBOX or the `\All` mailbox, metadata only.
pub async fn search(cfg: &ImapConfig, input: SearchInput) -> Result<SearchOutput, BrokerError> {
    let criteria = Criteria::build(&input)?;
    let limit = input.limit.unwrap_or(20).clamp(1, 50) as usize;

    let mut session = connect(cfg).await?;
    let mailbox = match input.scope.unwrap_or_default() {
        Scope::Inbox => "INBOX".to_string(),
        Scope::All => resolve_all(&mut session)
            .await?
            .ok_or(BrokerError::NoAllMailbox)?,
    };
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

/// Runs `read`: one message from INBOX or the `\All` mailbox, never marking it seen.
pub async fn read(
    cfg: &ImapConfig,
    input: ReadInput,
    html_max_bytes: usize,
) -> Result<ReadOutput, BrokerError> {
    let id = MessageId::decode(&input.id)?;
    let max_chars = input.max_chars.unwrap_or(20_000).clamp(1, 50_000) as usize;

    let mut session = connect(cfg).await?;
    if !id.mailbox.eq_ignore_ascii_case("INBOX") {
        let all = resolve_all(&mut session).await?;
        if all.as_deref() != Some(id.mailbox.as_str()) {
            return Err(BrokerError::MailboxNotAllowed);
        }
    }
    let selected = session.examine(&id.mailbox).await.map_err(imap_error)?;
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

/// Opens a TLS connection and logs in.
pub async fn connect(cfg: &ImapConfig) -> Result<Session, BrokerError> {
    let io = BrokerError::Imap("imap_io");
    let client = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let tcp = TcpStream::connect((cfg.host.as_str(), cfg.port))
            .await
            .map_err(|_| io)?;
        let server_name = ServerName::try_from(cfg.host.clone()).map_err(|_| io)?;
        let tls = TlsConnector::from(Arc::new(tls_config(cfg)))
            .connect(server_name, tcp)
            .await
            .map_err(|_| BrokerError::Imap("imap_tls"))?;
        let mut client = async_imap::Client::new(tls);
        client
            .read_response()
            .await
            .map_err(|_| io)?
            .ok_or(BrokerError::Imap("imap_closed"))?;
        Ok::<_, BrokerError>(client)
    })
    .await
    .map_err(|_| BrokerError::Timeout)??;

    client
        .login(&cfg.user, cfg.password.expose())
        .await
        .map_err(|(e, _)| match e {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => {
                BrokerError::LoginFailed
            }
            other => imap_error(other),
        })
}

/// The name of the mailbox carrying the special-use `\All` flag (Gmail's localized
/// "All Mail"), if the server has one.
async fn resolve_all(session: &mut Session) -> Result<Option<String>, BrokerError> {
    let names: Vec<Name> = session
        .list(Some(""), Some("*"))
        .await
        .map_err(imap_error)?
        .try_collect()
        .await
        .map_err(imap_error)?;
    Ok(names
        .iter()
        .find(|n| n.attributes().contains(&NameAttribute::All))
        .map(|n| n.name().to_string()))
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
/// is sent only once the server has answered `+`. The only raw-command path in the broker.
#[expect(
    clippy::disallowed_methods,
    reason = "ADR-0001: the one raw-command path; terms go as literals"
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

fn tls_config(cfg: &ImapConfig) -> ClientConfig {
    // Name the provider explicitly: if another crate in the build enables a second rustls
    // provider, `ClientConfig::builder()` would panic.
    let provider = Arc::new(crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions");
    if cfg.insecure_accept_any_cert {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCertForTests(provider)))
            .with_no_client_auth()
    } else {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    }
}

/// Test only (enabled by `IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS`, loopback hosts only):
/// accepts any certificate, still checking handshake signatures.
#[derive(Debug)]
struct AcceptAnyCertForTests(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCertForTests {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, tokio_rustls::rustls::Error> {
        Ok(ServerCertVerified::assertion())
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
            &self.0.signature_verification_algorithms,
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
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
