//! The kubernetes driver against a fake API server: an HTTP server that keeps Secrets, Sandboxes
//! and Pods in memory, answers lists and watches as the API server does, and plays agent-sandbox's
//! controller, making each Sandbox's Pod of the Sandbox's name and moving it through the states
//! its image names.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use driver_kubernetes::KubernetesDriver;
use driver_kubernetes::api::ApiClient;
use driver_kubernetes::objects::{
    ENVIRONMENT_LABEL, POOL_LABEL, Placement, Resources, Template, VolumeLimits,
};
use runner::core::{Agent, Mode, Options};
use runner::driver::{Driver, End, Environment, EnvironmentFile, Isolation};
use runner::job_source::{Heartbeat, Job, JobId, JobSource, Report, SourceError};
use serde_json::{Value, json};
use tokio::sync::watch;

const NAMESPACE: &str = "jobs";
const TOKEN: &str = "api-token";
/// The affinity each pool's Pods are given: one job of the pool `main` on each node.
const ANTI_AFFINITY: &str = r#"{"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": [{
    "labelSelector": {"matchLabels": {"codehub.garam.sh/pool": "main"}},
    "topologyKey": "kubernetes.io/hostname"
}]}}"#;

/// How a fake Pod moves: after each pause, its status becomes the next.
type Script = Vec<(Duration, Value)>;

#[derive(Default)]
struct Objects {
    version: u64,
    secrets: BTreeMap<String, Value>,
    sandboxes: BTreeMap<String, Value>,
    pods: BTreeMap<String, Value>,
    /// The kind and name of each object deleted, in order.
    deleted: Vec<(String, String)>,
    /// The authorization header of each request.
    authorizations: BTreeSet<String>,
    /// How the next calls on Pods fail, one each, before they are answered again.
    pod_faults: VecDeque<Fault>,
    /// How many calls on Pods were made.
    pod_calls: usize,
    /// How many of the next deletions of a Sandbox fail.
    delete_faults: usize,
    /// The UIDs given so far.
    uids: u64,
}

/// How a call fails.
#[derive(Clone, Copy)]
enum Fault {
    /// The API server answers with this status.
    Status(u16),
    /// The answer breaks off within an event.
    Cut,
}

struct Fake {
    objects: Mutex<Objects>,
    changed: watch::Sender<u64>,
}

type Shared = Arc<Fake>;

#[cfg(test)]
impl Fake {
    /// Applies `change` and tells the watches.
    fn change(&self, change: impl FnOnce(&mut Objects)) {
        let version = {
            let mut objects = self.objects.lock().unwrap();
            change(&mut objects);
            objects.version += 1;
            objects.version
        };
        self.changed.send_replace(version);
    }

    fn seen(&self, headers: &HeaderMap) {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        self.objects
            .lock()
            .unwrap()
            .authorizations
            .insert(authorization);
    }

    /// Sets the status of the Pod `name`, where its Sandbox is still there, giving a new Pod a UID.
    fn set_pod(&self, name: &str, status: Value) {
        self.change(|objects| {
            if objects.sandboxes.contains_key(name) {
                let uid = match objects.pods.get(name) {
                    Some(pod) => pod["metadata"]["uid"].clone(),
                    None => json!(objects.uid()),
                };
                objects.pods.insert(
                    name.to_owned(),
                    json!({"metadata": {"name": name, "uid": uid}, "status": status}),
                );
            }
        });
    }

    /// Makes the Pod `name` again with a new UID, as agent-sandbox does with one deleted.
    fn remake_pod(&self, name: &str) {
        self.change(|objects| {
            let uid = objects.uid();
            if let Some(pod) = objects.pods.get_mut(name) {
                pod["metadata"]["uid"] = json!(uid);
            }
        });
    }

    /// Fails the next calls on Pods as `faults` say.
    fn fail_pods(&self, faults: &[Fault]) {
        self.objects.lock().unwrap().pod_faults.extend(faults);
    }

    fn pod_calls(&self) -> usize {
        self.objects.lock().unwrap().pod_calls
    }
}

impl Objects {
    fn uid(&mut self) -> String {
        self.uids += 1;
        format!("uid-{}", self.uids)
    }
}

#[cfg(test)]
fn container(state: Value) -> Value {
    json!([{"name": "job-agent", "state": state}])
}

