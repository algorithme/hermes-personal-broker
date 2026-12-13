//! End-to-end test against a disposable Dovecot server (no real account):
//!
//!     docker compose -f tests/imap/compose.yaml up -d
//!     cargo test -- --ignored --nocapture
//!     docker compose -f tests/imap/compose.yaml down
//!
//! Seeding uses IMAP APPEND from this test only; the broker itself has no write path.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_imap::types::{Fetch, Flag};
use futures_util::TryStreamExt;
use hermes_personal_broker::config::Config;
use hermes_personal_broker::id::MessageId;
use hermes_personal_broker::{LOG_FILTER, app, imap};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;

const TOKEN: &str = "integration-test-token-0123456789abcdef";
const IMAP_PASSWORD: &str = "integration-test-only";

#[tokio::test]
#[ignore = "needs the test IMAP server: docker compose -f tests/imap/compose.yaml up -d"]
#[expect(
    clippy::disallowed_methods,
    reason = "seeding the test server needs APPEND; the broker itself has no write path"
)]
async fn search_and_read_against_a_real_imap_server() {
    let logs = CapturedLogs::default();
    let filter: tracing_subscriber::filter::Targets = LOG_FILTER.parse().unwrap();
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(logs.clone()))
        .with(filter)
        .init();

    // A fresh user per run gives an empty mailbox, so counts are exact and reruns pass.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = format!("zq{nonce}");
    let user = format!("it-{nonce}");
    let config = test_config(&user);

    // Seed: one INBOX message with an attachment, one in "All Mail", one in Junk.
    let mut imap_session = connect_with_retry(&config).await;
    let inbox_message = message(
        &format!("=?UTF-8?Q?Rapport_caf=C3=A9_{marker}?="),
        &marker,
        true,
    );
    imap_session
        .append("INBOX", None, None, &inbox_message)
        .await
        .unwrap();
    let all_message = message(
        &format!("Archived {marker}"),
        &format!("archived {marker}"),
        false,
    );
    imap_session
        .append("All Mail", None, None, &all_message)
        .await
        .unwrap();
    // A different token, so the `text: marker` counts below stay exact.
    let html_marker = format!("hq{nonce}");
    imap_session
        .append("INBOX", None, None, html_message(&html_marker))
        .await
        .unwrap();
    imap_session
        .append("Junk", None, None, message("Junk", &marker, false))
        .await
        .unwrap();
    let junk_validity = imap_session
        .examine("Junk")
        .await
        .unwrap()
        .uid_validity
        .unwrap();

    // Start the broker in-process.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app(&config)).into_future());
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Raw HTTP: health check, and /mcp refuses requests without the right token.
    let health = http.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    assert_eq!(health.text().await.unwrap(), "ok");
    for authorization in [None, Some("Bearer wrong-token-0123456789abcdef0123")] {
        let mut request = discover_request(&http, &base, "127.0.0.1");
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        assert_eq!(
            request.send().await.unwrap().status(),
            401,
            "{authorization:?}"
        );
    }
    // Hermes calls http://broker:8080/mcp; its Host header must pass rmcp's Host check.
    let as_hermes = discover_request(&http, &base, "broker:8080")
        .header("authorization", format!("Bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(as_hermes.status(), 200);

    // MCP client with the token.
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")).auth_header(TOKEN),
    );
    let client = ().serve(transport).await.expect("MCP client connects");

    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(names, ["read", "search"]);
    println!(
        "ADVERTISED TOOLS:\n{}",
        serde_json::to_string_pretty(&tools).unwrap()
    );

    // search finds the seeded message, unread, with its attachment flagged.
    let found = ok(call(&client, "search", json!({ "text": marker })).await);
    assert_eq!(found["total"], 1);
    let summary = &found["messages"][0];
    assert_eq!(summary["unread"], true);
    assert_eq!(summary["has_attachments"], true);
    assert_eq!(summary["subject"], format!("Rapport café {marker}"));
    assert_eq!(summary["from"], "Integration Sender <sender@example.test>");
    let id = summary["id"].as_str().unwrap().to_string();

    // Non-ASCII terms go through CHARSET UTF-8 and a literal.
    let by_subject = ok(call(
        &client,
        "search",
        json!({ "subject": "café", "unread_only": true }),
    )
    .await);
    assert_eq!(by_subject["total"], 1);
    assert_eq!(by_subject["messages"][0]["id"], id.as_str());

    // read returns the body and describes the attachment.
    let read = ok(call(&client, "read", json!({ "id": id })).await);
    assert!(
        read["body"]
            .as_str()
            .unwrap()
            .contains(&format!("Hello from the integration test {marker}"))
    );
    assert_eq!(read["truncated"], false);
    assert_eq!(
        read["attachments"],
        json!([{ "name": "report.pdf", "type": "application/pdf", "size": 15 }])
    );
    let short = ok(call(&client, "read", json!({ "id": id, "max_chars": 5 })).await);
    assert_eq!(
        (short["body"].as_str().unwrap(), &short["truncated"]),
        ("Hello", &json!(true))
    );

    // HTML mail comes back as Markdown: the HTML part over the plain one, links as numbered
    // footnotes, images as their alt text without the URL.
    let news = ok(call(&client, "search", json!({ "text": html_marker })).await);
    assert_eq!(news["total"], 1);
    let news_id = news["messages"][0]["id"].as_str().unwrap();
    let news = ok(call(&client, "read", json!({ "id": news_id })).await);
    let body = news["body"].as_str().unwrap();
    println!("MARKDOWN BODY:\n{body}");
    for expected in [
        "**Big**",
        "[the article][1]",
        "[1]: https://news.example.test/article",
        "[image: Logo]",
    ] {
        assert!(body.contains(expected), "{expected:?} not in {body}");
    }
    assert!(!body.contains("pixel.example.test") && !body.contains("Plain fallback"));

    // The message is still unseen, checked directly on the server and through search.
    let uid = MessageId::decode(&id).unwrap().uid;
    imap_session.examine("INBOX").await.unwrap();
    let fetches: Vec<Fetch> = imap_session
        .uid_fetch(uid.to_string(), "FLAGS")
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let fetch = fetches
        .iter()
        .find(|f| f.uid == Some(uid))
        .expect("seeded message still there");
    assert!(
        !fetch.flags().any(|f| matches!(f, Flag::Seen)),
        "read marked the message as seen"
    );
    let still_unread = ok(call(
        &client,
        "search",
        json!({ "text": marker, "unread_only": true }),
    )
    .await);
    assert_eq!(still_unread["total"], 1);

    // scope "all" uses the \All mailbox, and its ids are readable.
    let archived = ok(call(
        &client,
        "search",
        json!({ "scope": "all", "text": "archived" }),
    )
    .await);
    assert_eq!(archived["total"], 1);
    let archived_id = archived["messages"][0]["id"].as_str().unwrap();
    assert_eq!(MessageId::decode(archived_id).unwrap().mailbox, "All Mail");
    let archived_read = ok(call(&client, "read", json!({ "id": archived_id })).await);
    assert!(archived_read["body"].as_str().unwrap().contains("archived"));

    // Refusals: another mailbox, a stale UIDVALIDITY, a malformed id, a bad date.
    let junk_id = MessageId {
        mailbox: "Junk".into(),
        uid_validity: junk_validity,
        uid: 1,
    }
    .encode();
    assert!(
        err(call(&client, "read", json!({ "id": junk_id })).await)
            .contains("not point to a searchable mailbox")
    );
    let mut stale = MessageId::decode(&id).unwrap();
    stale.uid_validity = stale.uid_validity.wrapping_add(1);
    assert!(err(call(&client, "read", json!({ "id": stale.encode() })).await).contains("stale"));
    assert!(err(call(&client, "read", json!({ "id": "not-an-id" })).await).contains("invalid id"));
    assert!(
        err(call(&client, "search", json!({ "since": "2026-02-30" })).await).contains("YYYY-MM-DD")
    );

    let _ = imap_session.logout().await;
    let _ = client.cancel().await;

    // Logs: one line per tool call, and no mail content or secrets.
    let logged = logs.text();
    println!("BROKER LOG:\n{logged}");
    assert!(logged.contains("tool=\"search\"") && logged.contains("outcome=\"ok\""));
    assert!(
        logged.contains("outcome=\"stale_id\"")
            && logged.contains("outcome=\"mailbox_not_allowed\"")
    );
    for secret_or_content in [
        marker.as_str(),
        "café",
        "Rapport",
        "example.test",
        "Hello from",
        "report.pdf",
        html_marker.as_str(),
        "the article",
        TOKEN,
        IMAP_PASSWORD,
        user.as_str(),
    ] {
        assert!(
            !logged.contains(secret_or_content),
            "log contains {secret_or_content:?}"
        );
    }
}

