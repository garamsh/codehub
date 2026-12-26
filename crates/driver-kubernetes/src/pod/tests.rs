//! Tests of what a Pod's status says of its program.

use serde_json::json;

use super::*;

fn with_state(phase: &str, state: Value) -> Value {
    json!({"status": {"phase": phase, "containerStatuses": [{"name": CONTAINER, "state": state}]}})
}

#[test]
fn a_pod_with_no_status_or_waiting_for_a_place_is_waiting() {
    assert_eq!(seen(&json!({})), Seen::Waiting);
    let unschedulable = json!({"status": {"phase": "Pending", "conditions": [
        {"type": "PodScheduled", "status": "False", "reason": "Unschedulable"}
    ]}});
    assert_eq!(seen(&unschedulable), Seen::Waiting);
    let pulling = with_state("Pending", json!({"waiting": {"reason": "ErrImagePull"}}));
    assert_eq!(seen(&pulling), Seen::Waiting, "the kubelet tries again");
}

#[test]
fn a_running_container_is_running() {
    let running = with_state("Running", json!({"running": {"startedAt": "now"}}));
    assert_eq!(seen(&running), Seen::Running);
}

#[test]
fn an_image_pull_backing_off_waits_for_the_start_timeout() {
    let backoff = with_state(
        "Pending",
        json!({"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}}),
    );
    assert_eq!(
        seen(&backoff),
        Seen::Waiting,
        "a registry may fail for a while"
    );
}

#[test]
fn an_image_name_that_is_not_one_fails_the_start_with_the_kubelets_reason() {
    let invalid = with_state(
        "Pending",
        json!({"waiting": {"reason": "InvalidImageName", "message": "couldn't parse image"}}),
    );
    assert_eq!(
        seen(&invalid),
        Seen::Failed("InvalidImageName: couldn't parse image".into())
    );
}

#[test]
fn a_terminated_container_ended_with_its_code_and_its_termination_message() {
    let ended = with_state(
        "Failed",
        json!({"terminated": {"exitCode": 3, "reason": "Error", "message": "the log"}}),
    );
    assert_eq!(
        seen(&ended),
        Seen::Ended(Ended {
            end: End::Exited(3),
            reason: None,
            log: "the log".into(),
        })
    );
}

#[test]
fn a_container_out_of_memory_ended_with_the_reason() {
    let oom = with_state(
        "Failed",
        json!({"terminated": {"exitCode": 137, "reason": "OOMKilled"}}),
    );
    assert_eq!(
        seen(&oom),
        Seen::Ended(Ended {
            end: End::Exited(137),
            reason: Some("OOMKilled".into()),
            log: String::new(),
        })
    );
}

#[test]
fn the_pods_own_reason_explains_its_end_before_the_containers() {
    let mut deadline = with_state(
        "Failed",
        json!({"terminated": {"exitCode": 137, "reason": "Error"}}),
    );
    deadline["status"]["reason"] = json!("DeadlineExceeded");
    deadline["status"]["message"] = json!("Pod was active too long");
    let Seen::Ended(ended) = seen(&deadline) else {
        panic!("it ended");
    };
    assert_eq!(
        ended.reason.as_deref(),
        Some("DeadlineExceeded: Pod was active too long")
    );
    let evicted = json!({"status": {"phase": "Failed", "reason": "Evicted"}});
    assert_eq!(
        seen(&evicted),
        Seen::Ended(Ended {
            end: End::Terminated,
            reason: Some("Evicted".into()),
            log: String::new(),
        })
    );
}

#[test]
fn a_pod_evicted_past_an_empty_directorys_size_limit_ended_with_the_kubelets_reason() {
    // What the kubelet leaves of a Pod it evicted, with no grace, for a volume past its limit.
    let mut evicted = with_state(
        "Failed",
        json!({"terminated": {"exitCode": 137, "reason": "Error"}}),
    );
    evicted["status"]["reason"] = json!("Evicted");
    evicted["status"]["message"] =
        json!("Usage of EmptyDir volume \"work\" exceeds the limit \"5Gi\". ");
    assert_eq!(
        seen(&evicted),
        Seen::Ended(Ended {
            end: End::Exited(137),
            reason: Some(
                "Evicted: Usage of EmptyDir volume \"work\" exceeds the limit \"5Gi\".".into()
            ),
            log: String::new(),
        })
    );
}
