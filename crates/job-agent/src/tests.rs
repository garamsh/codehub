//! Tests of the job agent: it runs real commands against a stub of the job API and the object
//! store.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::job::Address;

use super::*;

/// What the stub answers and what it was sent.
#[derive(Default)]
struct Stub {
    description: Value,
    /// The status of every describe.
    describe_refused: Option<StatusCode>,
    /// How many reports are answered with 503 before one is taken.
    failing_reports: usize,
    /// How many acceptances are answered with 503 before one is taken.
    failing_accepts: usize,
    /// The bytes served as the one file.
    file: Vec<u8>,
    /// The job's secrets, as the job API answers them; none answers 404, as an older server does.
    secrets: Option<Value>,
    /// Whether the secrets route answers 503, as where the key that opens them cannot be reached.
    secrets_unavailable: bool,
    /// The addresses an upload is answered as held for, which get no grant.
    held: Vec<String>,
    /// Whether an acceptance answers every upload missing, as where no bytes arrived.
    unaccepting: bool,
    /// How long each acceptance and each report takes before it is answered.
    ending: Duration,
    /// The lifetime in seconds of each identity token issued; none answers 404, as an
    /// installation that issues none does.
    identity_lifetime: Option<u64>,
    /// The status the identity token route answers in place of a token.
    identity_status: Option<StatusCode>,
    /// Every identity token issued, with when.
    issued: Vec<(String, std::time::Instant)>,
    /// How many registrations of large files were answered; the first is answered missing every
    /// chunk, and each later one pending.
    registrations: usize,
    /// Every request: its method, path and body.
    seen: Vec<(Method, String, Vec<u8>)>,
}

/// A JWT of the shape the job API issues, distinct for each `serial`, whose `exp` is `lifetime`
/// seconds after its `iat`. Its signature is not one.
fn identity_token(serial: usize, lifetime: u64) -> String {
    use base64::Engine as _;
    let encode = |value: Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap())
    };
    let iat = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({
        "sub": "repo:acme/web@42:ref:main:check:unit",
        "iat": iat,
        "exp": iat + lifetime,
        "jti": serial,
    });
    format!(
        "{}.{}.c2lnbmF0dXJl",
        encode(json!({"alg": "RS256", "typ": "JWT"})),
        encode(claims)
    )
}

type Shared = Arc<Mutex<Stub>>;

