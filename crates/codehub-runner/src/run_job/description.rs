//! A job as the job API describes it, which is also what the description file of
//! `check-executor` holds.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use crate::http_source::{WireFile, WireRunCache, address, wire_caches, wire_files, wire_paths};
use crate::job_source::{Address, Job, JobId, RunWork, SourceError};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireDescription {
    Check {
        id: u64,
        command: String,
        env: BTreeMap<String, String>,
        outputs: Vec<String>,
        caches: Vec<String>,
        files: Vec<WireFile>,
    },
    Run {
        id: u64,
        command: String,
        env: BTreeMap<String, String>,
        add: Vec<String>,
        outputs: Vec<String>,
        files: Vec<WireFile>,
        caches: Vec<WireRunCache>,
    },
}

fn named<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, SourceError> {
    env.get(name)
        .map(String::as_str)
        .ok_or_else(|| SourceError::Malformed(format!("the description's env has no {name}")))
}

/// The job the description `bytes` holds. Its timeout is not read: the runner enforces it.
pub(super) fn parse(bytes: &[u8]) -> Result<Job, SourceError> {
    let wire: WireDescription =
        serde_json::from_slice(bytes).map_err(|error| SourceError::Malformed(error.to_string()))?;
    match wire {
        WireDescription::Check {
            id,
            command,
            env,
            outputs,
            caches,
            files,
        } => Ok(Job {
            id: JobId::new(id),
            organisation: named(&env, "CODEHUB_ORGANISATION")?.to_owned(),
            repository: named(&env, "CODEHUB_REPOSITORY")?
                .parse()
                .map_err(|error| {
                    SourceError::Malformed(format!("CODEHUB_REPOSITORY is no number: {error}"))
                })?,
            changeset: address(named(&env, "CODEHUB_CHANGESET")?)?,
            check: named(&env, "CODEHUB_CHECK")?.to_owned(),
            folder: named(&env, "CODEHUB_FOLDER")?.to_owned(),
            outputs: wire_paths(outputs)?,
            caches: wire_paths(caches)?,
            command,
            heartbeat_interval: Duration::ZERO,
            files: wire_files(files)?,
            run: None,
        }),
        WireDescription::Run {
            id,
            command,
            env,
            add,
            outputs,
            files,
            caches,
        } => {
            // A workspace with no base has no changeset; the zero address stands for it.
            let changeset = match env.get("CODEHUB_CHANGESET") {
                Some(text) => address(text)?,
                None => Address::new([0; 32]),
            };
            let caches = wire_caches(caches)?;
            Ok(Job {
                id: JobId::new(id),
                organisation: String::new(),
                repository: 0,
                changeset,
                check: String::new(),
                folder: String::new(),
                outputs: wire_paths(outputs)?,
                caches: caches.iter().map(|cache| cache.path.clone()).collect(),
                command,
                heartbeat_interval: Duration::ZERO,
                files: wire_files(files)?,
                run: Some(RunWork {
                    draft: named(&env, "CODEHUB_DRAFT")?.to_owned(),
                    add: wire_paths(add)?,
                    env: env.into_iter().collect(),
                    caches,
                }),
            })
        }
    }
}
