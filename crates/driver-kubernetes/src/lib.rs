//! The kubernetes driver (ADR 0096): an environment is an agent-sandbox `Sandbox` in the pool's
//! job namespace, its program the one container of the Sandbox's Pod, and its files a `Secret`
//! mounted into it. It implements the driver port of the crate `runner`, and knows nothing of
//! jobs, repositories or changesets: the runner turns a job into an environment.
//!
//! The driver creates the Sandbox and the Secret the Sandbox owns, watches the Pod that
//! agent-sandbox makes of the Sandbox, of the Sandbox's own name, until its program runs and then
//! until it ends, deletes the Sandbox to stop it, and deletes both to remove it. Every object
//! carries the pool's label and the environment's, so that a runner of the pool lists and removes
//! what another left. A list or watch that fails for a reason that passes, such as a cut stream,
//! a busy or restarting API server or a version too old to watch from, is asked again after a
//! pause that grows; the runner's start timeout bounds a start, and the job's deadline, which
//! stops the environment, bounds a wait.

pub mod api;
pub mod objects;
pub mod pod;

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use runner::driver::{Driver, DriverError, End, Ended, Environment, Isolation};
use rustix::rand::{GetRandomFlags, getrandom};
use serde_json::Value;

use crate::api::{ApiClient, ApiError};
use crate::objects::{ENVIRONMENT_LABEL, POOL_LABEL, Template};
use crate::pod::Seen;

/// How long a stopped program has to end after it is asked to, before it is killed: the Pod's
/// termination grace period, in seconds. It exceeds the job agent's own grace for its command.
pub const STOP_GRACE_SECONDS: u64 = 10;

/// What the name of every object the driver makes starts with.
const OBJECT_PREFIX: &str = "codehub-";

/// The characters of an object name's random suffix.
const SUFFIX_CHARACTERS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// The pause before a list or watch that failed for a reason that passes is asked again; each
/// pause after is twice the one before, up to [`RETRY_MOST`].
const RETRY_FIRST: Duration = Duration::from_millis(500);

/// The longest pause between two attempts to list or watch.
const RETRY_MOST: Duration = Duration::from_secs(30);

/// A started environment.
struct Started {
    /// The name of its Sandbox, its Pod and its Secret.
    object: String,
    /// Set once a stop is asked.
    stopped: AtomicBool,
    /// The UID of the first Pod seen of the Sandbox. agent-sandbox makes the Pod again where it is
    /// deleted, and the new one would run the job a second time.
    pod: Mutex<Option<String>>,
}

impl Started {
    fn new(object: String) -> Self {
        Self {
            object,
            stopped: AtomicBool::new(false),
            pod: Mutex::new(None),
        }
    }

    /// What `pod`, the Pod of the Sandbox where any, is to this environment, the first Pod seen
    /// being its own.
    fn found<'a>(&self, pod: Option<&'a Value>) -> Found<'a> {
        let Some(pod) = pod else {
            return Found::Absent;
        };
        let Some(uid) = pod
            .get("metadata")
            .and_then(|metadata| metadata.get("uid"))
            .and_then(Value::as_str)
        else {
            return Found::Pod(pod);
        };
        let mut first = self.pod.lock().unwrap_or_else(PoisonError::into_inner);
        match first.as_deref() {
            None => {
                *first = Some(uid.to_owned());
                Found::Pod(pod)
            }
            Some(first) if first == uid => Found::Pod(pod),
            Some(_) => Found::Replaced,
        }
    }
}

/// What the driver finds of an environment's Pod.
#[derive(Clone, Copy)]
enum Found<'a> {
    /// No Pod of the Sandbox's name.
    Absent,
    /// The environment's own Pod.
    Pod(&'a Value),
    /// Another Pod than the first seen: the environment's own was deleted and made again.
    Replaced,
}

/// How a wait for an environment's end came out.
enum Waited {
    /// Its program ended, so.
    Ended(Ended),
    /// Its Pod is gone with no stop asked.
    Gone,
    /// Its Pod was made again.
    Replaced,
}

/// Starts environments as agent-sandbox `Sandbox`es of one namespace.
pub struct KubernetesDriver {
    api: ApiClient,
    template: Template,
    /// The environments this driver started and has not removed, by name.
    started: Mutex<HashMap<String, Arc<Started>>>,
}