#[cfg(test)]
/// What the Pod of a Sandbox whose image is `image` goes through.
fn script(image: &str) -> Script {
    let short = Duration::from_millis(50);
    let pending = json!({"phase": "Pending"});
    let running =
        json!({"phase": "Running", "containerStatuses": container(json!({"running": {}}))});
    match image {
        "succeeds" => vec![
            (short, pending),
            (short, running),
            (
                short,
                json!({"phase": "Succeeded", "containerStatuses": container(json!({
                    "terminated": {"exitCode": 0, "reason": "Completed", "message": "agent log"}
                }))}),
            ),
        ],
        "oom" => vec![
            (short, running),
            (
                short,
                json!({"phase": "Failed", "containerStatuses": container(json!({
                    "terminated": {"exitCode": 137, "reason": "OOMKilled"}
                }))}),
            ),
        ],
        "disk-full" => vec![
            (short, running),
            (
                short,
                json!({
                    "phase": "Failed",
                    "reason": "Evicted",
                    "message": "Usage of EmptyDir volume \"work\" exceeds the limit \"1Gi\". ",
                    "containerStatuses": container(json!({
                        "terminated": {"exitCode": 137, "reason": "Error"}
                    })),
                }),
            ),
        ],
        "bad-image" => vec![
            (
                short,
                json!({"phase": "Pending", "containerStatuses": container(json!({
                    "waiting": {"reason": "ErrImagePull", "message": "not found"}
                }))}),
            ),
            (
                short,
                json!({"phase": "Pending", "containerStatuses": container(json!({
                    "waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}
                }))}),
            ),
        ],
        "unschedulable" => vec![(
            short,
            json!({"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/3 nodes are available: 3 Insufficient memory."
            }]}),
        )],
        _ => vec![(short, pending), (short, running)],
    }
}

#[cfg(test)]
/// The values of a query string, decoded.
fn query(raw: Option<String>) -> BTreeMap<String, String> {
    let decode = |text: &str| {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(byte) = bytes.get(at) {
            match byte {
                b'+' => out.push(b' '),
                b'%' => {
                    let hex = std::str::from_utf8(&bytes[at + 1..at + 3]).unwrap();
                    out.push(u8::from_str_radix(hex, 16).unwrap());
                    at += 2;
                }
                other => out.push(*other),
            }
            at += 1;
        }
        String::from_utf8(out).unwrap()
    };
    raw.unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

#[cfg(test)]
fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

#[cfg(test)]
/// Whether `object`'s labels hold every `key=value` of `selector`.
fn selected(object: &Value, selector: &str) -> bool {
    selector.split(',').all(|pair| {
        let (key, value) = pair.split_once('=').unwrap();
        object["metadata"]["labels"][key] == value
    })
}

#[cfg(test)]
async fn create_secret(
    State(fake): State<Shared>,
    Path(namespace): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    fake.seen(&headers);
    assert_eq!(namespace, NAMESPACE);
    let secret: Value = serde_json::from_slice(&body).unwrap();
    let name = secret["metadata"]["name"].as_str().unwrap().to_owned();
    fake.change(|objects| {
        objects.secrets.insert(name, secret.clone());
    });
    json_response(StatusCode::CREATED, &secret)
}

#[cfg(test)]
async fn create_sandbox(
    State(fake): State<Shared>,
    Path(namespace): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    fake.seen(&headers);
    assert_eq!(namespace, NAMESPACE);
    let mut sandbox: Value = serde_json::from_slice(&body).unwrap();
    let name = sandbox["metadata"]["name"].as_str().unwrap().to_owned();
    let image = sandbox["spec"]["podTemplate"]["spec"]["containers"][0]["image"]
        .as_str()
        .unwrap()
        .to_owned();
    fake.change(|objects| {
        sandbox["metadata"]["uid"] = json!(objects.uid());
        objects.sandboxes.insert(name.clone(), sandbox.clone());
    });
    // The controller: the Pod of the Sandbox's name, through its image's script.
    let controller = Arc::clone(&fake);
    tokio::spawn(async move {
        for (pause, status) in script(&image) {
            tokio::time::sleep(pause).await;
            controller.set_pod(&name, status);
        }
    });
    json_response(StatusCode::CREATED, &sandbox)
}

#[cfg(test)]
async fn list(fake: &Fake, raw: Option<String>, kind: &str) -> Response {
    let query = query(raw);
    let selector = query.get("labelSelector").cloned().unwrap_or_default();
    let objects = fake.objects.lock().unwrap();
    let all = match kind {
        "secrets" => &objects.secrets,
        _ => &objects.sandboxes,
    };
    let items: Vec<&Value> = all
        .values()
        .filter(|object| selector.is_empty() || selected(object, &selector))
        .collect();
    json_response(StatusCode::OK, &json!({"items": items}))
}

#[cfg(test)]
async fn list_secrets(
    State(fake): State<Shared>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    fake.seen(&headers);
    list(&fake, raw, "secrets").await
}

#[cfg(test)]
async fn list_sandboxes(
    State(fake): State<Shared>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    fake.seen(&headers);
    list(&fake, raw, "sandboxes").await
}

#[cfg(test)]
async fn delete_secret(
    State(fake): State<Shared>,
    Path((_, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    fake.seen(&headers);
    let mut found = false;
    fake.change(|objects| {
        found = objects.secrets.remove(&name).is_some();
        if found {
            objects.deleted.push(("Secret".into(), name.clone()));
        }
    });
    let status = if found {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    json_response(
        status,
        &json!({"kind": "Status", "message": "secrets not found"}),
    )
}

#[cfg(test)]
async fn delete_sandbox(
    State(fake): State<Shared>,
    Path((_, name)): Path<(String, String)>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    fake.seen(&headers);
    assert_eq!(
        query(raw).get("propagationPolicy").map(String::as_str),
        Some("Background")
    );
    {
        let mut objects = fake.objects.lock().unwrap();
        if objects.delete_faults > 0 {
            objects.delete_faults -= 1;
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"kind": "Status", "message": "etcdserver: request timed out"}),
            );
        }
    }
    let mut found = false;
    fake.change(|objects| {
        found = objects.sandboxes.remove(&name).is_some();
        if found {
            objects.deleted.push(("Sandbox".into(), name.clone()));
            // The Pod's program is sent SIGTERM and ends.
            if let Some(pod) = objects.pods.get_mut(&name) {
                pod["status"] = json!({"phase": "Failed", "containerStatuses": container(json!({
                    "terminated": {"exitCode": 143, "reason": "Error"}
                }))});
            }
        }
    });
    if found {
        // The garbage collector then deletes the Pod the Sandbox owned.
        let collector = Arc::clone(&fake);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            collector.change(|objects| {
                objects.pods.remove(&name);
            });
        });
        json_response(StatusCode::OK, &json!({}))
    } else {
        json_response(
            StatusCode::NOT_FOUND,
            &json!({"kind": "Status", "message": "sandboxes not found"}),
        )
    }
}

