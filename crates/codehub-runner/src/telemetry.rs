//! The runner's own spans (ADR 0063), exported where the environment names an OTLP endpoint.

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The installed export, whose spans are flushed by [`Telemetry::shutdown`].
pub(crate) struct Telemetry(SdkTracerProvider);

impl Telemetry {
    /// Installs the subscriber that exports spans, where the environment names an endpoint.
    /// Elsewhere nothing is installed and a span costs nothing.
    pub(crate) fn install() -> Result<Option<Self>, String> {
        if !otlp_export::endpoint_named() {
            return Ok(None);
        }
        let provider = otlp_export::provider("codehub-runner", Vec::new())
            .map_err(|error| error.to_string())?;
        tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("codehub-runner")))
            .try_init()
            .map_err(|error| format!("installing the subscriber: {error}"))?;
        Ok(Some(Self(provider)))
    }

    /// Flushes the spans not yet exported and stops the exporter.
    pub(crate) async fn shutdown(self) {
        let provider = self.0;
        let stopped = tokio::task::spawn_blocking(move || provider.shutdown()).await;
        if !matches!(stopped, Ok(Ok(()))) {
            eprintln!("the trace exporter did not shut down cleanly");
        }
    }
}
