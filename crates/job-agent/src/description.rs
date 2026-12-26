//! A job as the job API describes it, which is also what a description file holds where the
//! agent runs with no server.

use api_spec::job::{JobDescription, JobFile as WireFile, RunCache as WireRunCache, TransferGrant};

use crate::api::ApiError;
use crate::job::{
    Address, Download, Job, JobChunk, JobFile, JobId, RelativePath, RunCache, RunWork, Secrets,
};

/// The job the description `bytes` holds. Its timeout is not read: the runner enforces it.
pub(crate) fn parse(bytes: &[u8]) -> Result<Job, ApiError> {
    let wire: JobDescription =
        serde_json::from_slice(bytes).map_err(|error| ApiError::Malformed(error.to_string()))?;
    match wire {
        JobDescription::Check {
            id,
            command,
            env,
            outputs,
            caches,
            files,
            ..
        } => Ok(Job {
            id: JobId::new(id),
            env: env.into_iter().collect(),
            outputs: paths(outputs)?,
            caches: paths(caches)?,
            command,
            files: files_of(files)?,
            run: None,
            secrets: Secrets::default(),
            identity: None,
        }),
        JobDescription::Run {
            id,
            command,
            env,
            outputs,
            files,
            add,
            caches,
            ..
        } => {
            let caches = caches_of(caches)?;
            Ok(Job {
                id: JobId::new(id),
                env: env.into_iter().collect(),
                outputs: paths(outputs)?,
                caches: caches.iter().map(|cache| cache.path.clone()).collect(),
                command,
                files: files_of(files)?,
                run: Some(RunWork {
                    add: paths(add)?,
                    caches,
                }),
                secrets: Secrets::default(),
                identity: None,
            })
        }
    }
}

/// The address `text` names.
pub(crate) fn address(text: &str) -> Result<Address, ApiError> {
    text.parse()
        .map_err(|error| ApiError::Malformed(format!("{text:?}: {error}")))
}

fn path(text: &str) -> Result<RelativePath, ApiError> {
    text.parse()
        .map_err(|error| ApiError::Malformed(format!("{text:?}: {error}")))
}

fn paths(texts: Vec<String>) -> Result<Vec<RelativePath>, ApiError> {
    texts.iter().map(|text| path(text)).collect()
}

/// How to fetch what `grant` grants.
fn download(grant: TransferGrant) -> Download {
    Download {
        url: grant.url,
        headers: grant
            .headers
            .into_iter()
            .map(|header| (header.name, header.value))
            .collect(),
    }
}

fn files_of(files: Vec<WireFile>) -> Result<Vec<JobFile>, ApiError> {
    files
        .into_iter()
        .map(|file| {
            let chunks = file
                .chunks
                .into_iter()
                .map(|chunk| {
                    Ok(JobChunk {
                        address: address(&chunk.address)?,
                        download: download(chunk.download),
                    })
                })
                .collect::<Result<_, ApiError>>()?;
            Ok(JobFile {
                path: path(&file.path)?,
                address: address(&file.address)?,
                executable: file.executable,
                symlink: file.symlink,
                download: download(file.download),
                chunked: file.chunked,
                chunks,
            })
        })
        .collect()
}

fn caches_of(caches: Vec<WireRunCache>) -> Result<Vec<RunCache>, ApiError> {
    caches
        .into_iter()
        .map(|cache| {
            Ok(RunCache {
                path: path(&cache.path)?,
                files: files_of(cache.files)?,
            })
        })
        .collect()
}