#[cfg(test)]
/// Lists the Pod a field selector names, or, with `watch`, waits for a change after the given
/// version (a second at most) and answers it as one event.
async fn pods(State(fake): State<Shared>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    fake.seen(&headers);
    let fault = {
        let mut objects = fake.objects.lock().unwrap();
        objects.pod_calls += 1;
        objects.pod_faults.pop_front()
    };
    match fault {
        Some(Fault::Status(status)) => {
            return json_response(
                StatusCode::from_u16(status).unwrap(),
                &json!({"kind": "Status", "message": format!("fault {status}")}),
            );
        }
        Some(Fault::Cut) => {
            return (StatusCode::OK, "{\"type\": \"MODIFIED\", \"obj").into_response();
        }
        None => {}
    }
    let query = query(raw);
    let name = query["fieldSelector"]
        .strip_prefix("metadata.name=")
        .unwrap()
        .to_owned();
    let pod = |objects: &Objects| {
        objects.pods.get(&name).map(|pod| {
            let mut pod = pod.clone();
            pod["metadata"]["resourceVersion"] = json!(objects.version.to_string());
            pod
        })
    };
    if query.get("watch").map(String::as_str) != Some("true") {
        let objects = fake.objects.lock().unwrap();
        let items: Vec<Value> = pod(&objects).into_iter().collect();
        return json_response(
            StatusCode::OK,
            &json!({"metadata": {"resourceVersion": objects.version.to_string()}, "items": items}),
        );
    }
    let after: u64 = query["resourceVersion"].parse().unwrap();
    let mut changed = fake.changed.subscribe();
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        changed.wait_for(|version| *version > after),
    )
    .await;
    let objects = fake.objects.lock().unwrap();
    if objects.version <= after {
        // The watch timed out with nothing to tell.
        return (StatusCode::OK, String::new()).into_response();
    }
    let event = match pod(&objects) {
        Some(pod) => json!({"type": "MODIFIED", "object": pod}),
        None => json!({"type": "DELETED", "object": {"metadata": {"name": name}}}),
    };
    (StatusCode::OK, format!("{event}\n")).into_response()
}

/// A fake API server and a driver of the pool `main` that talks to it.
#[cfg(test)]
async fn setup() -> (Shared, KubernetesDriver) {
    setup_pool("main").await
}

