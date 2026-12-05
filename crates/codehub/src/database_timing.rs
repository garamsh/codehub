//! Statement and acquire timing (ADR 0063): sqlx reports each statement it ran and each connection
//! it lent as an event, and this records their durations. The same events reach the trace export,
//! where they sit in the span of the request that caused them.

use std::fmt;

use app::observability::{DB_CONNECTION_ACQUIRE, DB_STATEMENT};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Context, Layer};

const STATEMENT: &str = "sqlx::query";
const ACQUIRE: &str = "sqlx::pool::acquire";

/// The longest statement label, in characters.
const LABEL_LENGTH: usize = 80;

/// The events timing needs, which sqlx emits at DEBUG.
pub(crate) fn targets() -> Targets {
    Targets::new()
        .with_target(STATEMENT, LevelFilter::DEBUG)
        .with_target(ACQUIRE, LevelFilter::DEBUG)
}

/// Records the durations the database events carry.
pub(crate) struct Timing;

#[derive(Default)]
struct Fields {
    summary: String,
    statement: String,
    elapsed: Option<f64>,
    acquired_after: Option<f64>,
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        match field.name() {
            "elapsed_secs" => self.elapsed = Some(value),
            "acquired_after_secs" => self.acquired_after = Some(value),
            _ => {}
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => value.clone_into(&mut self.summary),
            "db.statement" => value.clone_into(&mut self.statement),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}
}

/// The label of a statement: its text on one line, without a leading comment, cut to
/// [`LABEL_LENGTH`]. A leading comment can differ every time it is sent (a swap's tag), and the
/// text of a statement holds no bound value, so the labels are as few as the statements written.
fn label(sql: &str) -> String {
    let sql = sql.trim_start();
    let sql = sql
        .strip_prefix("/*")
        .and_then(|rest| rest.split_once("*/"))
        .map_or(sql, |(_, rest)| rest);
    let words: Vec<&str> = sql.split_whitespace().collect();
    words.join(" ").chars().take(LABEL_LENGTH).collect()
}

impl<S: Subscriber> Layer<S> for Timing {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        match (event.metadata().target(), fields) {
            (
                STATEMENT,
                Fields {
                    summary,
                    statement,
                    elapsed: Some(seconds),
                    ..
                },
            ) => {
                // The full text is given only where the summary cut it short.
                let sql = if statement.is_empty() {
                    summary
                } else {
                    statement
                };
                metrics::histogram!(DB_STATEMENT, "statement" => label(&sql)).record(seconds);
            }
            (
                ACQUIRE,
                Fields {
                    acquired_after: Some(seconds),
                    ..
                },
            ) => metrics::histogram!(DB_CONNECTION_ACQUIRE).record(seconds),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    #[test]
    fn labels_a_statement_by_its_text_without_a_leading_comment() {
        assert_eq!(
            label("\n\n/*swap 1-2-3*/ update refs\n    set target = $3\n"),
            "update refs set target = $3"
        );
        assert_eq!(label(&"a".repeat(200)).len(), LABEL_LENGTH);
    }

    #[test]
    fn records_the_durations_the_events_carry() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let subscriber = tracing_subscriber::registry().with(Timing.with_filter(targets()));

        metrics::with_local_recorder(&recorder, || {
            tracing::subscriber::with_default(subscriber, || {
                tracing::debug!(
                    target: STATEMENT,
                    summary = "select 1",
                    db.statement = "",
                    elapsed_secs = 0.5_f64,
                );
                tracing::debug!(target: ACQUIRE, acquired_after_secs = 0.25_f64);
            });
        });

        let recorded: Vec<(String, DebugValue)> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| (key.key().name().to_owned(), value))
            .collect();
        for (name, seconds) in [(DB_STATEMENT, 0.5), (DB_CONNECTION_ACQUIRE, 0.25)] {
            assert!(
                recorded.contains(&(name.to_owned(), DebugValue::Histogram(vec![seconds.into()]))),
                "{recorded:?}"
            );
        }
    }
}
