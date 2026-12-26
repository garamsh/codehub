//! The objects the driver makes for an environment: the agent-sandbox `Sandbox` whose Pod runs
//! its program, and the `Secret` holding its files. Both carry the pool's label and the
//! environment's, by which the driver lists and removes what any runner of the pool made.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use runner::driver::Environment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The API group and version of agent-sandbox's `Sandbox` (agent-sandbox v1.0.14).
pub const SANDBOX_API_VERSION: &str = "agents.x-k8s.io/v1beta1";

/// The label naming the pool whose runners made an object.
pub const POOL_LABEL: &str = "codehub.garam.sh/pool";

/// The label naming the environment an object belongs to.
pub const ENVIRONMENT_LABEL: &str = "codehub.garam.sh/environment";

/// The label naming what made an object.
pub const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";

/// The value of [`MANAGED_BY_LABEL`].
pub const MANAGED_BY: &str = "codehub-runner";

/// The name of the container that runs the environment's program.
pub const CONTAINER: &str = "job-agent";

/// Where the program runs: an empty directory of its own.
pub const WORK_DIR: &str = "/codehub/work";

/// Where the object cache is, which the program is given in `CODEHUB_CACHE_DIR`: a volume of the
/// environment's own (issue #447 item 19).
pub const CACHE_DIR: &str = "/codehub/cache";

/// The longest environment name the driver takes, so that an object's name, with its prefix and
/// suffix, stays a DNS label of at most 63 characters.
const MOST_NAME: usize = 48;

/// Whether `name` may name an environment: lowercase letters, digits and `-`, starting and ending
/// with a letter or digit, at most [`MOST_NAME`] characters.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MOST_NAME
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Whether `value` may be a label's value: at most 63 letters, digits, `-`, `_` and `.`, starting
/// and ending with a letter or digit.
#[must_use]
pub fn valid_label_value(value: &str) -> bool {
    let edge = |byte: Option<u8>| byte.is_some_and(|byte| byte.is_ascii_alphanumeric());
    value.len() <= 63
        && edge(value.bytes().next())
        && edge(value.bytes().last())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Whether `quantity` is a Kubernetes quantity of a resource: a decimal number with an optional
/// fraction and an optional decimal (`m`, `k`, `M`, `G`, `T`, `P`, `E`) or binary (`Ki` to `Ei`)
/// suffix.
#[must_use]
pub fn valid_quantity(quantity: &str) -> bool {
    let number = [
        "Ki", "Mi", "Gi", "Ti", "Pi", "Ei", "m", "k", "M", "G", "T", "P", "E",
    ]
    .iter()
    .find_map(|suffix| quantity.strip_suffix(suffix))
    .unwrap_or(quantity);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, "0"));
    !whole.is_empty()
        && !fraction.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.bytes().all(|byte| byte.is_ascii_digit())
}

/// The resources each environment's Pod asks for, which are also its limits, so that the Pod is
/// in the Guaranteed class: never squeezed by its neighbours and not the first evicted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Resources {
    /// CPU, as a quantity such as `1` or `500m`.
    pub cpu: String,
    /// Memory, as a quantity such as `2Gi`.
    pub memory: String,
    /// Ephemeral storage, the working directory and the object cache included, as a quantity.
    pub ephemeral_storage: String,
}

/// The labels a node must carry to run each environment's Pod, its `nodeSelector`, read from a
/// JSON object of strings.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeSelector(pub BTreeMap<String, String>);

impl FromStr for NodeSelector {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(text)
            .map_err(|error| format!("not a JSON object of label names to values: {error}"))
    }
}

/// One toleration of a taint, as a Pod's `tolerations` lists it. The API server checks the
/// values when it takes the Sandbox.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Toleration {
    /// The taint's key; every key where absent, with the operator `Exists`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// How the key and the value are matched: `Equal` or `Exists`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// The value the taint's value equals, for `Equal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The taint's effect it tolerates; every effect where absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// For `NoExecute`, how long the Pod stays on a node after the taint is added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toleration_seconds: Option<i64>,
}

/// The taints each environment's Pod tolerates, read from a JSON array of tolerations.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Tolerations(pub Vec<Toleration>);

impl FromStr for Tolerations {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(text).map_err(|error| {
            format!(
                "not a JSON array of tolerations (key, operator, value, effect, \
                 tolerationSeconds): {error}"
            )
        })
    }
}

