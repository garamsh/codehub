use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::*;

static NEXT: AtomicU64 = AtomicU64::new(1);

type Seen = Arc<Mutex<Vec<(u64, Value)>>>;

/// A server that never answers the heartbeat of job 7, answers a claim with `claim` (no job
/// where `None`), and answers the heartbeat of job 1 with a stop for time, of job 2 with a stop
/// for cancellation, of job 3 with a continue, of job 4 with ended and of any other job with a
/// 404; that releases job 4 and no other, and holds job 2 of those it is asked about; and that
/// keeps the bodies of the results it is sent. Returns its URL.
async fn server(seen: Seen, claim: Option<Value>) -> String {
    let app = Router::new()
        .route(
            "/v1/runner/jobs/claim",
            post(move || async move {
                claim.map_or_else(
                    || StatusCode::NO_CONTENT.into_response(),
                    |job| Json(job).into_response(),
                )
            }),
        )
        .route(
            "/v1/runner/jobs/{id}/heartbeat",
            post(|Path(id): Path<u64>| async move {
                match id {
                    1 => (
                        StatusCode::OK,
                        Json(json!({"action": "stop", "reason": "timed_out"})),
                    ),
                    2 => (
                        StatusCode::OK,
                        Json(json!({"action": "stop", "reason": "cancelled"})),
                    ),
                    3 => (StatusCode::OK, Json(json!({"action": "continue"}))),
                    4 => (StatusCode::OK, Json(json!({"action": "ended"}))),
                    7 => std::future::pending().await,
                    _ => (StatusCode::NOT_FOUND, Json(Value::Null)),
                }
            }),
        )
        .route(
            "/v1/runner/jobs/{id}/release",
            post(|Path(id): Path<u64>| async move {
                if id == 4 {
                    StatusCode::NO_CONTENT
                } else {
                    StatusCode::NOT_FOUND
                }
            }),
        )
        .route(
            "/v1/runner/jobs/held",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body, json!({"jobs": [1, 2]}));
                Json(json!({"held": [2]}))
            }),
        )
        .route(
            "/v1/runner/jobs/{id}/result",
            post(
                |State(seen): State<Seen>, Path(id): Path<u64>, Json(body): Json<Value>| async move {
                    seen.lock().unwrap().push((id, body));
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

/// A source of the server, and the token file it reads, which the caller removes.
async fn source(seen: Seen) -> (HttpJobSource, PathBuf) {
    source_claiming(seen, None).await
}

async fn source_claiming(seen: Seen, claim: Option<Value>) -> (HttpJobSource, PathBuf) {
    let url = server(seen, claim).await;
    let file = std::env::temp_dir().join(format!(
        "codehub-runner-http-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&file, "token\n").unwrap();
    (
        HttpJobSource::new(
            reqwest::Client::new(),
            &url,
            TokenSource::File(file.clone()),
        ),
        file,
    )
}

#[tokio::test]
async fn a_heartbeat_answer_is_read_by_its_reason() {
    let (source, file) = source(Seen::default()).await;
    assert!(matches!(
        source.heartbeat(JobId::new(1)).await,
        Ok(Heartbeat::Stop(StopReason::TimedOut))
    ));
    assert!(matches!(
        source.heartbeat(JobId::new(2)).await,
        Ok(Heartbeat::Stop(StopReason::Cancelled))
    ));
    assert!(matches!(
        source.heartbeat(JobId::new(3)).await,
        Ok(Heartbeat::Continue)
    ));
    assert!(matches!(
        source.heartbeat(JobId::new(4)).await,
        Ok(Heartbeat::Ended)
    ));
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_job_is_released_and_which_are_held_is_asked_over_the_runner_api() {
    let (source, file) = source(Seen::default()).await;
    assert_eq!(source.release(JobId::new(4)).await, Ok(()));
    assert_eq!(
        source.release(JobId::new(5)).await,
        Err(SourceError::NotHeld)
    );
    assert_eq!(
        source.held(&[JobId::new(1), JobId::new(2)]).await,
        Ok(vec![JobId::new(2)])
    );
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_job_the_server_does_not_hold_is_not_held() {
    let (source, file) = source(Seen::default()).await;
    assert!(matches!(
        source.heartbeat(JobId::new(9)).await,
        Err(SourceError::NotHeld)
    ));
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn no_content_is_no_job() {
    let (source, file) = source(Seen::default()).await;
    assert!(matches!(source.claim().await, Ok(None)));
    std::fs::remove_file(file).unwrap();
}

fn check_job(id: u64) -> Job {
    Job {
        id: JobId::new(id),
        token: "job-token".into(),
        heartbeat_interval: Duration::from_secs(5),
        timeout: Duration::from_secs(600),
        organisation: "acme".into(),
        repository: 3,
        kind: JobKind::Check {
            check: "unit".into(),
            changeset: "sha256:01".into(),
        },
    }
}

fn run_job(id: u64) -> Job {
    Job {
        kind: JobKind::Run {
            draft: "feature".into(),
        },
        ..check_job(id)
    }
}

#[tokio::test]
async fn a_check_report_carries_its_status_and_output_and_no_file() {
    let seen = Seen::default();
    let (source, file) = source(seen.clone()).await;
    let failed = Report {
        status: Status::Failed,
        output: "broken".into(),
    };
    source.report(&check_job(5), &failed).await.unwrap();
    let timed_out = Report {
        status: Status::TimedOut,
        output: String::new(),
    };
    source.report(&check_job(6), &timed_out).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            (
                5,
                json!({"status": "failed", "output_tail": "broken", "outputs": [], "caches": []})
            ),
            (
                6,
                json!({"status": "timed_out", "output_tail": "", "outputs": [], "caches": []})
            ),
        ]
    );
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_run_report_names_its_outcome_with_null_streams_and_no_object() {
    let seen = Seen::default();
    let (source, file) = source(seen.clone()).await;
    for (status, name) in [
        (Status::Failed, "executor_failed"),
        (Status::TimedOut, "timed_out"),
        (Status::Cancelled, "cancelled"),
    ] {
        let report = Report {
            status,
            output: "why".into(),
        };
        source.report(&run_job(5), &report).await.unwrap();
        let body = seen.lock().unwrap().pop().unwrap().1;
        assert_eq!(
            body,
            json!({
                "outcome": name, "exit_code": null, "stdout": null, "stderr": null,
                "objects": {"downloaded": 0, "from_cache": 0},
                "outputs": [], "caches": [], "changes": [], "refused": [],
            })
        );
    }
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_heartbeat_the_server_does_not_answer_ends_at_the_call_timeout() {
    let (source, file) = source(Seen::default()).await;
    let source = source.with_call_timeout(Duration::from_millis(200));
    let answer = tokio::time::timeout(Duration::from_secs(10), source.heartbeat(JobId::new(7)))
        .await
        .expect("the heartbeat outlived the call timeout");
    assert!(matches!(answer, Err(SourceError::Transport(_))));
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_claim_that_names_a_draft_is_a_run_with_its_token() {
    let wire = json!({
        "id": 11, "organisation": "acme", "repository_id": 3, "draft": "feature",
        "command": "make", "timeout": 600, "add": [], "outputs": [],
        "env": {"CODEHUB_DRAFT": "feature"}, "heartbeat_interval": 10,
        "files": [], "caches": [], "token": "run-token",
    });
    let (source, file) = source_claiming(Seen::default(), Some(wire)).await;
    let job = source.claim().await.unwrap().unwrap();
    assert_eq!(job.id, JobId::new(11));
    assert_eq!(job.token, "run-token");
    assert_eq!(job.heartbeat_interval, Duration::from_secs(10));
    assert_eq!(job.timeout, Duration::from_secs(600));
    assert_eq!(
        job.kind,
        JobKind::Run {
            draft: "feature".into()
        }
    );
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_claim_that_names_a_check_is_a_check_job_with_its_token() {
    let wire = json!({
        "id": 2, "organisation": "acme", "repository_id": 3,
        "changeset": format!("sha256:{}", "cd".repeat(32)),
        "check": {"id": "unit", "folder": "", "command": "true", "timeout": 300, "outputs": [], "caches": []},
        "heartbeat_interval": 10, "files": [], "token": "check-token",
    });
    let (source, file) = source_claiming(Seen::default(), Some(wire)).await;
    let job = source.claim().await.unwrap().unwrap();
    assert_eq!(job.token, "check-token");
    assert_eq!(job.timeout, Duration::from_secs(300));
    assert_eq!(
        job.kind,
        JobKind::Check {
            check: "unit".into(),
            changeset: format!("sha256:{}", "cd".repeat(32)),
        }
    );
    std::fs::remove_file(file).unwrap();
}

#[tokio::test]
async fn a_claim_states_the_executor_and_without_one_sends_no_body() {
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&bodies);
    let app = Router::new().route(
        "/v1/runner/jobs/claim",
        post(move |body: axum::body::Bytes| async move {
            seen.lock()
                .unwrap()
                .push(String::from_utf8(body.to_vec()).unwrap());
            StatusCode::NO_CONTENT
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let file = std::env::temp_dir().join(format!(
        "codehub-runner-http-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&file, "token\n").unwrap();
    let make = || {
        HttpJobSource::new(
            reqwest::Client::new(),
            &url,
            TokenSource::File(file.clone()),
        )
    };
    make().claim().await.unwrap();
    make()
        .with_executor(ExecutorKind::Host, Isolation::None)
        .claim()
        .await
        .unwrap();
    make()
        .with_executor(ExecutorKind::Host, Isolation::Vm)
        .with_instance("runner-1".to_owned())
        .claim()
        .await
        .unwrap();
    make()
        .with_executor(ExecutorKind::Kubernetes, Isolation::Container)
        .claim()
        .await
        .unwrap();
    assert_eq!(
        *bodies.lock().unwrap(),
        [
            "",
            r#"{"executor":"host","isolation":"none"}"#,
            r#"{"executor":"host","isolation":"vm","instance":"runner-1"}"#,
            r#"{"executor":"kubernetes","isolation":"container"}"#
        ]
    );
    std::fs::remove_file(file).unwrap();
}

// The wire structs against the schemas of the codehub API document of `api-spec`.

fn document() -> Value {
    serde_json::from_str(api_spec::OPENAPI).unwrap()
}

fn resolve<'a>(document: &'a Value, schema: &'a Value) -> &'a Value {
    match schema["$ref"].as_str() {
        Some(reference) => resolve(
            document,
            document.pointer(reference.trim_start_matches('#')).unwrap(),
        ),
        None => schema,
    }
}

/// An instance of `schema` that carries every property it names.
fn instance(document: &Value, schema: &Value) -> Value {
    let schema = resolve(document, schema);
    if let Some(variants) = schema["oneOf"].as_array() {
        let first = variants.iter().find(|v| v["type"] != "null").unwrap();
        return instance(document, first);
    }
    if let Some(values) = schema["enum"].as_array() {
        return values[0].clone();
    }
    let kind = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().find(|k| *k != "null").unwrap().clone(),
        kind @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Object(_)) => kind.clone(),
    };
    match kind.as_str().unwrap() {
        "string" if schema["pattern"].is_string() => json!(format!("sha256:{}", "0".repeat(64))),
        "string" => json!("x"),
        "integer" => json!(1),
        "boolean" => json!(true),
        "array" => json!([instance(document, &schema["items"])]),
        "object" if schema["properties"].is_object() => Value::Object(
            schema["properties"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, property)| (name.clone(), instance(document, property)))
                .collect(),
        ),
        "object" => json!({"CODEHUB_DRAFT": "x"}),
        other => panic!("{other}"),
    }
}

/// Whether `value` fits `schema`: no property beyond the schema's, every required one present.
fn conforms(document: &Value, value: &Value, schema: &Value) -> Result<(), String> {
    let schema = resolve(document, schema);
    if let Some(variants) = schema["oneOf"].as_array() {
        return variants
            .iter()
            .any(|variant| conforms(document, value, variant).is_ok())
            .then_some(())
            .ok_or_else(|| format!("{value} fits none of {variants:?}"));
    }
    if let Some(values) = schema["enum"].as_array() {
        return values
            .contains(value)
            .then_some(())
            .ok_or_else(|| format!("{value} is not one of {values:?}"));
    }
    let kinds: Vec<&str> = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
        Value::String(kind) => vec![kind],
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => Vec::new(),
    };
    let fits = |kind: &str| match kind {
        "null" => value.is_null(),
        "string" => value.is_string(),
        "integer" => value.is_u64() || value.is_i64(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    };
    if !kinds.iter().any(|kind| fits(kind)) {
        return Err(format!("{value} is none of {kinds:?}"));
    }
    if let (Some(items), Some(values)) = (schema.get("items"), value.as_array()) {
        for item in values {
            conforms(document, item, items)?;
        }
    }
    if let (Some(properties), Some(object)) = (schema["properties"].as_object(), value.as_object())
    {
        for name in object.keys() {
            if !properties.contains_key(name) {
                return Err(format!("{name} is not a property"));
            }
        }
        for required in schema["required"].as_array().into_iter().flatten() {
            let name = required.as_str().unwrap();
            if !object.contains_key(name) {
                return Err(format!("{name} is required"));
            }
        }
        for (name, property) in properties {
            if let Some(member) = object.get(name) {
                conforms(document, member, property)?;
            }
        }
    }
    Ok(())
}

fn assert_conforms(value: &impl Serialize, schema: &str) {
    let document = document();
    let schema = &document["components"]["schemas"][schema];
    let value = serde_json::to_value(value).unwrap();
    conforms(&document, &value, schema).unwrap_or_else(|why| panic!("{why} in {value}"));
}

#[test]
fn the_conformance_check_refuses_what_a_schema_does_not_name() {
    let document = document();
    let schema = &document["components"]["schemas"]["ObjectCounts"];
    assert!(
        conforms(
            &document,
            &json!({"downloaded": 1, "from_cache": 2}),
            schema
        )
        .is_ok()
    );
    assert!(conforms(&document, &json!({"downloaded": 1, "cached": 2}), schema).is_err());
    assert!(conforms(&document, &json!({"downloaded": 1}), schema).is_err());
}

#[test]
fn a_claim_is_read_as_the_schema_variant_it_matches() {
    let document = document();
    let schemas = &document["components"]["schemas"];
    let answer = &document["paths"]["/v1/runner/jobs/claim"]["post"]["responses"]["200"]["content"]
        ["application/json"]["schema"]["oneOf"];
    assert_eq!(
        *answer,
        json!([{"$ref": "#/components/schemas/Job"}, {"$ref": "#/components/schemas/RunJob"}])
    );
    let run: WireClaim = serde_json::from_value(instance(&document, &schemas["RunJob"])).unwrap();
    let check: WireClaim = serde_json::from_value(instance(&document, &schemas["Job"])).unwrap();
    assert!(matches!(run, WireClaim::Run(_)));
    assert!(matches!(check, WireClaim::Check(_)));
}

#[test]
fn the_heartbeat_answers_are_those_the_schema_lists() {
    let document = document();
    let variants = document["components"]["schemas"]["Heartbeat"]["oneOf"]
        .as_array()
        .unwrap();
    let mut answers = Vec::new();
    for variant in variants {
        let mut answer = json!({"action": variant["properties"]["action"]["const"]});
        if let Some(reasons) = variant["properties"]["reason"]["enum"].as_array() {
            for reason in reasons {
                answer["reason"] = reason.clone();
                answers.push(answer.clone());
            }
        } else {
            answers.push(answer);
        }
    }
    assert_eq!(answers.len(), 4);
    for answer in answers {
        serde_json::from_value::<WireHeartbeat>(answer.clone())
            .unwrap_or_else(|error| panic!("{answer}: {error}"));
    }
}

#[test]
fn a_claim_request_names_an_executor_the_schema_lists() {
    let document = document();
    let schema = &document["paths"]["/v1/runner/jobs/claim"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    for (executor, isolation) in [("host", "none"), ("kubernetes", "container")] {
        let request = WireClaimRequest {
            executor,
            isolation,
            instance: Some("runner-1".to_owned()),
        };
        let body = serde_json::to_value(request).unwrap();
        conforms(&document, &body, schema).unwrap();
    }
}

#[test]
fn a_run_report_fits_its_schema_in_every_outcome() {
    for status in [Status::Failed, Status::TimedOut, Status::Cancelled] {
        assert_conforms(
            &WireRunReport {
                outcome: outcome_name(status),
                exit_code: None,
                stdout: None,
                stderr: None,
                objects: WireObjects {
                    downloaded: 0,
                    from_cache: 0,
                },
                outputs: [],
                caches: [],
                changes: [],
                refused: [],
            },
            "RunReport",
        );
    }
}

#[test]
fn a_check_result_fits_its_schema_in_every_status() {
    for status in [Status::Failed, Status::TimedOut, Status::Cancelled] {
        assert_conforms(
            &WireResult {
                status: status_name(status),
                output_tail: "tail",
                outputs: [],
                caches: [],
            },
            "JobResult",
        );
    }
}
