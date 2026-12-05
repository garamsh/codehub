//! The `traceparent` header the runner sends with every call to the server (ADR 0056), so that the
//! server's spans for one job's calls share one trace.
//!
//! Where the runner exports spans (ADR 0063), the header names the span of the call. Elsewhere the
//! runner names a trace and only the server records it: a call for a job takes its trace id from
//! the job's identifier and a random value drawn once per runner process, so a job's heartbeats and
//! its result are one trace, and the same job number of two installations, or of two runner
//! processes, is not one trace. A call for no job, the claim, starts a trace of its own.

use std::sync::OnceLock;

use opentelemetry::trace::TraceContextExt;
use rustix::rand::{GetRandomFlags, getrandom};
use sha2::{Digest, Sha256};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;

fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0_u8; N];
    let mut filled = 0;
    while filled < N {
        let rest = bytes.get_mut(filled..)?;
        filled += getrandom(rest, GetRandomFlags::empty()).ok()?;
    }
    Some(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The job a runner path is for: `/v1/runner/jobs/<id>/...`, other than the claim.
fn job_of(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/v1/runner/jobs/")?.split('/').next()?;
    (!id.is_empty() && id != "claim").then_some(id)
}

/// The name of a call to `path`: the path with a job's id replaced, so that names are few.
pub(crate) fn route(path: &str) -> String {
    job_of(path).map_or_else(
        || path.to_owned(),
        |job| path.replacen(&format!("/jobs/{job}"), "/jobs/{id}", 1),
    )
}

/// The header value naming `span`, or `None` where no span export is installed.
pub(crate) fn of_span(span: &Span) -> Option<String> {
    let context = span.context();
    let context = context.span().span_context().clone();
    context.is_valid().then(|| {
        format!(
            "00-{}-{}-{:02x}",
            context.trace_id(),
            context.span_id(),
            context.trace_flags().to_u8()
        )
    })
}

/// The value drawn once for this process, or `None` where the system has no random bytes.
fn process_salt() -> Option<[u8; 16]> {
    static SALT: OnceLock<Option<[u8; 16]>> = OnceLock::new();
    *SALT.get_or_init(random::<16>)
}

/// The trace id of `job` under `salt`.
fn trace_of(salt: &[u8; 16], job: &str) -> Option<String> {
    let mut hash = Sha256::new();
    hash.update(salt);
    hash.update(job.as_bytes());
    Some(hex(hash.finalize().get(..16)?))
}

/// The header value for a call to `path`, or `None` where the system has no random bytes to make
/// one of; a call goes without it then.
pub(crate) fn for_path(path: &str) -> Option<String> {
    let trace = match job_of(path) {
        Some(job) => trace_of(&process_salt()?, job)?,
        None => hex(&random::<16>()?),
    };
    // The span id of the call: the server's span for it is a child of this id.
    let span = hex(&random::<8>()?);
    Some(format!("00-{trace}-{span}-01"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(header: &str) -> &str {
        header.split('-').nth(1).unwrap()
    }

    #[test]
    fn is_a_w3c_traceparent() {
        let header = for_path("/v1/runner/jobs/7/heartbeat").unwrap();
        let parts: Vec<&str> = header.split('-').collect();
        assert_eq!(parts.len(), 4, "{header}");
        assert_eq!(parts[0], "00");
        assert_eq!((parts[1].len(), parts[2].len(), parts[3]), (32, 16, "01"));
        assert!(
            header
                .bytes()
                .all(|byte| byte == b'-' || byte.is_ascii_hexdigit())
        );
    }

    #[test]
    fn one_jobs_calls_share_a_trace_and_each_has_a_span() {
        let heartbeat = for_path("/v1/runner/jobs/7/heartbeat").unwrap();
        let result = for_path("/v1/runner/jobs/7/result").unwrap();
        let other = for_path("/v1/runner/jobs/8/heartbeat").unwrap();
        assert_eq!(trace(&heartbeat), trace(&result));
        assert_ne!(trace(&heartbeat), trace(&other));
        assert_ne!(heartbeat, result);
    }

    #[test]
    fn the_same_job_number_under_another_process_is_another_trace() {
        let first = trace_of(&[1; 16], "7").unwrap();
        let second = trace_of(&[2; 16], "7").unwrap();
        assert_ne!(first, second);
        assert_eq!(first, trace_of(&[1; 16], "7").unwrap());
    }

    #[test]
    fn a_claim_starts_a_trace_of_its_own() {
        let first = for_path("/v1/runner/jobs/claim").unwrap();
        let second = for_path("/v1/runner/jobs/claim").unwrap();
        assert_ne!(trace(&first), trace(&second));
    }

    #[test]
    fn names_a_call_without_the_jobs_id() {
        assert_eq!(
            route("/v1/runner/jobs/7/heartbeat"),
            "/v1/runner/jobs/{id}/heartbeat"
        );
        assert_eq!(route("/v1/runner/jobs/claim"), "/v1/runner/jobs/claim");
    }

    #[test]
    fn names_the_exported_span_where_one_is() {
        use opentelemetry::trace::TracerProvider as _;
        use tracing_subscriber::layer::SubscriberExt;

        assert_eq!(of_span(&tracing::info_span!("call")), None);
        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
        tracing::subscriber::with_default(subscriber, || {
            let job = tracing::info_span!("job");
            let first = job
                .in_scope(|| of_span(&tracing::info_span!("call")))
                .unwrap();
            let second = job
                .in_scope(|| of_span(&tracing::info_span!("call")))
                .unwrap();
            let parts =
                |header: &str| -> Vec<String> { header.split('-').map(str::to_owned).collect() };
            // One trace, a span each.
            assert_eq!(parts(&first)[1], parts(&second)[1]);
            assert_ne!(parts(&first)[2], parts(&second)[2]);
        });
    }
}
