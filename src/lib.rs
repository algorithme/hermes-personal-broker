//! Read-only mail broker: exposes `search` and `read` over MCP (Streamable HTTP at `/mcp`)
//! for one IMAP mailbox, so an AI agent can read mail without holding its credentials.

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
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::config::Config;
use crate::tools::{Broker, State};

/// Log filter, fixed in code: rmcp logs message payloads at TRACE and handler errors (which
/// can quote arguments) at WARN in `rmcp::service`, so neither can reach the output.
pub const LOG_FILTER: &str = "info,rmcp=warn,rmcp::service=error";

/// The whole HTTP surface: unauthenticated `GET /healthz`, and `/mcp` behind the bearer token.
/// Every MCP request is served statelessly; no session is kept between requests.
pub fn app(config: &Config) -> Router {
    let broker = Broker::new(Arc::new(State::new(config)));
    let mcp = StreamableHttpService::new(
        move || Ok(broker.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts(config.allowed_hosts.clone()),
    );
    Router::new()
        .route_service("/mcp", mcp)
        .route_layer(from_fn_with_state(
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

    fn test_app() -> Router {
        let config = Config {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            allowed_hosts: vec!["broker".into(), "localhost".into(), "127.0.0.1".into()],
            imap: config::ImapConfig {
                host: "127.0.0.1".into(),
                port: 1,
                user: "nobody".into(),
                password: config::Secret::new("unused"),
                insecure_accept_any_cert: false,
            },
            token: config::Secret::new(TOKEN),
            search_cap: 1,
            read_cap: 1,
            html_max_bytes: 1024,
            call_timeout: std::time::Duration::from_secs(1),
        };
        app(&config)
    }

    /// The stateless `server/discover` probe Hermes Agent sends first.
    fn discover(host: &str, authorization: Option<&str>) -> Request<Body> {
        let mut request = Request::post("/mcp")
            .header("host", host)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "server/discover");
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"test","version":"0"}}}}"#;
        request.body(Body::from(body)).unwrap()
    }

    async fn status(request: Request<Body>) -> StatusCode {
        test_app().oneshot(request).await.unwrap().status()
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
    async fn mcp_requires_the_token() {
        assert_eq!(
            status(discover("broker:8080", None)).await,
            StatusCode::UNAUTHORIZED
        );
        let wrong = format!("Bearer {}", TOKEN.replace('0', "1"));
        assert_eq!(
            status(discover("broker:8080", Some(&wrong))).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn hermes_host_is_accepted_and_others_are_not() {
        let auth = format!("Bearer {TOKEN}");
        assert_eq!(
            status(discover("broker:8080", Some(&auth))).await,
            StatusCode::OK
        );
        assert_eq!(
            status(discover("evil:8080", Some(&auth))).await,
            StatusCode::FORBIDDEN
        );
    }
}