impl KubernetesDriver {
    /// A driver that makes its environments in `template`'s namespace through `api`.
    ///
    /// # Errors
    ///
    /// A description where the pool's name is not a label value, the user is root, a resource or a
    /// size limit is not a quantity, or the PriorityClass's name is empty.
    pub fn new(api: ApiClient, template: Template) -> Result<Self, String> {
        if !objects::valid_label_value(&template.pool) {
            return Err(format!(
                "the pool {:?} is not a Kubernetes label value: at most 63 letters, digits, `-`, \
                 `_` and `.`, starting and ending with a letter or digit",
                template.pool
            ));
        }
        if template.user == 0 {
            return Err("the job's user is root; give a user other than 0".to_owned());
        }
        let resources = &template.resources;
        let volumes = &template.volumes;
        for (what, quantity) in [
            ("CPU", Some(&resources.cpu)),
            ("memory", Some(&resources.memory)),
            ("ephemeral storage", Some(&resources.ephemeral_storage)),
            ("working directory's size limit", volumes.work.as_ref()),
            ("object cache's size limit", volumes.cache.as_ref()),
        ] {
            if let Some(quantity) = quantity
                && !objects::valid_quantity(quantity)
            {
                return Err(format!(
                    "the {what} {quantity:?} is not a Kubernetes quantity such as 500m or 2Gi"
                ));
            }
        }
        if template.placement.priority_class_name.as_deref() == Some("") {
            return Err("the PriorityClass's name is empty; give a name or none".to_owned());
        }
        Ok(Self {
            api,
            template,
            started: Mutex::new(HashMap::new()),
        })
    }

    fn secrets(&self) -> String {
        format!("/api/v1/namespaces/{}/secrets", self.template.namespace)
    }

    fn sandboxes(&self) -> String {
        format!(
            "/apis/{}/namespaces/{}/sandboxes",
            objects::SANDBOX_API_VERSION,
            self.template.namespace
        )
    }

    fn pods(&self) -> String {
        format!("/api/v1/namespaces/{}/pods", self.template.namespace)
    }

