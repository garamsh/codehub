//! The OTLP trace export the binaries install (ADR 0056, ADR 0063): a tracer provider whose spans
//! go, over HTTP, to the collector the standard `OTEL_*` environment variables name.

use std::fmt;

use opentelemetry::KeyValue;
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig};
use opentelemetry_sdk::resource::Resource;
use opentelemetry_sdk::trace::SdkTracerProvider;

/// Why the export could not be set up.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The value of the first of `names` the environment gives a non-empty value.
fn named(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// Whether the environment names an OTLP endpoint to export traces to.
#[must_use]
pub fn endpoint_named() -> bool {
    named(&[
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ])
    .is_some()
}

/// The protocol `name` asks for; `http/protobuf` where it names none.
fn protocol(name: Option<&str>) -> Result<Protocol, Error> {
    match name {
        None | Some("http/protobuf") => Ok(Protocol::HttpBinary),
        Some("http/json") => Ok(Protocol::HttpJson),
        Some(other) => Err(Error(format!(
            "the OTLP protocol {other:?} is not supported; use http/protobuf or http/json"
        ))),
    }
}

/// Builds the span exporter on a thread of its own: its blocking HTTP client may not be built on
/// a runtime's thread.
fn exporter() -> Result<SpanExporter, Error> {
    let protocol = protocol(
        named(&[
            "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
            "OTEL_EXPORTER_OTLP_PROTOCOL",
        ])
        .as_deref(),
    )?;
    std::thread::spawn(move || {
        SpanExporter::builder()
            .with_http()
            .with_protocol(protocol)
            .build()
            .map_err(|error| Error(format!("building the trace exporter: {error}")))
    })
    .join()
    .map_err(|_| Error("building the trace exporter panicked".to_owned()))?
}

/// A tracer provider for the service `OTEL_SERVICE_NAME` names, `service` where it names none,
/// with `attributes` on its resource. It exports where [`endpoint_named`]; elsewhere its spans
/// carry trace ids and go nowhere.
///
/// # Errors
///
/// An [`Error`] where the environment names an unsupported protocol or the exporter cannot be
/// built.
pub fn provider(service: &str, attributes: Vec<KeyValue>) -> Result<SdkTracerProvider, Error> {
    let service = named(&["OTEL_SERVICE_NAME"]).unwrap_or_else(|| service.to_owned());
    let resource = Resource::builder()
        .with_service_name(service)
        .with_attributes(attributes)
        .build();
    let mut provider = SdkTracerProvider::builder().with_resource(resource);
    if endpoint_named() {
        provider = provider.with_batch_exporter(exporter()?);
    }
    Ok(provider.build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_http_and_refuses_another_protocol() {
        assert!(matches!(protocol(None), Ok(Protocol::HttpBinary)));
        assert!(matches!(
            protocol(Some("http/json")),
            Ok(Protocol::HttpJson)
        ));
        assert!(protocol(Some("grpc")).is_err());
    }
}