async fn answer(
    State(stub): State<Shared>,
    method: Method,
    uri: Uri,
    body: axum::body::Bytes,
) -> (StatusCode, Vec<u8>) {
    let path = uri.path().to_owned();
    if method == Method::POST && (path.ends_with("/uploads/accept") || path.ends_with("/result")) {
        let ending = stub.lock().unwrap().ending;
        tokio::time::sleep(ending).await;
    }
    let mut stub = stub.lock().unwrap();
    stub.seen
        .push((method.clone(), path.clone(), body.to_vec()));
    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/job/7") => match stub.describe_refused {
            Some(status) => (status, Vec::new()),
            None => (
                StatusCode::OK,
                serde_json::to_vec(&stub.description).unwrap(),
            ),
        },
        ("GET", "/file") => (StatusCode::OK, stub.file.clone()),
        ("GET", "/v1/job/7/secrets") if stub.secrets_unavailable => {
            (StatusCode::SERVICE_UNAVAILABLE, Vec::new())
        }
        ("GET", "/v1/job/7/secrets") => match &stub.secrets {
            Some(secrets) => (StatusCode::OK, serde_json::to_vec(secrets).unwrap()),
            None => (StatusCode::NOT_FOUND, Vec::new()),
        },
        ("GET", "/v1/job/7/identity-token") => match (stub.identity_status, stub.identity_lifetime)
        {
            (Some(status), _) => (status, Vec::new()),
            (None, None) => (StatusCode::NOT_FOUND, Vec::new()),
            (None, Some(lifetime)) => {
                let token = identity_token(stub.issued.len(), lifetime);
                stub.issued.push((token.clone(), std::time::Instant::now()));
                (
                    StatusCode::OK,
                    serde_json::to_vec(&json!({"token": token})).unwrap(),
                )
            }
        },
        ("POST", "/v1/job/7/uploads") => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let files = request["files"].as_array().unwrap();
            // As the job API takes at most 1,000 contents in one request for grants.
            if files.len() > 1000 {
                return (StatusCode::BAD_REQUEST, Vec::new());
            }
            let (held, granted): (Vec<&Value>, Vec<&Value>) = files
                .iter()
                .partition(|file| stub.held.iter().any(|held| file["address"] == *held));
            let grants: Vec<Value> = granted
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    let url = format!("{}/stored", stub.description["base"].as_str().unwrap());
                    json!({
                        "address": file["address"],
                        "upload": format!("{index:032x}"),
                        "grant": grant(&url, "PUT"),
                    })
                })
                .collect();
            let held: Vec<&Value> = held.iter().map(|file| &file["address"]).collect();
            let body = serde_json::to_vec(&json!({ "grants": grants, "held": held })).unwrap();
            (StatusCode::OK, body)
        }
        ("POST", "/v1/job/7/uploads/accept") => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let uploads = request["uploads"].clone();
            if stub.failing_accepts > 0 {
                stub.failing_accepts -= 1;
                return (StatusCode::SERVICE_UNAVAILABLE, Vec::new());
            }
            let answer = if stub.unaccepting {
                json!({"accepted": [], "missing": uploads})
            } else {
                json!({"accepted": uploads, "missing": []})
            };
            (StatusCode::OK, serde_json::to_vec(&answer).unwrap())
        }
        ("POST", "/v1/job/7/uploads/files") => {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let chunks: Vec<Value> = request["chunks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|chunk| chunk["address"].clone())
                .collect();
            let answer = if stub.registrations == 0 {
                json!({"id": "0".repeat(32), "state": "missing", "missing": chunks})
            } else {
                json!({"id": "0".repeat(32), "state": "pending", "missing": []})
            };
            stub.registrations += 1;
            (StatusCode::OK, serde_json::to_vec(&answer).unwrap())
        }
        ("GET", file) if file.starts_with("/v1/job/7/uploads/files/") => {
            let answer = json!({"id": "0".repeat(32), "state": "accepted", "missing": []});
            (StatusCode::OK, serde_json::to_vec(&answer).unwrap())
        }
        ("PUT", "/stored") => (StatusCode::OK, Vec::new()),
        ("POST", "/v1/job/7/result") => {
            if stub.failing_reports > 0 {
                stub.failing_reports -= 1;
                (StatusCode::SERVICE_UNAVAILABLE, Vec::new())
            } else {
                (StatusCode::NO_CONTENT, Vec::new())
            }
        }
        _ => (StatusCode::NOT_FOUND, Vec::new()),
    }
}

/// A directory of this test's own, emptied first: an earlier process with the same id may have
/// left one, and its object cache would answer what this test means to download.
fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("job-agent-{name}-{}", std::process::id()));
    if path.exists() {
        std::fs::remove_dir_all(&path).unwrap();
    }
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn address_of(bytes: &[u8]) -> String {
    Address::new(sha2::Sha256::digest(bytes).into()).to_string()
}

fn grant(url: &str, method: &str) -> Value {
    json!({"url": url, "method": method, "headers": [], "expires_at": 4_102_444_800_u64})
}

/// The description of check job 7 that runs `command` with one file `input`.
fn description(base: &str, command: &str, input: &[u8]) -> Value {
    json!({
        "base": base,
        "kind": "check",
        "id": 7,
        "command": command,
        "timeout": 60,
        "env": {
            "CODEHUB_ORGANISATION": "acme",
            "CODEHUB_REPOSITORY": "42",
            "CODEHUB_CHANGESET": address_of(b"changeset"),
            "CODEHUB_CHECK": "unit",
            "CODEHUB_FOLDER": "",
        },
        "outputs": ["out"],
        "caches": [],
        "files": [{
            "path": "input",
            "address": address_of(input),
            "executable": false,
            "size": input.len(),
            "download": grant(&format!("{base}/file"), "GET"),
        }],
    })
}

/// A stub that describes a job running `command`, and the settings that reach it.
async fn serve(name: &str, command: &str) -> (Shared, Settings, PathBuf) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stub: Shared = Arc::new(Mutex::new(Stub {
        description: description(&base, command, b"input bytes"),
        file: b"input bytes".to_vec(),
        ..Stub::default()
    }));
    // A chunk of a large file is up to 8 MiB, above axum's default limit.
    let app = Router::new()
        .fallback(answer)
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = scratch(name);
    std::fs::write(directory.join("token"), "job-token\n").unwrap();
    let settings = settings(&directory, Some(base));
    (stub, settings, directory)
}