    fn get(&self, name: &str) -> Option<Arc<Started>> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    /// Follows the Pod of `started` until `decide` answers for what it finds: it lists the Pod,
    /// then watches it from the list's version, and lists again whenever a watch ends. A list or
    /// watch that fails for a reason that passes is asked again after a pause that grows, without
    /// end: whoever waits bounds it. One that fails for another reason, such as a refusal, fails
    /// at once.
    async fn follow<T>(
        &self,
        started: &Started,
        decide: impl Fn(Found<'_>) -> Option<T> + Send,
    ) -> Result<T, DriverError> {
        let mut pause = RETRY_FIRST;
        loop {
            match self.follow_once(started, &decide).await {
                Ok(Some(decided)) => return Ok(decided),
                // The watch ended, as the API server ends every watch: list again at once.
                Ok(None) => pause = RETRY_FIRST,
                Err(error) if passes(&error) => {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(RETRY_MOST);
                }
                Err(error) => return Err(failed(error)),
            }
        }
    }

    /// One list of the Pod of `started` and one watch from its version, until `decide` answers;
    /// none where the watch ends first.
    async fn follow_once<T>(
        &self,
        started: &Started,
        decide: &(impl Fn(Found<'_>) -> Option<T> + Send),
    ) -> Result<Option<T>, ApiError> {
        let field = format!("metadata.name={}", started.object);
        let query = [("fieldSelector", field.as_str())];
        let list = self.api.list(&self.pods(), &query).await?;
        let pod = list.get("items").and_then(|items| items.get(0));
        if let Some(decided) = decide(started.found(pod)) {
            return Ok(Some(decided));
        }
        let version = list
            .get("metadata")
            .and_then(|metadata| metadata.get("resourceVersion"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut events = self.api.watch(&self.pods(), &query, &version).await?;
        while let Some(event) = events.next_event().await? {
            let object = event.get("object");
            let pod = match event.get("type").and_then(Value::as_str) {
                Some("ADDED" | "MODIFIED") => object,
                Some("DELETED") => None,
                // An error, such as a version too old to watch from: list again.
                _ => return Ok(None),
            };
            if let Some(decided) = decide(started.found(pod)) {
                return Ok(Some(decided));
            }
        }
        Ok(None)
    }

    /// Deletes `object`'s Sandbox and Secret.
    async fn delete(&self, object: &str) -> Result<(), DriverError> {
        let sandbox = self
            .api
            .delete(&format!("{}/{object}", self.sandboxes()))
            .await;
        let secret = self
            .api
            .delete(&format!("{}/{object}", self.secrets()))
            .await;
        sandbox.and(secret).map_err(failed)
    }

    /// The names of the objects at `collection` labelled with `selector`, with the environment each
    /// belongs to.
    async fn labelled(
        &self,
        collection: &str,
        selector: &str,
    ) -> Result<Vec<(String, String)>, DriverError> {
        let list = self
            .api
            .list(collection, &[("labelSelector", selector)])
            .await
            .map_err(failed)?;
        let items = list
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|item| {
                let metadata = item.get("metadata")?;
                let object = metadata.get("name")?.as_str()?.to_owned();
                let environment = metadata
                    .get("labels")?
                    .get(ENVIRONMENT_LABEL)?
                    .as_str()?
                    .to_owned();
                Some((object, environment))
            })
            .collect())
    }

    /// The pool's objects, Sandboxes and Secrets, of the environment `name`, or of every
    /// environment where none.
    async fn pool_objects(&self, name: Option<&str>) -> Result<Vec<(String, String)>, DriverError> {
        let selector = match name {
            Some(name) => format!(
                "{POOL_LABEL}={},{ENVIRONMENT_LABEL}={name}",
                self.template.pool
            ),
            None => format!("{POOL_LABEL}={}", self.template.pool),
        };
        let mut found = self.labelled(&self.sandboxes(), &selector).await?;
        found.extend(self.labelled(&self.secrets(), &selector).await?);
        Ok(found)
    }
}

#[async_trait]
impl Driver for KubernetesDriver {
    /// A container of its own; a RuntimeClass that gives more is not stated higher until its
    /// capabilities are checked (issue #381 step 4).
    fn isolation(&self) -> Isolation {
        Isolation::Container
    }

    /// Creates the environment's Sandbox and the Secret it owns, and returns once the Pod's
    /// program runs, or has already ended. A Pod that waits for a place or for its image, which a
    /// registry may fail to give for a while, keeps the start waiting, so the runner's start
    /// timeout decides; one whose image name is not valid, or whose container cannot be made,
    /// fails the start with the kubelet's reason, and so does a Pod made again before its program
    /// ran.
    async fn start(&self, environment: &Environment) -> Result<(), DriverError> {
        if !objects::valid_name(&environment.name) {
            return Err(DriverError::Environment(std::io::Error::other(format!(
                "the environment name {:?} is not lowercase letters, digits and `-` of at most 48",
                environment.name
            ))));
        }
        if self.get(&environment.name).is_some() {
            return Err(DriverError::Environment(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("environment {} is already started", environment.name),
            )));
        }
        let object = format!(
            "{OBJECT_PREFIX}{}-{}",
            environment.name,
            suffix().map_err(DriverError::Environment)?
        );
        let sandbox = objects::sandbox(&self.template, &object, environment)
            .map_err(|unfit| DriverError::Start(std::io::Error::other(unfit.0)))?;
        // Recorded before anything is made, so that a start abandoned halfway is removed whole.
        let started = Arc::new(Started::new(object.clone()));
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(environment.name.clone(), Arc::clone(&started));
        let made = self
            .api
            .create(&self.sandboxes(), &sandbox)
            .await
            .map_err(failed)?;
        // The Pod waits for the Secret it mounts, which follows the Sandbox at once.
        let owner = made
            .get("metadata")
            .and_then(|metadata| metadata.get("uid"))
            .and_then(Value::as_str);
        if let Some(secret) = objects::secret(&self.template, &object, owner, environment) {
            self.api
                .create(&self.secrets(), &secret)
                .await
                .map_err(failed)?;
        }
        let ran = self
            .follow(&started, |found| match found {
                Found::Absent => None,
                Found::Replaced => Some(Err(format!(
                    "the Pod {object} was made again before its program ran"
                ))),
                Found::Pod(pod) => match pod::seen(pod) {
                    Seen::Waiting => None,
                    Seen::Running | Seen::Ended(_) => Some(Ok(())),
                    Seen::Failed(reason) => Some(Err(reason)),
                },
            })
            .await?;
        ran.map_err(|reason| DriverError::Start(std::io::Error::other(reason)))
    }

    /// Follows the Pod until its program ends, and returns how, with the container's termination
    /// message as the log: the end of its output where it failed. A Pod gone after a stop, or
    /// ended after one, ended as stopped. A Pod other than the first seen means the first was
    /// deleted and agent-sandbox made it again, to run the job a second time: the Sandbox is
    /// deleted, and the environment ended as terminated.
    async fn wait(&self, name: &str) -> Result<Ended, DriverError> {
        let started = self
            .get(name)
            .ok_or_else(|| DriverError::Unknown(name.to_owned()))?;
        let stopped = || started.stopped.load(Ordering::SeqCst);
        let stopped_end = || Ended {
            end: End::Stopped,
            reason: None,
            log: String::new(),
        };
        let waited = self
            .follow(&started, |found| match found {
                Found::Absent | Found::Replaced if stopped() => Some(Waited::Ended(stopped_end())),
                Found::Absent => Some(Waited::Gone),
                Found::Replaced => Some(Waited::Replaced),
                Found::Pod(pod) => match pod::seen(pod) {
                    Seen::Ended(_) if stopped() => Some(Waited::Ended(stopped_end())),
                    Seen::Ended(ended) => Some(Waited::Ended(ended)),
                    Seen::Failed(reason) => Some(Waited::Ended(Ended {
                        end: End::Terminated,
                        reason: Some(reason),
                        log: String::new(),
                    })),
                    Seen::Waiting | Seen::Running => None,
                },
            })
            .await?;
        match waited {
            Waited::Ended(ended) => Ok(ended),
            Waited::Gone => Err(DriverError::Environment(std::io::Error::other(format!(
                "the Pod {} is gone",
                started.object
            )))),
            Waited::Replaced => {
                // The removal that follows deletes it again where this fails.
                let _ = self
                    .api
                    .delete(&format!("{}/{}", self.sandboxes(), started.object))
                    .await;
                Ok(Ended {
                    end: End::Terminated,
                    reason: Some(format!(
                        "the Pod {} was deleted and made again, which would run the job twice",
                        started.object
                    )),
                    log: String::new(),
                })
            }
        }
    }

    /// Deletes the Sandbox, which ends its Pod: the program is sent `SIGTERM`, and killed after
    /// the Pod's grace period.
    async fn stop(&self, name: &str) -> Result<(), DriverError> {
        let Some(started) = self.get(name) else {
            return Ok(());
        };
        started.stopped.store(true, Ordering::SeqCst);
        self.api
            .delete(&format!("{}/{}", self.sandboxes(), started.object))
            .await
            .map_err(failed)
    }

    /// The environments of the pool's Sandboxes and Secrets, whichever runner made them.
    async fn list(&self) -> Result<Vec<String>, DriverError> {
        let names: BTreeSet<String> = self
            .pool_objects(None)
            .await?
            .into_iter()
            .map(|(_, environment)| environment)
            .collect();
        Ok(names.into_iter().collect())
    }

    /// Deletes the environment's Sandbox and Secret: those this driver made by their name, and
    /// otherwise those of the pool labelled with the environment's name.
    async fn remove(&self, name: &str) -> Result<(), DriverError> {
        let started = self
            .started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        if let Some(started) = started {
            return self.delete(&started.object).await;
        }
        let objects: BTreeSet<String> = self
            .pool_objects(Some(name))
            .await?
            .into_iter()
            .map(|(object, _)| object)
            .collect();
        for object in objects {
            self.delete(&object).await?;
        }
        Ok(())
    }
}

/// Whether a call that failed so may succeed when asked again: the API server could not be reached
/// or its answer broke off, it is busy or failing, or the version watched from is too old.
fn passes(error: &ApiError) -> bool {
    match error {
        ApiError::Transport(_) | ApiError::Malformed(_) => true,
        ApiError::Status(status, _) => *status == 410 || *status == 429 || *status >= 500,
        ApiError::Token(_) => false,
    }
}

/// A failed call to the API server, as a driver error.
fn failed(error: ApiError) -> DriverError {
    DriverError::Environment(std::io::Error::other(error.to_string()))
}

/// Five random characters that keep apart the objects of two claims of one environment, such as
/// a job taken again while the objects of its first claim are still being deleted.
fn suffix() -> std::io::Result<String> {
    let mut bytes = [0_u8; 5];
    let mut filled = 0;
    while filled < bytes.len() {
        let rest = bytes.get_mut(filled..).unwrap_or_default();
        filled += getrandom(rest, GetRandomFlags::empty()).map_err(std::io::Error::from)?;
    }
    Ok(bytes
        .iter()
        .map(|byte| {
            let at = usize::from(*byte) % SUFFIX_CHARACTERS.len();
            char::from(SUFFIX_CHARACTERS.get(at).copied().unwrap_or(b'x'))
        })
        .collect())
}
