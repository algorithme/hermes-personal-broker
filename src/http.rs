//! HTTP edges: the bearer-token check in front of everything but `/healthz`, and that
//! unauthenticated health check.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;

use crate::config::Secret;

/// True if `authorization` is `Bearer <token>` with exactly the configured token.
/// The comparison is constant-time; only the length can leak.
pub fn token_matches(authorization: Option<&HeaderValue>, token: &Secret) -> bool {
    let Some(value) = authorization.and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, presented)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && bool::from(presented.trim().as_bytes().ct_eq(token.expose().as_bytes()))
}

/// Middleware for every path but `/healthz`: anything without the right bearer token gets an
/// empty 401.
pub async fn require_bearer(
    State(token): State<Arc<Secret>>,
    request: Request,
    next: Next,
) -> Response {
    if token_matches(request.headers().get(header::AUTHORIZATION), &token) {
        return next.run(request).await;
    }
    tracing::warn!("rejected a request without a valid bearer token");
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
    )
        .into_response()
}

pub async fn healthz() -> &'static str {
    "ok"
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn check(value: &str) -> bool {
        token_matches(
            Some(&HeaderValue::from_str(value).unwrap()),
            &Secret::new(TOKEN),
        )
    }

    #[test]
    fn only_the_exact_token_passes() {
        assert!(check(&format!("Bearer {TOKEN}")));
        assert!(check(&format!("bearer {TOKEN}")));
        assert!(!check(&format!("Bearer {}x", &TOKEN[..31])));
        assert!(!check(&format!("Bearer {}", &TOKEN[..31])));
        assert!(!check(&format!("Bearer {TOKEN}0")));
        assert!(!check(&format!("Basic {TOKEN}")));
        assert!(!check(TOKEN));
        assert!(!check("Bearer "));
        assert!(!token_matches(None, &Secret::new(TOKEN)));
    }
}