static NEXT: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
async fn setup_pool(pool: &str) -> (Shared, KubernetesDriver) {
    let fake = Arc::new(Fake {
        objects: Mutex::new(Objects::default()),
        changed: watch::channel(0).0,
    });
    let app = Router::new()
        .route(
            "/api/v1/namespaces/{namespace}/secrets",
            get(list_secrets).post(create_secret),
        )
        .route(
            "/api/v1/namespaces/{namespace}/secrets/{name}",
            delete(delete_secret),
        )
        .route(
            "/apis/agents.x-k8s.io/v1beta1/namespaces/{namespace}/sandboxes",
            get(list_sandboxes).post(create_sandbox),
        )
        .route(
            "/apis/agents.x-k8s.io/v1beta1/namespaces/{namespace}/sandboxes/{name}",
            delete(delete_sandbox),
        )
        .route("/api/v1/namespaces/{namespace}/pods", get(pods))
        .with_state(Arc::clone(&fake));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let token_file: PathBuf = std::env::temp_dir().join(format!(
        "driver-kubernetes-token-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&token_file, format!("{TOKEN}\n")).unwrap();
    let api = ApiClient::new(&format!("http://{address}"), token_file, None).unwrap();
    let driver = KubernetesDriver::new(
        api,
        Template {
            namespace: NAMESPACE.into(),
            pool: pool.into(),
            runtime_class: Some("gvisor".into()),
            user: 10001,
            resources: Resources {
                cpu: "1".into(),
                memory: "2Gi".into(),
                ephemeral_storage: "10Gi".into(),
            },
            volumes: VolumeLimits {
                work: Some("1Gi".into()),
                cache: Some("4Gi".into()),
            },
            placement: Placement {
                node_selector: r#"{"pool": "jobs"}"#.parse().unwrap(),
                tolerations: r#"[{"key": "jobs", "operator": "Exists"}]"#.parse().unwrap(),
                priority_class_name: Some("codehub-jobs".into()),
                affinity: ANTI_AFFINITY.parse().unwrap(),
            },
        },
    )
    .unwrap();
    (fake, driver)
}

/// The environment of job 7, made from `image`, with its token as a file.
#[cfg(test)]
fn environment(image: &str) -> Environment {
    Environment {
        name: "job-7".into(),
        image: Some(image.into()),
        command: vec!["job-agent".into()],
        variables: vec![
            ("CODEHUB_SERVER".into(), "http://server".into()),
            ("CODEHUB_JOB".into(), "7".into()),
            (
                "CODEHUB_JOB_TOKEN_FILE".into(),
                "/run/codehub/job-token".into(),
            ),
        ],
        files: vec![EnvironmentFile {
            path: PathBuf::from("/run/codehub/job-token"),
            bytes: b"job-token-bytes".to_vec(),
            mode: 0o600,
        }],
        deadline: Some(Duration::from_secs(660)),
    }
}

/// The only Sandbox or Secret the fake holds.
#[cfg(test)]
fn only(objects: &BTreeMap<String, Value>) -> (String, Value) {
    assert_eq!(objects.len(), 1, "{objects:?}");
    let (name, object) = objects.iter().next().unwrap();
    (name.clone(), object.clone())
}

const BOUND: Duration = Duration::from_secs(20);

#[tokio::test]
#[cfg(test)]
async fn the_sandbox_and_the_secret_carry_the_environment_and_the_pools_labels() {
    let (fake, driver) = setup().await;
    let environment = environment("registry.example/agent@sha256:01");
    tokio::time::timeout(BOUND, driver.start(&environment))
        .await
        .unwrap()
        .unwrap();
    let (sandbox_name, sandbox, secret_name, secret) = {
        let objects = fake.objects.lock().unwrap();
        let (sandbox_name, sandbox) = only(&objects.sandboxes);
        let (secret_name, secret) = only(&objects.secrets);
        (sandbox_name, sandbox, secret_name, secret)
    };
    assert!(sandbox_name.starts_with("codehub-job-7-"), "{sandbox_name}");
    assert_eq!(
        secret_name, sandbox_name,
        "the Secret has the Sandbox's name"
    );
    for object in [&sandbox, &secret] {
        assert_eq!(object["metadata"]["namespace"], NAMESPACE);
        assert_eq!(object["metadata"]["labels"][POOL_LABEL], "main");
        assert_eq!(object["metadata"]["labels"][ENVIRONMENT_LABEL], "job-7");
    }
    // The Secret is the Sandbox's, so that it goes with the Sandbox where no runner deletes it.
    assert_eq!(
        secret["metadata"]["ownerReferences"],
        json!([{
            "apiVersion": "agents.x-k8s.io/v1beta1",
            "kind": "Sandbox",
            "name": sandbox_name,
            "uid": sandbox["metadata"]["uid"],
        }])
    );
    // The token is a file of the Secret, never a variable.
    assert_eq!(secret["data"]["file-0"], "am9iLXRva2VuLWJ5dGVz");
    let pod = &sandbox["spec"]["podTemplate"]["spec"];
    assert_eq!(pod["runtimeClassName"], "gvisor");
    assert_eq!(pod["nodeSelector"], json!({"pool": "jobs"}));
    assert_eq!(
        pod["tolerations"],
        json!([{"key": "jobs", "operator": "Exists"}])
    );
    assert_eq!(pod["priorityClassName"], "codehub-jobs");
    assert_eq!(
        pod["affinity"],
        serde_json::from_str::<Value>(ANTI_AFFINITY).unwrap()
    );
    // The pool's label, which that anti-affinity selects, is on the Pod agent-sandbox makes.
    assert_eq!(
        sandbox["spec"]["podTemplate"]["metadata"]["labels"][POOL_LABEL],
        "main"
    );
    assert_eq!(pod["activeDeadlineSeconds"], 660);
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        pod["securityContext"]["seccompProfile"]["type"],
        "RuntimeDefault"
    );
    let container = &pod["containers"][0];
    assert_eq!(container["image"], "registry.example/agent@sha256:01");
    assert_eq!(container["command"], json!(["job-agent"]));
    assert_eq!(
        container["securityContext"]["capabilities"]["drop"],
        json!(["ALL"])
    );
    assert_eq!(
        container["resources"]["requests"],
        container["resources"]["limits"]
    );
    assert_eq!(container["resources"]["limits"]["memory"], "2Gi");
    let env = container["env"].as_array().unwrap();
    assert!(env.contains(&json!({"name": "CODEHUB_JOB", "value": "7"})));
    assert!(env.contains(&json!({"name": "CODEHUB_CACHE_DIR", "value": "/codehub/cache"})));
    assert!(!sandbox.to_string().contains("job-token-bytes"));
    let mount = container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mount| mount["mountPath"] == "/run/codehub")
        .unwrap()
        .clone();
    let volume = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == mount["name"])
        .unwrap()
        .clone();
    assert_eq!(volume["secret"]["secretName"], json!(secret_name));
    assert_eq!(
        volume["secret"]["items"],
        json!([{"key": "file-0", "path": "job-token", "mode": 0o600}])
    );
    let cache = pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == "cache")
        .unwrap()
        .clone();
    assert_eq!(cache["emptyDir"], json!({"sizeLimit": "4Gi"}));
    driver.remove(&environment.name).await.unwrap();
    let objects = fake.objects.lock().unwrap();
    assert!(objects.sandboxes.is_empty() && objects.secrets.is_empty());
    assert_eq!(
        objects.authorizations,
        BTreeSet::from([format!("Bearer {TOKEN}")])
    );
}

