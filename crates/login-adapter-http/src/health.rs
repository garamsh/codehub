//! The probes, and the answer to a path no route serves.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::LoginRoutes;

/// What the readiness probe asks about.
#[async_trait::async_trait]
pub trait Readiness: Send + Sync {
    /// Whether every dependency of the role answers now.
    ///
    /// # Errors
    ///
    /// [`NotReady`] naming what did not answer.
    async fn check(&self) -> Result<(), NotReady>;
}

/// Why the role is not ready: the short reason `/readyz` answers 503 with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NotReady(pub &'static str);

/// The process is up.
pub(crate) async fn live() -> &'static str {
    "ok"
}

/// 200 where every dependency answers, and 503 naming the one that does not.
pub(crate) async fn ready(State(routes): State<Arc<LoginRoutes>>) -> Response {
    match routes.readiness.check().await {
        Ok(()) => (StatusCode::OK, "ready").into_response(),
        Err(NotReady(reason)) => (StatusCode::SERVICE_UNAVAILABLE, reason).into_response(),
    }
}

/// 404 for a path no route serves.
pub(crate) async fn no_route() -> Response {
    (StatusCode::NOT_FOUND, "no such route").into_response()
}