fn test_config(user: &str) -> Config {
    let dir = std::env::temp_dir().join(format!("broker-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
    std::fs::write(dir.join("password"), IMAP_PASSWORD).unwrap();
    let vars = [
        ("BROKER_TOKEN_FILE", dir.join("token").display().to_string()),
        (
            "IMAP_PASSWORD_FILE",
            dir.join("password").display().to_string(),
        ),
        ("IMAP_USER", user.to_string()),
        ("IMAP_HOST", "127.0.0.1".into()),
        (
            "IMAP_PORT",
            std::env::var("TEST_IMAP_PORT").unwrap_or_else(|_| "31993".into()),
        ),
        ("IMAP_TLS_INSECURE_ACCEPT_ANY_CERT_FOR_TESTS", "true".into()),
    ];
    Config::from_lookup(|name| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.clone())
    })
    .expect("test configuration is valid")
}

/// `compose up -d` returns before Dovecot listens, so retry the first connection briefly.
async fn connect_with_retry(
    config: &Config,
) -> async_imap::Session<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    for _ in 0..40 {
        if let Ok(session) = imap::connect(&config.imap).await {
            return session;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!(
        "cannot reach the test IMAP server on 127.0.0.1; start it with: docker compose -f tests/imap/compose.yaml up -d"
    );
}

fn message(encoded_subject: &str, marker: &str, with_attachment: bool) -> String {
    let attachment = if with_attachment {
        "--b\r\nContent-Type: application/pdf; name=\"report.pdf\"\r\nContent-Disposition: attachment; filename=\"report.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJcfsj6IK\r\n"
    } else {
        ""
    };
    format!(
        "From: Integration Sender <sender@example.test>\r\nTo: Recipient <recipient@example.test>\r\nSubject: {encoded_subject}\r\nDate: Thu, 10 Dec 2026 12:00:00 +0100\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello from the integration test {marker}.\r\n{attachment}--b--\r\n"
    )
}

/// A newsletter-style multipart/alternative message: a plain part, and an HTML part with a
/// link and a remote image.
fn html_message(marker: &str) -> String {
    format!(
        "From: News <news@example.test>\r\nTo: Recipient <recipient@example.test>\r\nSubject: Newsletter {marker}\r\nDate: Thu, 10 Dec 2026 13:00:00 +0100\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n--a\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nPlain fallback {marker}\r\n--a\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p><b>Big</b> news {marker}: read <a href=\"https://news.example.test/article\">the article</a>.</p><img src=\"https://pixel.example.test/p.gif\" alt=\"Logo\">\r\n--a--\r\n"
    )
}

fn discover_request(http: &reqwest::Client, base: &str, host: &str) -> reqwest::RequestBuilder {
    http.post(format!("{base}/mcp"))
        .header("host", host)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "server/discover")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#)
}

async fn call(
    client: &RunningService<RoleClient, ()>,
    tool: &'static str,
    arguments: Value,
) -> CallToolResult {
    let arguments = arguments.as_object().unwrap().clone();
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap_or_else(|e| panic!("{tool} call failed at the protocol level: {e}"))
}

/// The structured result of a successful call, after checking the text block repeats it.
fn ok(result: CallToolResult) -> Value {
    assert_ne!(
        result.is_error,
        Some(true),
        "unexpected tool error: {:?}",
        text_of(&result)
    );
    let structured = result
        .structured_content
        .clone()
        .expect("structured content");
    let text: Value = serde_json::from_str(&text_of(&result)).expect("text block is JSON");
    assert_eq!(text, structured, "text block and structured content differ");
    structured
}

/// The message of a tool-level error.
fn err(result: CallToolResult) -> String {
    assert_eq!(
        result.is_error,
        Some(true),
        "expected a tool error, got {:?}",
        result.structured_content
    );
    text_of(&result)
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .map(|t| t.text.as_str())
        .collect()
}

/// Collects everything the broker logs during the test.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