#[tokio::test]
#[cfg(test)]
async fn a_program_that_succeeds_ends_with_its_code_and_its_message_as_the_log() {
    let (_fake, driver) = setup().await;
    let environment = environment("succeeds");
    driver.start(&environment).await.unwrap();
    let ended = tokio::time::timeout(BOUND, driver.wait(&environment.name))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.end, End::Exited(0));
    assert_eq!(ended.reason, None);
    assert_eq!(ended.log, "agent log");
    driver.remove(&environment.name).await.unwrap();
}

#[tokio::test]
#[cfg(test)]
async fn a_program_out_of_memory_ends_with_the_reason() {
    let (_fake, driver) = setup().await;
    let environment = environment("oom");
    driver.start(&environment).await.unwrap();
    let ended = tokio::time::timeout(BOUND, driver.wait(&environment.name))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.end, End::Exited(137));
    assert_eq!(ended.reason.as_deref(), Some("OOMKilled"));
    driver.remove(&environment.name).await.unwrap();
}

/// Waits until the fake holds a Pod that `shows` holds of.
#[cfg(test)]
async fn until_the_pod(fake: &Fake, shows: impl Fn(&Value) -> bool) {
    tokio::time::timeout(BOUND, async {
        while !fake.objects.lock().unwrap().pods.values().any(&shows) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Pod never showed it");
}

#[tokio::test]
#[cfg(test)]
async fn an_image_that_cannot_be_pulled_for_now_keeps_the_start_waiting() {
    let (fake, driver) = setup().await;
    let environment = environment("bad-image");
    let mut start = std::pin::pin!(driver.start(&environment));
    let shown = until_the_pod(&fake, |pod| {
        pod["status"]["containerStatuses"][0]["state"]["waiting"]["reason"] == "ImagePullBackOff"
    });
    tokio::select! {
        started = &mut start => panic!("the start did not wait: {started:?}"),
        () = shown => {}
    }
    let waited = tokio::time::timeout(Duration::from_secs(2), start).await;
    assert!(waited.is_err(), "the start is still waiting: {waited:?}");
    let pod = {
        let objects = fake.objects.lock().unwrap();
        objects.pods.values().next().cloned().unwrap()
    };
    assert_eq!(
        pod["status"]["containerStatuses"][0]["state"]["waiting"]["reason"],
        "ImagePullBackOff"
    );
    driver.remove(&environment.name).await.unwrap();
    assert!(fake.objects.lock().unwrap().sandboxes.is_empty());
}

#[tokio::test]
#[cfg(test)]
async fn an_unschedulable_pod_keeps_the_start_waiting_and_its_removal_deletes_both() {
    let (fake, driver) = setup().await;
    let environment = environment("unschedulable");
    let mut start = std::pin::pin!(driver.start(&environment));
    let shown = until_the_pod(&fake, |pod| {
        pod["status"]["conditions"][0]["reason"] == "Unschedulable"
    });
    tokio::select! {
        started = &mut start => panic!("the start did not wait: {started:?}"),
        () = shown => {}
    }
    let waited = tokio::time::timeout(Duration::from_secs(2), start).await;
    assert!(waited.is_err(), "the start is still waiting: {waited:?}");
    // It was a Pod that waited, not a Sandbox never made.
    let pod = {
        let objects = fake.objects.lock().unwrap();
        objects.pods.values().next().cloned().unwrap()
    };
    assert_eq!(pod["status"]["conditions"][0]["reason"], "Unschedulable");
    driver.remove(&environment.name).await.unwrap();
    let objects = fake.objects.lock().unwrap();
    assert!(objects.sandboxes.is_empty() && objects.secrets.is_empty());
    let kinds: BTreeSet<&str> = objects
        .deleted
        .iter()
        .map(|(kind, _)| kind.as_str())
        .collect();
    assert_eq!(kinds, BTreeSet::from(["Sandbox", "Secret"]));
}

#[tokio::test]
#[cfg(test)]
async fn a_stop_deletes_the_sandbox_and_the_wait_ends_as_stopped() {
    let (fake, driver) = setup().await;
    let environment = environment("runs");
    driver.start(&environment).await.unwrap();
    let waiting = driver.wait(&environment.name);
    tokio::pin!(waiting);
    tokio::select! {
        ended = &mut waiting => panic!("it ended by itself: {ended:?}"),
        () = tokio::time::sleep(Duration::from_millis(300)) => {}
    }
    driver.stop(&environment.name).await.unwrap();
    let ended = tokio::time::timeout(BOUND, waiting).await.unwrap().unwrap();
    assert_eq!(ended.end, End::Stopped);
    assert!(fake.objects.lock().unwrap().sandboxes.is_empty());
    driver.remove(&environment.name).await.unwrap();
    assert!(fake.objects.lock().unwrap().secrets.is_empty());
}

/// Puts a Sandbox and a Secret of the pool `pool` and the environment `environment` in the fake,
/// as another runner would have left them.
#[cfg(test)]
fn left(fake: &Fake, pool: &str, environment: &str) {
    let name = format!("codehub-{environment}-{pool}");
    let labels = json!({POOL_LABEL: pool, ENVIRONMENT_LABEL: environment});
    let object = json!({"metadata": {"name": name, "labels": labels}});
    fake.change(|objects| {
        objects.sandboxes.insert(name.clone(), object.clone());
        objects.secrets.insert(name.clone(), object.clone());
    });
}

/// A server that holds no claim for the runner and says which jobs are held.
struct Server {
    held: Vec<JobId>,
}

#[cfg(test)]
#[async_trait]
impl JobSource for Server {
    async fn claim(&self) -> Result<Option<Job>, SourceError> {
        std::future::pending().await
    }

    async fn heartbeat(&self, _: JobId) -> Result<Heartbeat, SourceError> {
        Ok(Heartbeat::Continue)
    }

    async fn report(&self, _: &Job, _: &Report) -> Result<(), SourceError> {
        Ok(())
    }

    async fn release(&self, _: JobId) -> Result<(), SourceError> {
        Ok(())
    }

    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError> {
        Ok(jobs
            .iter()
            .filter(|job| self.held.contains(job))
            .copied()
            .collect())
    }
}

#[tokio::test]
#[cfg(test)]
async fn the_sweep_removes_what_no_runner_holds_and_leaves_other_pools_and_live_jobs() {
    let (fake, driver) = setup().await;
    left(&fake, "main", "job-1");
    left(&fake, "main", "job-2");
    left(&fake, "other", "job-1");
    left(&fake, "other", "job-3");
    assert_eq!(driver.list().await.unwrap(), ["job-1", "job-2"]);
    let server = Arc::new(Server {
        held: vec![JobId::new(2)],
    });
    let agent = Agent {
        image: Some("succeeds".into()),
        command: "job-agent".into(),
        server: "http://server".into(),
        token_file: None,
    };
    let options = Options {
        mode: Mode::Forever,
        max_jobs: std::num::NonZeroUsize::MIN,
        drain_timeout: Duration::from_secs(1),
        start_timeout: Duration::from_secs(60),
    };
    // The sweep runs at start; the runner is shut down a second after it has removed the one it
    // takes, in which a removal it must not make would show.
    let swept = async {
        tokio::time::timeout(BOUND, async {
            while fake.objects.lock().unwrap().sandboxes.len() > 3 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the sweep removed nothing");
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    runner::core::run(server, Arc::new(driver), &agent, options, swept)
        .await
        .unwrap();
    let objects = fake.objects.lock().unwrap();
    let names: Vec<&str> = objects.sandboxes.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "codehub-job-1-other",
            "codehub-job-2-main",
            "codehub-job-3-other"
        ]
    );
    let secrets: Vec<&str> = objects.secrets.keys().map(String::as_str).collect();
    assert_eq!(secrets, names);
}

#[tokio::test]
#[cfg(test)]
async fn a_list_or_watch_that_fails_for_a_while_during_the_start_is_asked_again() {
    let (fake, driver) = setup().await;
    let environment = environment("runs");
    fake.fail_pods(&[
        Fault::Status(500),
        Fault::Status(429),
        Fault::Cut,
        Fault::Status(410),
    ]);
    tokio::time::timeout(BOUND, driver.start(&environment))
        .await
        .unwrap()
        .unwrap();
    assert!(fake.pod_calls() > 4, "asked again after each fault");
    driver.remove(&environment.name).await.unwrap();
}

#[tokio::test]
#[cfg(test)]
async fn a_list_or_watch_that_fails_for_a_while_during_the_wait_is_asked_again() {
    let (fake, driver) = setup().await;
    let environment = environment("succeeds");
    driver.start(&environment).await.unwrap();
    // The API server restarts while the program runs.
    fake.fail_pods(&[Fault::Cut, Fault::Status(503), Fault::Status(500)]);
    let ended = tokio::time::timeout(BOUND, driver.wait(&environment.name))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.end, End::Exited(0));
    assert_eq!(ended.log, "agent log");
    driver.remove(&environment.name).await.unwrap();
}

#[tokio::test]
#[cfg(test)]
async fn a_refusal_fails_the_wait_at_once() {
    let (fake, driver) = setup().await;
    let environment = environment("runs");
    driver.start(&environment).await.unwrap();
    let calls = fake.pod_calls();
    fake.fail_pods(&[Fault::Status(403)]);
    let error = tokio::time::timeout(BOUND, driver.wait(&environment.name))
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("403"), "{error}");
    assert_eq!(fake.pod_calls(), calls + 1, "not asked again");
    driver.remove(&environment.name).await.unwrap();
}

#[tokio::test]
#[cfg(test)]
async fn a_pod_made_again_ends_the_wait_and_deletes_the_sandbox() {
    let (fake, driver) = setup().await;
    let environment = environment("runs");
    driver.start(&environment).await.unwrap();
    let object = fake
        .objects
        .lock()
        .unwrap()
        .pods
        .keys()
        .next()
        .cloned()
        .unwrap();
    let waiting = driver.wait(&environment.name);
    tokio::pin!(waiting);
    tokio::select! {
        ended = &mut waiting => panic!("it ended by itself: {ended:?}"),
        () = tokio::time::sleep(Duration::from_millis(300)) => {}
    }
    fake.remake_pod(&object);
    let ended = tokio::time::timeout(BOUND, waiting).await.unwrap().unwrap();
    assert_eq!(ended.end, End::Terminated);
    assert!(
        ended
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("made again"),
        "{ended:?}"
    );
    assert!(
        fake.objects
            .lock()
            .unwrap()
            .deleted
            .contains(&("Sandbox".to_owned(), object)),
        "the Sandbox is deleted, so its Pod is not made again"
    );
    driver.remove(&environment.name).await.unwrap();
}

/// A server that hands the runner one job and answers each of its heartbeats with `answer`.
struct OneJob {
    answer: Heartbeat,
    reports: Mutex<Vec<Report>>,
}

#[cfg(test)]
impl OneJob {
    fn answering(answer: Heartbeat) -> Self {
        Self {
            answer,
            reports: Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
#[async_trait]
impl JobSource for OneJob {
    async fn claim(&self) -> Result<Option<Job>, SourceError> {
        Ok(Some(Job {
            id: JobId::new(7),
            token: "job-token".into(),
            heartbeat_interval: Duration::from_secs(1),
            timeout: Duration::from_secs(600),
            organisation: "acme".into(),
            repository: 3,
            kind: runner::job_source::JobKind::Check {
                check: "unit".into(),
                changeset: "sha256:01".into(),
            },
        }))
    }

    async fn heartbeat(&self, _: JobId) -> Result<Heartbeat, SourceError> {
        Ok(self.answer)
    }

    async fn report(&self, _: &Job, report: &Report) -> Result<(), SourceError> {
        self.reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(report.clone());
        Ok(())
    }

    async fn release(&self, _: JobId) -> Result<(), SourceError> {
        Ok(())
    }

    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError> {
        // The runner holds its one job.
        Ok(jobs.to_vec())
    }
}

#[tokio::test]
#[cfg(test)]
async fn a_stop_whose_deletion_failed_is_asked_again_and_the_job_ends_cancelled() {
    let (fake, driver) = setup().await;
    fake.objects.lock().unwrap().delete_faults = 2;
    let server = Arc::new(OneJob::answering(Heartbeat::Stop(
        runner::job_source::StopReason::Cancelled,
    )));
    let agent = Agent {
        image: Some("runs".into()),
        command: "job-agent".into(),
        server: "http://server".into(),
        token_file: Some(PathBuf::from("/run/codehub/job-token")),
    };
    let options = Options {
        mode: Mode::Once,
        max_jobs: std::num::NonZeroUsize::MIN,
        drain_timeout: Duration::from_secs(1),
        start_timeout: Duration::from_secs(60),
    };
    tokio::time::timeout(
        BOUND,
        runner::core::run(
            server.clone(),
            Arc::new(driver),
            &agent,
            options,
            std::future::pending(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let reports = server.reports.lock().unwrap().clone();
    let [report] = reports.try_into().unwrap();
    assert_eq!(report.status, runner::job_source::Status::Cancelled);
    let objects = fake.objects.lock().unwrap();
    assert_eq!(objects.delete_faults, 0, "both failed deletions were asked");
    assert!(objects.sandboxes.is_empty() && objects.secrets.is_empty());
}

#[tokio::test]
#[cfg(test)]
async fn a_job_evicted_past_a_size_limit_is_reported_as_the_executors_end_with_the_kubelets_reason()
{
    let (_fake, driver) = setup().await;
    let server = Arc::new(OneJob::answering(Heartbeat::Continue));
    let agent = Agent {
        image: Some("disk-full".into()),
        command: "job-agent".into(),
        server: "http://server".into(),
        token_file: Some(PathBuf::from("/run/codehub/job-token")),
    };
    let options = Options {
        mode: Mode::Once,
        max_jobs: std::num::NonZeroUsize::MIN,
        drain_timeout: Duration::from_secs(1),
        start_timeout: Duration::from_secs(60),
    };
    tokio::time::timeout(
        BOUND,
        runner::core::run(
            server.clone(),
            Arc::new(driver),
            &agent,
            options,
            std::future::pending(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let reports = server.reports.lock().unwrap().clone();
    let [report] = reports.try_into().unwrap();
    assert_eq!(report.status, runner::job_source::Status::Failed);
    assert!(
        report.output.starts_with(
            "the job agent exited with code 137 (Evicted: Usage of EmptyDir volume \"work\" \
             exceeds the limit \"1Gi\".) without reporting the job"
        ),
        "{}",
        report.output
    );
}

#[tokio::test]
#[cfg(test)]
async fn the_driver_states_container_under_a_configured_runtime_class_and_under_the_default() {
    // No RuntimeClass is verified above `container` at the sandbox-capabilities revision that
    // `docs/architecture/execution.md` §Isolation levels names, whatever its runtime.
    let (_, configured) = setup().await;
    let default = KubernetesDriver::new(
        ApiClient::new("http://127.0.0.1:1", PathBuf::from("/nonexistent"), None).unwrap(),
        Template {
            namespace: NAMESPACE.into(),
            pool: "main".into(),
            runtime_class: None,
            user: 10001,
            resources: Resources {
                cpu: "1".into(),
                memory: "2Gi".into(),
                ephemeral_storage: "10Gi".into(),
            },
            volumes: VolumeLimits::default(),
            placement: Placement::default(),
        },
    )
    .unwrap();
    assert_eq!(configured.isolation(), Isolation::Container);
    assert_eq!(default.isolation(), Isolation::Container);
}
