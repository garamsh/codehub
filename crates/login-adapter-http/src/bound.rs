//! How many requests the routes serve at once and how long one may take, bounded as the core's
//! roles bound theirs (ADR 0055): a request past the most in flight, or one that takes too long, is
//! answered 503.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower::ServiceExt as _;
use tower::timeout::Timeout;

/// How long a caller turned away for the requests in flight is told to wait, in seconds.
const RETRY_AFTER_SECONDS: u64 = 1;

/// The bounds on the provider's routes; the probes are not subject to them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bounds {
    /// The most requests served at once; one more is answered 503 with `Retry-After`.
    pub max_in_flight: NonZeroUsize,
    /// How long a request may take before it is answered 503.
    pub request_timeout: Duration,
}

/// The bounds, and the number of requests in flight now.
pub(crate) struct InFlight {
    bounds: Bounds,
    current: AtomicUsize,
}

/// A place among the requests in flight, given back when it is dropped.
struct Slot<'a>(&'a AtomicUsize);

impl InFlight {
    /// No request in flight yet, under `bounds`.
    pub(crate) const fn new(bounds: Bounds) -> Self {
        Self {
            bounds,
            current: AtomicUsize::new(0),
        }
    }

    /// A place, or `None` where all are taken.
    fn enter(&self) -> Option<Slot<'_>> {
        if self.current.fetch_add(1, Ordering::AcqRel) >= self.bounds.max_in_flight.get() {
            self.current.fetch_sub(1, Ordering::AcqRel);
            None
        } else {
            Some(Slot(&self.current))
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answers 503 where as many requests are in flight as the bounds take, and bounds the time of
/// every other.
pub(crate) async fn bound(
    State(in_flight): State<Arc<InFlight>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(_slot) = in_flight.enter() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, RETRY_AFTER_SECONDS.to_string())],
            "the login module is serving as many requests as it takes",
        )
            .into_response();
    };
    Timeout::new(next, in_flight.bounds.request_timeout)
        .oneshot(request)
        .await
        .unwrap_or_else(|_| {
            (StatusCode::SERVICE_UNAVAILABLE, "the request took too long").into_response()
        })
}
