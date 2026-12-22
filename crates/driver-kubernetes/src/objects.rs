//! The objects the driver makes for an environment: the agent-sandbox `Sandbox` whose Pod runs
//! its program, and the `Secret` holding its files. Both carry the pool's label and the
//! environment's, by which the driver lists and removes what any runner of the pool made.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use runner::driver::Environment;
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
    let mut volumes = vec![
        json!({"name": "work", "emptyDir": {}}),
        json!({"name": "cache", "emptyDir": {}}),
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
