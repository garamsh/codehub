//! The span, the log line and the duration of every API request, and the scrape of `/metrics`
//! (ADR 0056). The probes and `/metrics` itself are outside it.

use std::sync::Arc;
use std::time::Instant;

use app::domain::organisation::actor::Act;
use app::domain::organisation::credential::Presentation;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::spiffe::SpiffeId;
use app::port::driving::organisation::authentication::{Authentication, AuthenticationError};
use async_trait::async_trait;
use axum::extract::{MatchedPath, Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use opentelemetry::trace::TraceContextExt;
use opentelemetry_http::HeaderExtractor;
use tracing::{Instrument, Span, field};
use tracing_opentelemetry::OpenTelemetrySpanExt;

use crate::Scrape;

/// The histogram of API request durations, by method, route and status.
const REQUEST_DURATION: &str = "codehub_http_request_duration_seconds";

/// The label of a request method: the standard ones by name and every other as `other`, so that a
/// caller who needs no credential to send a method cannot make a series of its own.
fn method_label(method: &axum::http::Method) -> String {
    use axum::http::Method;
    let standard = [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
    ];
    if standard.contains(method) {
        method.as_str().to_owned()
    } else {
        "other".to_owned()
    }
}

/// Wraps one request in the span `http.request`, continuing the trace its `traceparent` header
/// names, logs it once and records its duration. The log line carries the method, the route
/// template and the status, never the headers, the query or the body. The span carries the party
/// acting for the caller once [`Recorded`] has established the caller, and so does every line logged in it,
/// the request's own included.
pub(crate) async fn observe(request: Request, next: Next) -> Response {
    let method = method_label(request.method());
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "unmatched".to_owned(), |path| path.as_str().to_owned());
    let parent = opentelemetry::global::get_text_map_propagator(|propagator| {
        propagator.extract(&HeaderExtractor(request.headers()))
    });
    let span = tracing::info_span!(
        "http.request",
        otel.name = format!("{method} {route}"),
        http.method = %method,
        http.route = %route,
        http.status_code = field::Empty,
        trace_id = field::Empty,
        actor.issuer = field::Empty,
        actor.subject = field::Empty,
        actor.chain = field::Empty,
        device = field::Empty,
        bot_run = field::Empty,
    );
    // Without a tracing-opentelemetry layer there is no parent to set and no trace to name.
    if span.set_parent(parent).is_ok() {
        let trace_id = span.context().span().span_context().trace_id();
        span.record("trace_id", trace_id.to_string());
    }
    let started = Instant::now();
    let response = next.run(request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    let elapsed = started.elapsed();
    span.record("http.status_code", status);
    span.in_scope(|| {
        tracing::info!(
            target: "codehub::http",
            method = %method,
            route = %route,
            status,
            duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "request"
        );
    });
    metrics::histogram!(
        REQUEST_DURATION,
        "method" => method,
        "route" => route,
        "status" => status.to_string()
    )
    .record(elapsed.as_secs_f64());
    response
}

/// The authentication every route reaches through the router's state, recording the party acting
/// for each caller it establishes on the request's span (ADR 0101). The router wraps its state's
/// authentication in it once, so that no route that identifies its caller, whichever extractor or
/// handler asks, leaves the party out.
pub(crate) struct Recorded(pub(crate) Arc<dyn Authentication>);

#[async_trait]
impl Authentication for Recorded {
    async fn authenticate(&self, presented: &Presentation) -> Result<Caller, AuthenticationError> {
        let caller = self.0.authenticate(presented).await?;
        record_act(caller.act());
        Ok(caller)
    }

    async fn authenticate_workload(&self, id: &SpiffeId) -> Result<Caller, AuthenticationError> {
        // A workload calls for itself: its certificate names no party acting for it.
        self.0.authenticate_workload(id).await
    }
}

/// Records on the current request's span the party acting for its caller, the earlier actors and
/// the device and the run the token was obtained for (ADR 0101); a caller without an actor
/// records nothing, so that its request is recorded as before.
fn record_act(act: Option<&Act>) {
    let Some(act) = act else {
        return;
    };
    let span = Span::current();
    span.record("actor.issuer", act.actor().issuer());
    span.record("actor.subject", act.actor().subject());
    span.record("actor.chain", act.chain_text());
    if let Some(device) = act.device() {
        span.record("device", device);
    }
    if let Some(run) = act.run() {
        span.record("bot_run", run);
    }
}

/// Answers a scrape with the metrics in the Prometheus text format.
pub(crate) async fn scrape(State(scrape): State<Arc<dyn Scrape>>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        scrape.render(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::method_label;

    #[test]
    fn a_standard_method_is_its_own_label_and_any_other_is_other() {
        for name in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            let method = Method::from_bytes(name.as_bytes()).unwrap();
            assert_eq!(method_label(&method), name);
        }
        for name in ["BREW", "TRACE", "CONNECT", "x-1234"] {
            let method = Method::from_bytes(name.as_bytes()).unwrap();
            assert_eq!(method_label(&method), "other", "{name}");
        }
    }
}