fn settings(directory: &Path, server: Option<String>) -> Settings {
    Settings {
        server,
        job: Some("7".to_owned()),
        token_file: Some(directory.join("token")),
        token: None,
        cache_dir: Some(directory.join("cache")),
        cache_size: None,
        work_dir: directory.to_owned(),
    }
}

/// Runs the agent with no stop asked.
async fn agent(settings: &Settings, retry: Retry) -> Result<u8, String> {
    let (_signal, stop) = Stop::channel();
    super::agent(settings, retry, stop).await
}

const QUICK: Retry = Retry {
    window: Duration::from_secs(5),
    pause: Duration::from_millis(10),
};

fn requests(stub: &Shared, method: &str, path: &str) -> Vec<Vec<u8>> {
    stub.lock()
        .unwrap()
        .seen
        .iter()
        .filter(|(seen, at, _)| seen.as_str() == method && at == path)
        .map(|(_, _, body)| body.clone())
        .collect()
}

fn reported(stub: &Shared) -> Value {
    let reports = requests(stub, "POST", "/v1/job/7/result");
    serde_json::from_slice(reports.last().unwrap()).unwrap()
}

#[tokio::test]
async fn the_command_runs_its_outputs_are_uploaded_and_its_end_is_reported() {
    let (stub, settings, directory) =
        serve("runs", "mkdir out; cp input out/copy; echo done").await;
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(requests(&stub, "PUT", "/stored"), [b"input bytes".to_vec()]);
    // The upload is accepted before the report names it (ADR 0113).
    let accepted = requests(&stub, "POST", "/v1/job/7/uploads/accept");
    assert_eq!(accepted.len(), 1);
    let accepted: Value = serde_json::from_slice(&accepted[0]).unwrap();
    assert_eq!(accepted, json!({"uploads": [format!("{:032x}", 0)]}));
    let paths: Vec<String> = stub
        .lock()
        .unwrap()
        .seen
        .iter()
        .map(|(_, path, _)| path.clone())
        .filter(|path| path.contains("/uploads/accept") || path.ends_with("/result"))
        .collect();
    assert_eq!(paths, ["/v1/job/7/uploads/accept", "/v1/job/7/result"]);
    let report = reported(&stub);
    assert_eq!(report["end"], json!({"kind": "exited", "code": 0}));
    assert_eq!(
        report["outputs"],
        json!([{"path": "out/copy", "address": address_of(b"input bytes"), "executable": false, "chunked": false}])
    );
    assert_eq!(report["output_tail"], "done\n");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_check_job_passes_its_secrets_to_the_command_and_masks_them_out_of_the_tail() {
    let (stub, settings, directory) = serve(
        "secrets",
        "test \"$NPM_TOKEN\" = npm-value && echo \"token=$NPM_TOKEN\"",
    )
    .await;
    stub.lock().unwrap().secrets =
        Some(json!({"secrets": [{"name": "NPM_TOKEN", "value": "npm-value"}]}));
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    let report = reported(&stub);
    assert_eq!(report["end"], json!({"kind": "exited", "code": 0}));
    assert_eq!(report["output_tail"], "token=***\n");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_job_whose_secrets_cannot_be_fetched_is_given_back_unreported_and_not_run() {
    let (stub, settings, directory) = serve("secrets-down", "touch ran").await;
    stub.lock().unwrap().secrets_unavailable = true;
    assert_eq!(agent(&settings, QUICK).await, Ok(75));
    // Asked again through the retry window, then given back before any file is fetched.
    assert!(requests(&stub, "GET", "/v1/job/7/secrets").len() > 1);
    assert!(requests(&stub, "GET", "/file").is_empty());
    assert!(requests(&stub, "POST", "/v1/job/7/result").is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_server_without_the_secrets_route_gives_the_command_none() {
    let (stub, settings, directory) =
        serve("no-secrets", "test -z \"${NPM_TOKEN+set}\" && echo none").await;
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(requests(&stub, "GET", "/v1/job/7/secrets").len(), 1);
    assert_eq!(reported(&stub)["output_tail"], "none\n");
    std::fs::remove_dir_all(directory).unwrap();
}

/// Where the agent of this process writes job 7's identity token under `directory`.
fn identity_file(directory: &Path) -> PathBuf {
    directory.join(format!("codehub-identity-token-{}-7", std::process::id()))
}

#[tokio::test]
async fn a_check_command_reads_its_identity_token_from_a_file_outside_its_directory_only_its_owner_reads()
 {
    let (stub, settings, directory) = serve(
        "identity",
        r#"test "$(stat -c %a "$CODEHUB_ID_TOKEN_FILE")" = 600 || exit 10
case "$CODEHUB_ID_TOKEN_FILE" in "$PWD"/*) exit 11;; esac
cat "$CODEHUB_ID_TOKEN_FILE""#,
    )
    .await;
    stub.lock().unwrap().identity_lifetime = Some(300);
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(stub.lock().unwrap().issued.len(), 1);
    // Only the token's exact bytes are masked, so `***` is the command having read it whole.
    assert_eq!(reported(&stub)["output_tail"], "***");
    let tail = String::from_utf8(requests(&stub, "POST", "/v1/job/7/result").concat()).unwrap();
    let issued = stub.lock().unwrap().issued[0].0.clone();
    assert!(!tail.contains(&issued));
    assert!(!identity_file(&directory).exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_command_that_outlives_its_identity_token_reads_a_new_one_before_the_first_expires() {
    let (stub, settings, directory) = serve(
        "identity-renewed",
        r#"first=$(cat "$CODEHUB_ID_TOKEN_FILE"); i=0
while [ "$(cat "$CODEHUB_ID_TOKEN_FILE")" = "$first" ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
[ "$(cat "$CODEHUB_ID_TOKEN_FILE")" != "$first" ] && echo renewed"#,
    )
    .await;
    stub.lock().unwrap().identity_lifetime = Some(2);
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(reported(&stub)["output_tail"], "renewed\n");
    let issued = stub.lock().unwrap().issued.clone();
    assert!(issued.len() >= 2, "{}", issued.len());
    let (first, renewed) = (&issued[0], &issued[1]);
    assert_ne!(first.0, renewed.0);
    assert!(renewed.1.duration_since(first.1) < Duration::from_secs(2));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_job_issued_no_identity_token_runs_its_command_with_none() {
    let command = r#"test -z "${CODEHUB_ID_TOKEN_FILE+set}" && echo none"#;
    let (stub, settings, directory) = serve("no-identity", command).await;
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(reported(&stub)["output_tail"], "none\n");
    assert_eq!(requests(&stub, "GET", "/v1/job/7/identity-token").len(), 1);
    // A check the server gives none, such as one in a folder whose name is not UTF-8, is the same.
    stub.lock().unwrap().identity_status = Some(StatusCode::FORBIDDEN);
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(reported(&stub)["output_tail"], "none\n");
    // The control: issued one, the same command finds the variable set.
    stub.lock().unwrap().identity_status = None;
    stub.lock().unwrap().identity_lifetime = Some(300);
    assert_eq!(agent(&settings, QUICK).await, Ok(1));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_job_whose_identity_token_cannot_be_fetched_is_given_back_unreported_and_not_run() {
    let (stub, settings, directory) = serve("identity-down", "true").await;
    stub.lock().unwrap().identity_status = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(agent(&settings, QUICK).await, Ok(75));
    assert!(requests(&stub, "GET", "/v1/job/7/identity-token").len() > 1);
    assert!(requests(&stub, "GET", "/file").is_empty());
    assert!(requests(&stub, "POST", "/v1/job/7/result").is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_run_job_asks_for_no_identity_token() {
    let command = r#"test -z "${CODEHUB_ID_TOKEN_FILE+set}""#;
    let (stub, settings, directory) = serve("run-identity", command).await;
    {
        let mut stub = stub.lock().unwrap();
        stub.identity_lifetime = Some(300);
        let check = stub.description.clone();
        stub.description = json!({
            "base": check["base"],
            "kind": "run",
            "id": 7,
            "command": command,
            "timeout": 60,
            "env": {"CODEHUB_ORGANISATION": "acme", "CODEHUB_DRAFT": "feature"},
            "outputs": [],
            "files": check["files"],
            "add": [],
            "caches": [],
        });
    }
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert!(requests(&stub, "GET", "/v1/job/7/identity-token").is_empty());
    // The control: the same stub describing a check is asked for one.
    let base = settings.server.clone().unwrap();
    stub.lock().unwrap().description = description(&base, "true", b"input bytes");
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(requests(&stub, "GET", "/v1/job/7/identity-token").len(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_command_a_signal_ends_is_reported_with_the_signal() {
    let (stub, settings, directory) = serve("signal", "kill -9 $$").await;
    assert_eq!(agent(&settings, QUICK).await, Ok(137));
    assert_eq!(
        reported(&stub)["end"],
        json!({"kind": "signalled", "signal": 9})
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_missing_job_or_token_is_refused_naming_it_before_any_call() {
    let (stub, complete, directory) = serve("missing", "true").await;
    let no_job = Settings {
        job: None,
        ..complete.clone()
    };
    let error = agent(&no_job, QUICK).await.unwrap_err();
    assert!(error.contains("CODEHUB_JOB"), "{error}");
    let no_token = Settings {
        token_file: Some(directory.join("absent")),
        ..complete.clone()
    };
    let error = agent(&no_token, QUICK).await.unwrap_err();
    assert!(error.contains("token"), "{error}");
    assert!(stub.lock().unwrap().seen.is_empty());
    // The control: with both, the job runs.
    assert_eq!(agent(&complete, QUICK).await, Ok(0));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_token_refused_at_describe_runs_no_command() {
    let marker = scratch("refused-marker").join("ran");
    let command = format!("touch {}", marker.display());
    let (stub, settings, directory) = serve("refused", &command).await;
    stub.lock().unwrap().describe_refused = Some(StatusCode::UNAUTHORIZED);
    let error = agent(&settings, QUICK).await.unwrap_err();
    assert!(error.contains("401"), "{error}");
    assert!(!marker.exists());
    assert_eq!(stub.lock().unwrap().seen.len(), 1, "401 is not made again");
    // The control: with the token taken, the same command leaves the marker.
    stub.lock().unwrap().describe_refused = None;
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert!(marker.exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_file_whose_bytes_do_not_match_its_address_stops_the_command_from_running() {
    let marker = scratch("mismatch-marker").join("ran");
    let command = format!("touch {}", marker.display());
    let (stub, settings, directory) = serve("mismatch", &command).await;
    stub.lock().unwrap().file = b"other bytes".to_vec();
    assert_eq!(agent(&settings, QUICK).await, Ok(125));
    assert!(!marker.exists());
    let report = reported(&stub);
    assert_eq!(report["end"], json!({"kind": "not_started"}));
    let tail = report["output_tail"].as_str().unwrap();
    assert!(tail.contains("input"), "{tail}");
    std::fs::remove_dir_all(directory).unwrap();
}

/// An upload the server does not accept is a failure, and nothing is reported: a report may name
/// only what the job holds (ADR 0113).
#[tokio::test]
async fn an_upload_the_server_did_not_accept_is_a_failure_and_reports_nothing() {
    let (stub, settings, directory) = serve("unaccepted", "mkdir out; cp input out/copy").await;
    stub.lock().unwrap().unaccepting = true;
    let error = agent(&settings, QUICK).await.unwrap_err();
    assert!(error.contains(&address_of(b"input bytes")), "{error}");
    assert!(requests(&stub, "POST", "/v1/job/7/result").is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

/// What the job holds or was sent is neither uploaded nor accepted again, and is reported.
#[tokio::test]
async fn an_object_the_job_holds_is_not_uploaded_again() {
    let (stub, settings, directory) = serve("held", "mkdir out; cp input out/copy").await;
    stub.lock().unwrap().held = vec![address_of(b"input bytes")];
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert!(requests(&stub, "PUT", "/stored").is_empty());
    assert!(requests(&stub, "POST", "/v1/job/7/uploads/accept").is_empty());
    assert_eq!(
        reported(&stub)["outputs"][0]["address"],
        address_of(b"input bytes")
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// An acceptance and a report each take longer than the other calls may: the server's own limit
/// for a request is 60 seconds, and one that reads many objects may take most of it (issue #502).
#[tokio::test]
async fn an_acceptance_and_a_report_that_take_12_seconds_are_waited_for() {
    let (stub, settings, directory) = serve("slow", "mkdir out; cp input out/copy").await;
    stub.lock().unwrap().ending = Duration::from_secs(12);
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    assert_eq!(requests(&stub, "POST", "/v1/job/7/uploads/accept").len(), 1);
    assert_eq!(requests(&stub, "POST", "/v1/job/7/result").len(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

/// A job that leaves more objects than one request for grants takes asks for them in batches,
/// each uploaded and accepted before the next, and reports.
#[tokio::test]
async fn a_job_that_leaves_more_objects_than_one_request_takes_uploads_them_in_batches() {
    let (stub, settings, directory) = serve(
        "batches",
        "mkdir out; i=0; while [ $i -lt 1001 ]; do echo $i > out/$i; i=$((i+1)); done",
    )
    .await;
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    let grants = requests(&stub, "POST", "/v1/job/7/uploads");
    assert!(grants.len() >= 2, "{} requests for grants", grants.len());
    assert_eq!(requests(&stub, "PUT", "/stored").len(), 1001);
    assert_eq!(reported(&stub)["outputs"].as_array().unwrap().len(), 1001);
    std::fs::remove_dir_all(directory).unwrap();
}

/// A retry window shorter than one acceptance or report takes, as the server's request limit is
/// longer than the agent's window.
const SHORT: Retry = Retry {
    window: Duration::from_millis(100),
    pause: Duration::from_millis(10),
};

/// An acceptance the server answers 503 to after longer than the retry window is made again: one
/// attempt alone may take most of the server's request limit (issue #502).
#[tokio::test]
async fn an_acceptance_answered_503_after_the_retry_window_is_made_again_and_the_job_reported() {
    let (stub, settings, directory) = serve("slow-accept", "mkdir out; cp input out/copy").await;
    {
        let mut stub = stub.lock().unwrap();
        stub.ending = Duration::from_millis(300);
        stub.failing_accepts = 1;
    }
    assert_eq!(agent(&settings, SHORT).await, Ok(0));
    assert_eq!(requests(&stub, "POST", "/v1/job/7/uploads/accept").len(), 2);
    assert_eq!(requests(&stub, "POST", "/v1/job/7/result").len(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

/// A report the server answers 503 to after longer than the retry window is made again.
#[tokio::test]
async fn a_report_answered_503_after_the_retry_window_is_made_again() {
    let (stub, settings, directory) = serve("slow-report", "exit 3").await;
    {
        let mut stub = stub.lock().unwrap();
        stub.ending = Duration::from_millis(300);
        stub.failing_reports = 1;
    }
    assert_eq!(agent(&settings, SHORT).await, Ok(3));
    assert_eq!(requests(&stub, "POST", "/v1/job/7/result").len(), 2);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_report_the_server_did_not_take_is_made_again() {
    let (stub, settings, directory) = serve("retry", "exit 3").await;
    stub.lock().unwrap().failing_reports = 2;
    assert_eq!(agent(&settings, QUICK).await, Ok(3));
    assert_eq!(requests(&stub, "POST", "/v1/job/7/result").len(), 3);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_report_never_taken_in_its_tries_is_a_failure() {
    let (stub, settings, directory) = serve("gives-up", "true").await;
    stub.lock().unwrap().failing_reports = usize::MAX;
    let error = agent(&settings, SHORT).await.unwrap_err();
    assert!(error.contains("503"), "{error}");
    assert_eq!(requests(&stub, "POST", "/v1/job/7/result").len(), 5);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_failed_call_is_made_again_for_30_seconds() {
    assert_eq!(Retry::default().window, Duration::from_secs(30));
}

#[tokio::test]
async fn with_no_server_the_described_job_runs_and_its_code_is_returned() {
    let directory = scratch("from-file");
    let mut described = description("http://unused", "echo from the file; exit 2", b"");
    described["files"] = json!([]);
    let file = directory.join("job.json");
    std::fs::write(&file, serde_json::to_vec(&described).unwrap()).unwrap();
    let settings = Settings {
        job: Some(file.display().to_string()),
        ..settings(&directory, None)
    };
    assert_eq!(agent(&settings, QUICK).await, Ok(2));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn a_stopped_job_ends_its_command_and_is_not_reported() {
    let (stub, settings, directory) = serve("stopped", "sleep 30").await;
    let (signal, stop) = Stop::channel();
    let job = tokio::spawn({
        let settings = settings.clone();
        async move { super::agent(&settings, QUICK, stop).await }
    });
    // The command has started once its directory holds the fetched file.
    while requests(&stub, "GET", "/file").is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = std::time::Instant::now();
    signal.send(StopReason::Stopped);
    assert_eq!(job.await.unwrap(), Ok(143));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(requests(&stub, "POST", "/v1/job/7/result").is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn the_settings_are_read_from_the_contract_variables_and_an_empty_one_is_absent() {
    let variables = [
        ("CODEHUB_SERVER", "http://server"),
        ("CODEHUB_JOB", "7"),
        ("CODEHUB_JOB_TOKEN_FILE", ""),
        ("CODEHUB_JOB_TOKEN", "secret"),
        ("CODEHUB_CACHE_DIR", "/cache"),
        ("CODEHUB_CACHE_MAX_BYTES", "1048576"),
    ];
    let settings = Settings::from(
        |name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.into())
        },
        PathBuf::from("/work"),
    );
    assert_eq!(settings.server.as_deref(), Some("http://server"));
    assert_eq!(settings.job.as_deref(), Some("7"));
    assert_eq!(settings.token_file, None);
    assert_eq!(settings.token.as_deref(), Some("secret"));
    assert_eq!(settings.cache_dir, Some(PathBuf::from("/cache")));
    assert_eq!(settings.cache_size, Some(1_048_576));
    // The control: a size that is not a number leaves the default.
    let unreadable = Settings::from(
        |name| (name == "CODEHUB_CACHE_MAX_BYTES").then(|| "ten".into()),
        PathBuf::from("/work"),
    );
    assert_eq!(unreadable.cache_size, None);
}

#[tokio::test]
async fn with_no_token_file_the_token_variable_is_used() {
    let settings = Settings {
        token_file: None,
        token: Some(" job-token \n".to_owned()),
        ..Settings::default()
    };
    assert_eq!(token(&settings).await.as_deref(), Ok("job-token"));
    let none = Settings::default();
    assert!(
        token(&none)
            .await
            .unwrap_err()
            .contains("CODEHUB_JOB_TOKEN")
    );
}

#[tokio::test]
async fn a_runs_large_change_is_registered_its_missing_chunks_uploaded_and_reported_once_named() {
    let command = "head -c 9437184 /dev/urandom > big.bin";
    let (stub, settings, directory) = serve("run-large", command).await;
    {
        let mut stub = stub.lock().unwrap();
        let check = stub.description.clone();
        stub.description = json!({
            "base": check["base"],
            "kind": "run",
            "id": 7,
            "command": command,
            "timeout": 60,
            "env": {"CODEHUB_ORGANISATION": "acme", "CODEHUB_DRAFT": "feature"},
            "outputs": [],
            "files": check["files"],
            "add": ["big.bin"],
            "caches": [],
        });
    }
    assert_eq!(agent(&settings, QUICK).await, Ok(0));
    let report = reported(&stub);
    let change = report["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["path"] == "big.bin")
        .unwrap()
        .clone();
    assert_eq!(change["chunked"], true, "{report}");
    let registrations = requests(&stub, "POST", "/v1/job/7/uploads/files");
    assert_eq!(registrations.len(), 2);
    let registration: Value = serde_json::from_slice(&registrations[0]).unwrap();
    let chunks: Vec<String> = registration["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chunk| chunk["address"].as_str().unwrap().to_owned())
        .collect();
    // Each chunk is asked for a grant once the server misses it, and the list is never sent: the
    // server writes it once it has named the file (ADR 0126).
    let asked: Vec<String> = requests(&stub, "POST", "/v1/job/7/uploads")
        .iter()
        .flat_map(|body| {
            let body: Value = serde_json::from_slice(body).unwrap();
            body["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|file| file["address"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    for chunk in &chunks {
        assert!(asked.contains(chunk), "{chunk}");
    }
    assert!(!asked.contains(&change["address"].as_str().unwrap().to_owned()));
    // The chunks answered missing are accepted as soon as they are uploaded, so that a change
    // uploaded more slowly than a grant stands is resumed from what was held (ADR 0126); the
    // report waits for the server to name the file.
    let order: Vec<String> = stub
        .lock()
        .unwrap()
        .seen
        .iter()
        .map(|(method, path, _)| format!("{method} {path}"))
        .filter(|seen| {
            seen.contains("/uploads/files")
                || seen.ends_with("/uploads/accept")
                || seen.ends_with("/result")
        })
        .collect();
    let registered = order
        .iter()
        .position(|seen| seen.ends_with("/uploads/files"))
        .unwrap();
    assert_eq!(
        order[registered..],
        [
            "POST /v1/job/7/uploads/files",
            "POST /v1/job/7/uploads/accept",
            "POST /v1/job/7/uploads/files",
            "GET /v1/job/7/uploads/files/00000000000000000000000000000000",
            "POST /v1/job/7/result",
        ]
    );
    std::fs::remove_dir_all(directory).unwrap();
}