/// Which nodes each environment's Pod is drawn to and which Pods it is placed near or kept apart
/// from, its `affinity`, read from a JSON object holding only Kubernetes' three kinds of it. The
/// API server checks what each holds when it takes the Sandbox.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Affinity {
    /// The Pod's `nodeAffinity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_affinity: Option<Value>,
    /// The Pod's `podAffinity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_affinity: Option<Value>,
    /// The Pod's `podAntiAffinity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_anti_affinity: Option<Value>,
}

impl Affinity {
    /// Whether it holds none of the three, so that the Pod is given no `affinity`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.node_affinity.is_none()
            && self.pod_affinity.is_none()
            && self.pod_anti_affinity.is_none()
    }
}

impl FromStr for Affinity {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let explain = |error: serde_json::Error| {
            format!("not a JSON object of nodeAffinity, podAffinity and podAntiAffinity: {error}")
        };
        // Read as an object first: a struct would also take a JSON array, field by field.
        let object: serde_json::Map<String, Value> = serde_json::from_str(text).map_err(explain)?;
        serde_json::from_value(Value::Object(object)).map_err(explain)
    }
}

/// Where each environment's Pod is scheduled and at what priority. What is empty is left out of
/// the Pod, so that the cluster's defaults hold.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Placement {
    /// The labels of the nodes it may run on.
    pub node_selector: NodeSelector,
    /// The taints it tolerates.
    pub tolerations: Tolerations,
    /// The PriorityClass it is scheduled and preempted by.
    pub priority_class_name: Option<String>,
    /// The nodes it is drawn to and the Pods it is placed near or kept apart from.
    pub affinity: Affinity,
}

/// The most each of an environment's two empty directories holds, as quantities. Where one is
/// absent, only the Pod's ephemeral storage bounds it; past one, the kubelet evicts the Pod.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct VolumeLimits {
    /// The working directory's.
    pub work: Option<String>,
    /// The object cache's.
    pub cache: Option<String>,
}

/// What every environment of a driver shares.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Template {
    /// The namespace of the pool's jobs.
    pub namespace: String,
    /// The pool's label value.
    pub pool: String,
    /// The RuntimeClass the Pod runs under, where one is configured.
    pub runtime_class: Option<String>,
    /// The non-root user and group the program runs as, which also owns its files.
    pub user: u32,
    /// The resources of each Pod.
    pub resources: Resources,
    /// The size limits of each Pod's working directory and object cache.
    pub volumes: VolumeLimits,
    /// Where each Pod runs.
    pub placement: Placement,
}

/// The labels of `environment`'s objects.
#[must_use]
pub fn labels(template: &Template, environment: &str) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        (MANAGED_BY_LABEL, MANAGED_BY.to_owned()),
        (POOL_LABEL, template.pool.clone()),
        (ENVIRONMENT_LABEL, environment.to_owned()),
    ])
}

/// The key of the `index`th file in the Secret.
fn file_key(index: usize) -> String {
    format!("file-{index}")
}

/// The `Secret` named `object` holding `environment`'s files, one key each, or none where it has
/// no file. Where `owner`, the UID of the Sandbox of the same name, is given, the Secret is the
/// Sandbox's, and the garbage collector deletes it with the Sandbox where no runner does.
#[must_use]
pub fn secret(
    template: &Template,
    object: &str,
    owner: Option<&str>,
    environment: &Environment,
) -> Option<Value> {
    if environment.files.is_empty() {
        return None;
    }
    let data: BTreeMap<String, String> = environment
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| (file_key(index), STANDARD.encode(&file.bytes)))
        .collect();
    let mut secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": object,
            "namespace": template.namespace,
            "labels": labels(template, &environment.name),
        },
        "type": "Opaque",
        "immutable": true,
        "data": data,
    });
    if let (Some(uid), Some(metadata)) = (owner, secret.get_mut("metadata")) {
        metadata["ownerReferences"] = json!([{
            "apiVersion": SANDBOX_API_VERSION,
            "kind": "Sandbox",
            "name": object,
            "uid": uid,
        }]);
    }
    Some(secret)
}

/// Why an environment cannot be made into a `Sandbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfit(pub String);

