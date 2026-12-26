//! What a Pod's status says of the environment it runs: still coming up, running, unable to
//! start, or ended, and how.

use runner::driver::{End, Ended};
use serde_json::Value;

use crate::objects::CONTAINER;

/// A container's waiting reasons that mean its program will not start without a change to the
/// environment: its image's name is not one, or the container cannot be made. `ErrImagePull` and
/// `ImagePullBackOff` are not among them: a registry may fail for a while, the kubelet tries
/// again, and the runner's start timeout decides.
const START_FAILURES: [&str; 4] = [
    "InvalidImageName",
    "ErrImageNeverPull",
    "CreateContainerConfigError",
    "CreateContainerError",
];

/// The termination reasons that say no more than the exit code does.
const PLAIN_ENDS: [&str; 2] = ["Completed", "Error"];

/// What a Pod's status says.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Seen {
    /// Its program has not started yet: the Pod waits for a place, its image or its volumes.
    Waiting,
    /// Its program runs.
    Running,
    /// Its program will not start, for this reason.
    Failed(String),
    /// It has ended, so.
    Ended(Ended),
}

fn text<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .and_then(Value::as_str)
}

/// `reason: message`, or the one of the two there is, each without the spaces around it.
fn explained(reason: Option<&str>, message: Option<&str>) -> Option<String> {
    match (
        reason.map(str::trim).filter(|r| !r.is_empty()),
        message.map(str::trim).filter(|m| !m.is_empty()),
    ) {
        (Some(reason), Some(message)) => Some(format!("{reason}: {message}")),
        (Some(text), None) | (None, Some(text)) => Some(text.to_owned()),
        (None, None) => None,
    }
}

/// What `pod`'s status says of its program.
#[must_use]
pub fn seen(pod: &Value) -> Seen {
    let status = pod.get("status").unwrap_or(&Value::Null);
    let phase = text(status, &["phase"]).unwrap_or("Pending");
    let container = status
        .get("containerStatuses")
        .and_then(Value::as_array)
        .and_then(|statuses| {
            statuses
                .iter()
                .find(|status| text(status, &["name"]) == Some(CONTAINER))
        });
    let state = container.and_then(|container| container.get("state"));
    let terminated = state.and_then(|state| state.get("terminated"));
    // A reason the Pod itself gives, such as `DeadlineExceeded` or `Evicted` (an empty directory
    // past its size limit among its causes), explains its end better than the container's.
    let pod_reason = explained(text(status, &["reason"]), text(status, &["message"]));
    if let Some(terminated) = terminated {
        let code = terminated
            .get("exitCode")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok());
        let reason = pod_reason.or_else(|| {
            text(terminated, &["reason"])
                .filter(|reason| !PLAIN_ENDS.contains(reason))
                .map(str::to_owned)
        });
        return Seen::Ended(Ended {
            end: code.map_or(End::Terminated, End::Exited),
            reason,
            log: text(terminated, &["message"])
                .unwrap_or_default()
                .to_owned(),
        });
    }
    if matches!(phase, "Succeeded" | "Failed") {
        return Seen::Ended(Ended {
            end: End::Terminated,
            reason: pod_reason.or_else(|| Some(format!("the Pod {phase}"))),
            log: String::new(),
        });
    }
    if state.is_some_and(|state| state.get("running").is_some()) {
        return Seen::Running;
    }
    let waiting = state.and_then(|state| state.get("waiting"));
    if let Some(reason) = waiting
        .and_then(|waiting| text(waiting, &["reason"]))
        .filter(|reason| START_FAILURES.contains(reason))
    {
        let message = waiting.and_then(|waiting| text(waiting, &["message"]));
        return Seen::Failed(explained(Some(reason), message).unwrap_or_default());
    }
    Seen::Waiting
}

#[cfg(test)]
mod tests;
