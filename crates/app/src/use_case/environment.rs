//! What a use case that runs in the background takes from the process.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// A way to wait: a future that completes after the time given.
pub type Pause = fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;

/// The time, a way to wait, and where log lines go.
pub trait BackgroundEnvironment {
    /// Seconds since 1970-01-01T00:00:00Z.
    fn now(&self) -> i64;

    /// The time since a fixed moment, which no change of the clock moves back or forward.
    fn monotonic(&self) -> Duration;

    /// Completes after `duration`.
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;

    /// Writes one line to the log.
    fn log(&self, line: &str);
}
