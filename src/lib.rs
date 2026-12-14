//! Mail broker: exposes mail accounts over MCP (Streamable HTTP, one endpoint per account at
//! `/mcp/<name>`), each with only the tools and folders its configuration allows, so an AI
//! agent can use mail without holding the credentials.

pub mod caps;
pub mod config;
pub mod criteria;
pub mod http;
pub mod id;
pub mod imap;
pub mod message;
pub mod tools;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::config::Config;
use crate::tools::{Account, Broker, Limits};

/// Log filter, fixed in code: rmcp logs message payloads at TRACE and handler errors (which
/// can quote arguments) at WARN in `rmcp::service`, so neither can reach the output.
pub const LOG_FILTER: &str = "info,rmcp=warn,rmcp::service=error";

/// The whole HTTP surface: unauthenticated `GET /healthz`, and one MCP endpoint per account
/// at `/mcp/<name>`. Every other path, unknown ones included, needs the bearer token first; an
/// unknown one then gets 404. Every MCP request is served statelessly; no session is kept
/// between requests.
pub fn app(config: &Config) -> Router {
    let limits = Limits {
        call_timeout: config.call_timeout,
        html_max_bytes: config.html_max_bytes,
    };
    let mut accounts = Router::new();
    for account in &config.accounts {
        let broker = Broker::new(Arc::new(Account::new(account.clone())), limits);
        let service = StreamableHttpService::new(
            move || Ok(broker.clone()),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true)
                .with_allowed_hosts(config.allowed_hosts.clone()),
        );
        accounts = accounts.route_service(&format!("/{}", account.name), service);
    }
    // `layer`, not `route_layer`, so the token check covers the fallback too; `/healthz` is
    // added after it, so it alone stays open.
    Router::new()
        .nest("/mcp", accounts)
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(from_fn_with_state(
            Arc::new(config.token.clone()),
            http::require_bearer,
        ))
        .route("/healthz", get(http::healthz))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    const TOML: &str = r#"
token_file = "token"

[accounts.a]
address = "a@example.test"
tools = ["search", "read"]
folders = ["INBOX"]
imap = { host = "127.0.0.1", port = 1, password_file = "pw" }

[accounts.b]
address = "b@example.test"
tools = ["list_folders"]
folders = ["INBOX"]
imap = { host = "127.0.0.1", port = 1, password_file = "pw" }
"#;

    fn test_app() -> Router {
        let config = Config::from_toml(TOML, &|path| match path {
            "token" => Ok(TOKEN.into()),
            _ => Ok("unused".into()),
        })
        .unwrap();
        app(&config)
    }

    /// A stateless (MCP 2026-07-28) JSON-RPC request, as Hermes Agent sends it.
    fn mcp_request(
        path: &str,
        host: &str,
        authorization: Option<&str>,
        method: &str,
        params: &str,
    ) -> Request<Body> {
        let mut request = Request::post(path)
            .header("host", host)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method);
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"test","version":"0"}}"#;
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{params}{meta}}}}}"#
        );
        request.body(Body::from(body)).unwrap()
    }

    /// The `server/discover` probe Hermes Agent sends first.
    fn discover(path: &str, host: &str, authorization: Option<&str>) -> Request<Body> {
        mcp_request(path, host, authorization, "server/discover", "")
    }

    async fn status(request: Request<Body>) -> StatusCode {
        test_app().oneshot(request).await.unwrap().status()
    }

    async fn json(request: Request<Body>) -> serde_json::Value {
        let response = test_app().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn healthz_needs_no_token() {
        let response = test_app()
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(&body[..], b"ok");
    }

    #[tokio::test]
    async fn every_path_but_healthz_requires_the_token() {
        let wrong = format!("Bearer {}", TOKEN.replace('0', "1"));
        for path in [
            "/mcp", "/mcp/", "/mcp/a", "/mcp/b", "/mcp/x", "/mcp/a/x", "/x",
        ] {
            for authorization in [None, Some(wrong.as_str())] {
                assert_eq!(
                    status(discover(path, "broker:8080", authorization)).await,
                    StatusCode::UNAUTHORIZED,
                    "{path} {authorization:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn unknown_paths_are_not_found_after_the_token_check() {
        let auth = format!("Bearer {TOKEN}");
        for path in ["/mcp", "/mcp/", "/mcp/x", "/mcp/a/x", "/x"] {
            assert_eq!(
                status(discover(path, "broker:8080", Some(&auth))).await,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn hermes_host_is_accepted_and_others_are_not() {
        let auth = format!("Bearer {TOKEN}");
        assert_eq!(
            status(discover("/mcp/a", "broker:8080", Some(&auth))).await,
            StatusCode::OK
        );
        assert_eq!(
            status(discover("/mcp/a", "evil:8080", Some(&auth))).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn each_endpoint_offers_only_its_accounts_tools() {
        let auth = format!("Bearer {TOKEN}");
        let names = |listed: serde_json::Value| -> Vec<String> {
            let mut names: Vec<String> = listed["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect();
            names.sort();
            names
        };
        let list = |path| mcp_request(path, "broker:8080", Some(&auth), "tools/list", "");
        assert_eq!(names(json(list("/mcp/a")).await), ["read", "search"]);
        assert_eq!(names(json(list("/mcp/b")).await), ["list_folders"]);

        // A tool the account does not allow is unknown, before any mail server is contacted.
        let mut call = mcp_request(
            "/mcp/a",
            "broker:8080",
            Some(&auth),
            "tools/call",
            r#""name":"list_folders","arguments":{},"#,
        );
        call.headers_mut()
            .insert("mcp-name", "list_folders".parse().unwrap());
        let refused = json(call).await;
        assert_eq!(refused["error"]["message"], "tool not found", "{refused}");
    }
}