/// The `Sandbox` named `object` whose Pod runs `environment`'s program from its image, with its
/// variables, its files mounted from the Secret of the same name, read-only at their directories,
/// an empty working directory and an empty object cache.
///
/// # Errors
///
/// [`Unfit`] where the environment names no image or no program, or a file that is not under a
/// directory.
pub fn sandbox(
    template: &Template,
    object: &str,
    environment: &Environment,
) -> Result<Value, Unfit> {
    let image = environment
        .image
        .as_deref()
        .ok_or_else(|| Unfit("the environment names no image".to_owned()))?;
    if environment.command.is_empty() {
        return Err(Unfit("the environment names no program".to_owned()));
    }
    let mut variables: Vec<Value> = environment
        .variables
        .iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    variables.push(json!({"name": "CODEHUB_CACHE_DIR", "value": CACHE_DIR}));
    let mut mounts = vec![
        json!({"name": "work", "mountPath": WORK_DIR}),
        json!({"name": "cache", "mountPath": CACHE_DIR}),
    ];
    let empty = |limit: &Option<String>| match limit {
        Some(limit) => json!({"sizeLimit": limit}),
        None => json!({}),
    };
    let mut volumes = vec![
        json!({"name": "work", "emptyDir": empty(&template.volumes.work)}),
        json!({"name": "cache", "emptyDir": empty(&template.volumes.cache)}),
    ];
    // One volume per directory holding files, each projecting its files' keys of the Secret.
    let mut directories: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (index, file) in environment.files.iter().enumerate() {
        let (Some(directory), Some(name)) = (file.path.parent(), file.path.file_name()) else {
            return Err(Unfit(format!(
                "the file {} is not under a directory",
                file.path.display()
            )));
        };
        if !file.path.is_absolute() || directory == Path::new("/") {
            return Err(Unfit(format!(
                "the file {} is not under a directory",
                file.path.display()
            )));
        }
        directories
            .entry(directory.display().to_string())
            .or_default()
            .push(json!({
                "key": file_key(index),
                "path": name.to_string_lossy(),
                "mode": file.mode,
            }));
    }
    for (index, (directory, items)) in directories.into_iter().enumerate() {
        let volume = format!("files-{index}");
        mounts.push(json!({"name": volume, "mountPath": directory, "readOnly": true}));
        volumes.push(json!({
            "name": volume,
            "secret": {"secretName": object, "items": items},
        }));
    }
    let labels = labels(template, &environment.name);
    let resources = json!({
        "cpu": template.resources.cpu,
        "memory": template.resources.memory,
        "ephemeral-storage": template.resources.ephemeral_storage,
    });
    let mut pod = json!({
        "restartPolicy": "Never",
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "terminationGracePeriodSeconds": crate::STOP_GRACE_SECONDS,
        "securityContext": {
            "runAsNonRoot": true,
            "runAsUser": template.user,
            "runAsGroup": template.user,
            "fsGroup": template.user,
            "seccompProfile": {"type": "RuntimeDefault"},
        },
        "containers": [{
            "name": CONTAINER,
            "image": image,
            "command": environment.command,
            "env": variables,
            "workingDir": WORK_DIR,
            "terminationMessagePolicy": "FallbackToLogsOnError",
            "resources": {"requests": resources, "limits": resources},
            "volumeMounts": mounts,
            "securityContext": {
                "runAsNonRoot": true,
                "allowPrivilegeEscalation": false,
                "capabilities": {"drop": ["ALL"]},
            },
        }],
        "volumes": volumes,
    });
    if let Some(spec) = pod.as_object_mut() {
        if let Some(class) = &template.runtime_class {
            spec.insert("runtimeClassName".to_owned(), json!(class));
        }
        let placement = &template.placement;
        if !placement.node_selector.0.is_empty() {
            spec.insert("nodeSelector".to_owned(), json!(placement.node_selector));
        }
        if !placement.tolerations.0.is_empty() {
            spec.insert("tolerations".to_owned(), json!(placement.tolerations));
        }
        if let Some(class) = &placement.priority_class_name {
            spec.insert("priorityClassName".to_owned(), json!(class));
        }
        if !placement.affinity.is_empty() {
            spec.insert("affinity".to_owned(), json!(placement.affinity));
        }
        // The cluster ends a Pod past its deadline, whether or not a runner still watches it.
        if let Some(deadline) = environment.deadline {
            spec.insert(
                "activeDeadlineSeconds".to_owned(),
                json!(deadline.as_secs().max(1)),
            );
        }
    }
    Ok(json!({
        "apiVersion": SANDBOX_API_VERSION,
        "kind": "Sandbox",
        "metadata": {
            "name": object,
            "namespace": template.namespace,
            "labels": labels,
        },
        "spec": {
            "podTemplate": {
                "metadata": {"labels": labels},
                "spec": pod,
            },
        },
    }))
}

#[cfg(test)]
mod tests;
