//! The bodies of the job API under `/v1/job/` as Rust types (ADR 0090, issue #447 item 17), one
//! for each schema of [`crate::JOB_OPENAPI`] that a job's agent reads or sends. A job agent
//! depends on this module alone of codehub; addresses stay text here, and the agent checks them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The path of a job's description, under the server's base URL.
#[must_use]
pub fn describe_path(job: u64) -> String {
    format!("/v1/job/{job}")
}

/// The path that grants a job's uploads.
#[must_use]
pub fn uploads_path(job: u64) -> String {
    format!("/v1/job/{job}/uploads")
}

/// The path that accepts a job's uploads.
#[must_use]
pub fn accept_path(job: u64) -> String {
    format!("/v1/job/{job}/uploads/accept")
}

/// The path that registers a job's file above 8 MiB (ADR 0126).
#[must_use]
pub fn files_path(job: u64) -> String {
    format!("/v1/job/{job}/uploads/files")
}

/// The path that answers where a job's registered file `file` stands, holding the read up to
/// `wait` seconds while it is pending.
#[must_use]
pub fn file_path(job: u64, file: &str, wait: u64) -> String {
    format!("/v1/job/{job}/uploads/files/{file}?wait={wait}")
}

/// The path that takes a job's report.
#[must_use]
pub fn result_path(job: u64) -> String {
    format!("/v1/job/{job}/result")
}

/// The path that hands a trusted job its repository's secrets.
#[must_use]
pub fn secrets_path(job: u64) -> String {
    format!("/v1/job/{job}/secrets")
}

/// The path that issues a check's job its identity token.
#[must_use]
pub fn identity_token_path(job: u64) -> String {
    format!("/v1/job/{job}/identity-token")
}

/// `TransferGrant`: a presigned request to the object store.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct TransferGrant {
    /// Where to send the request.
    pub url: String,
    /// `GET` or `PUT`.
    pub method: String,
    /// The headers to send with it.
    pub headers: Vec<Header>,
    /// When the grant lapses, in seconds since 1970-01-01T00:00:00Z.
    pub expires_at: u64,
}

/// One header of a [`TransferGrant`].
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Header {
    /// The header's name.
    pub name: String,
    /// Its value.
    pub value: String,
}

/// `JobFile`: a file the job's command starts with.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct JobFile {
    /// Where the file goes, relative to the job's directory.
    pub path: String,
    /// The SHA-256 address of its bytes, or of its chunk list where it is chunked.
    pub address: String,
    /// Its size in bytes.
    pub size: u64,
    /// Whether it is executable.
    pub executable: bool,
    /// Whether it is a symbolic link (ADR 0107), whose target is the object at `address`.
    #[serde(default)]
    pub symlink: bool,
    /// How to fetch the object at `address`.
    pub download: TransferGrant,
    /// Whether the file is stored as chunks (ADR 0082), `address` then being its chunk list's.
    #[serde(default)]
    pub chunked: bool,
    /// The chunks of a chunked file, in file order; empty for a file stored whole.
    #[serde(default)]
    pub chunks: Vec<FileChunk>,
}

/// `FileChunk`: one chunk of a chunked file, with how to fetch it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct FileChunk {
    /// The SHA-256 address of its bytes.
    pub address: String,
    /// How to fetch its bytes.
    pub download: TransferGrant,
}

/// `RunCache`: a cache path of a run and the files of its ref's tree.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RunCache {
    /// The cache path, relative to the repository root.
    pub path: String,
    /// The files under it, each relative to the cache path.
    pub files: Vec<JobFile>,
}

/// `JobDescription`: a held job as its agent is told of it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobDescription {
    /// A check's job.
    Check {
        /// The job's number.
        id: u64,
        /// The command, run under `/bin/sh -c`.
        command: String,
        /// The timeout, in seconds.
        timeout: u64,
        /// The `CODEHUB_*` values of the command.
        env: BTreeMap<String, String>,
        /// The paths whose files the command leaves as outputs.
        outputs: Vec<String>,
        /// The cache paths.
        caches: Vec<String>,
        /// The files the command starts with.
        files: Vec<JobFile>,
    },
    /// A run's job.
    Run {
        /// The job's number.
        id: u64,
        /// The command, run under `/bin/sh -c`.
        command: String,
        /// The timeout, in seconds.
        timeout: u64,
        /// The `CODEHUB_*` values of the command.
        env: BTreeMap<String, String>,
        /// The paths whose files the command leaves as outputs.
        outputs: Vec<String>,
        /// The files the command starts with.
        files: Vec<JobFile>,
        /// Paths whose new files are written back even where no file was sent there.
        add: Vec<String>,
        /// The run's caches with their files.
        caches: Vec<RunCache>,
    },
}

/// `Upload`: an object an agent asks to upload.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Upload {
    /// The object's address.
    pub address: String,
    /// Its size in bytes.
    pub size: u64,
}

/// `JobUploads`: the objects an agent asks to upload.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct JobUploads {
    /// The objects.
    pub files: Vec<Upload>,
}

/// `UploadGrants`: what the job holds or was sent of the asked objects, and a grant of an upload
/// of its own for each other (ADR 0113).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct UploadGrants {
    /// The grants.
    pub grants: Vec<UploadGrant>,
    /// The addresses of the asked objects the job holds or was sent, which need no upload.
    pub held: Vec<String>,
}

/// One grant of [`UploadGrants`].
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct UploadGrant {
    /// The object's address.
    pub address: String,
    /// The upload's own id, which its acceptance names.
    pub upload: String,
    /// How to upload it.
    pub grant: TransferGrant,
}

/// `JobAcceptance`: the uploads a job asks the server to accept, at most 1,000 at once.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct JobAcceptance {
    /// The uploads' ids.
    pub uploads: Vec<String>,
}

/// `UploadAcceptance`: each upload asked about, accepted or missing.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct UploadAcceptance {
    /// The uploads accepted, whose objects the job now holds.
    pub accepted: Vec<String>,
    /// The uploads not accepted: no bytes arrived, or they do not match the grant.
    pub missing: Vec<String>,
}

/// `JobFileRegistration`: a file above 8 MiB a job registers, for the `worker` to name.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct JobFileRegistration {
    /// The file's size in bytes, which the chunks add up to.
    pub size: u64,
    /// Its chunks, in file order.
    pub chunks: Vec<Upload>,
}

/// `RegisteredFile`: where a registered file stands.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RegisteredFile {
    /// The registration's id.
    pub id: String,
    /// `missing`, `pending`, `accepted` or `refused`.
    pub state: RegisteredState,
    /// The chunks missing, where it is missing.
    pub missing: Vec<String>,
    /// Why it was refused, where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Where a registered file stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegisteredState {
    /// Chunks are missing: upload them and register again.
    Missing,
    /// The `worker` has yet to name it.
    Pending,
    /// Named and held: it may be recorded.
    Accepted,
    /// It can never be named, however often it is registered again with the same size.
    Refused,
}

/// `End`: how the command ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum End {
    /// It exited with this code.
    Exited {
        /// The exit code.
        code: i32,
    },
    /// The signal of this number ended it.
    Signalled {
        /// The signal's number.
        signal: u8,
    },
    /// It never started.
    NotStarted,
}

/// `ProducedFile`: a file the command left, uploaded and accepted, or sent.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ProducedFile {
    /// Where the file is in the repository, from the root.
    pub path: String,
    /// Its address: of its bytes, or of its chunk list where it is chunked.
    pub address: String,
    /// Whether it is executable.
    pub executable: bool,
    /// Whether it is stored as chunks (ADR 0082).
    #[serde(default)]
    pub chunked: bool,
}

/// `RunStream`: one of a run's output streams, uploaded and accepted, or sent.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RunStream {
    /// Its address.
    pub address: String,
    /// Whether it was cut at the 64 MiB bound.
    pub cut: bool,
}

/// `RunChange`: a file a run's command changed.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RunChange {
    /// The file's path.
    pub path: String,
    /// `regular`, `executable` or `deleted`.
    pub kind: ChangeKind,
    /// The new content's address; none where the file was deleted.
    pub address: Option<String>,
    /// Whether the new content is stored as chunks (ADR 0082); false where the file was deleted.
    #[serde(default)]
    pub chunked: bool,
}

/// The kind of a [`RunChange`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Written as a regular file.
    Regular,
    /// Written as an executable file.
    Executable,
    /// Deleted.
    Deleted,
}

/// `ObjectCounts`: how many of a job's objects were fetched and how many were already held.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct ObjectCounts {
    /// Objects fetched from the store.
    pub downloaded: u64,
    /// Objects already held.
    pub from_cache: u64,
}

/// `AgentCheckReport`: an agent's report of a check's job.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AgentCheckReport {
    /// How the command ended.
    pub end: End,
    /// The end of the command's output.
    pub output_tail: String,
    /// The files it left under the outputs, uploaded and accepted, or sent.
    #[serde(default)]
    pub outputs: Vec<ProducedFile>,
    /// The files it left under the caches, uploaded and accepted, or sent.
    #[serde(default)]
    pub caches: Vec<ProducedFile>,
}

/// `AgentRunReport`: an agent's report of a run's job.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AgentRunReport {
    /// How the command ended.
    pub end: End,
    /// Its standard output; none where it never started.
    pub stdout: Option<RunStream>,
    /// Its standard error; none where it never started.
    pub stderr: Option<RunStream>,
    /// How many objects were fetched and how many already held.
    pub objects: ObjectCounts,
    /// The files it left under the outputs.
    pub outputs: Vec<ProducedFile>,
    /// The files it left under the cache paths.
    pub caches: Vec<ProducedFile>,
    /// What it changed.
    pub changes: Vec<RunChange>,
    /// Paths that hold anything other than a regular file.
    pub refused: Vec<String>,
}

/// `JobSecret`: one of the repository's job secrets, which the agent passes to the command as the
/// environment variable `name`. Its `Debug` shows no value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSecret {
    /// The secret's name.
    pub name: String,
    /// Its value.
    pub value: String,
}

impl std::fmt::Debug for JobSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobSecret")
            .field("name", &self.name)
            .field("value", &"redacted")
            .finish()
    }
}

/// `JobSecrets`: a trusted job's repository's secrets, in name order.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct JobSecrets {
    /// The secrets.
    pub secrets: Vec<JobSecret>,
}

/// `JobIdentityToken`: a check's job's identity token. Its `Debug` shows no token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobIdentityToken {
    /// The JWT.
    pub token: String,
}

impl std::fmt::Debug for JobIdentityToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobIdentityToken")
            .field("token", &"redacted")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::*;

    fn schema(name: &str) -> Value {
        let spec: Value = serde_json::from_str(crate::JOB_OPENAPI).unwrap();
        spec["components"]["schemas"][name].clone()
    }

    fn fields(value: &Value) -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    /// The properties a schema names, and those it requires.
    fn properties(schema: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
        let required = schema["required"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        (fields(&schema["properties"]), required)
    }

    fn grant() -> TransferGrant {
        TransferGrant {
            url: "https://store.example/o".to_owned(),
            method: "GET".to_owned(),
            headers: vec![Header {
                name: "x".to_owned(),
                value: "y".to_owned(),
            }],
            expires_at: 1,
        }
    }

    /// Each type serialises to exactly the properties its schema names.
    #[test]
    fn has_the_fields_of_the_job_api_schemas() {
        let file = JobFile {
            path: "a".to_owned(),
            address: "sha256:0".to_owned(),
            size: 1,
            executable: false,
            symlink: false,
            download: grant(),
            chunked: true,
            chunks: vec![FileChunk {
                address: "sha256:1".to_owned(),
                download: grant(),
            }],
        };
        let produced = ProducedFile {
            path: "a".to_owned(),
            address: "sha256:0".to_owned(),
            executable: true,
            chunked: false,
        };
        let stream = RunStream {
            address: "sha256:0".to_owned(),
            cut: false,
        };
        let cases = [
            ("TransferGrant", serde_json::to_value(grant()).unwrap()),
            ("FileChunk", serde_json::to_value(&file.chunks[0]).unwrap()),
            ("JobFile", serde_json::to_value(&file).unwrap()),
            (
                "RunCache",
                serde_json::to_value(RunCache {
                    path: "c".to_owned(),
                    files: vec![file.clone()],
                })
                .unwrap(),
            ),
            (
                "Upload",
                serde_json::to_value(Upload {
                    address: "sha256:0".to_owned(),
                    size: 1,
                })
                .unwrap(),
            ),
            (
                "JobUploads",
                serde_json::to_value(JobUploads { files: Vec::new() }).unwrap(),
            ),
            (
                "UploadGrants",
                serde_json::to_value(UploadGrants {
                    grants: Vec::new(),
                    held: Vec::new(),
                })
                .unwrap(),
            ),
            (
                "JobAcceptance",
                serde_json::to_value(JobAcceptance {
                    uploads: Vec::new(),
                })
                .unwrap(),
            ),
            (
                "UploadAcceptance",
                serde_json::to_value(UploadAcceptance {
                    accepted: Vec::new(),
                    missing: Vec::new(),
                })
                .unwrap(),
            ),
            ("ProducedFile", serde_json::to_value(&produced).unwrap()),
            ("RunStream", serde_json::to_value(&stream).unwrap()),
            (
                "RunChange",
                serde_json::to_value(RunChange {
                    path: "a".to_owned(),
                    kind: ChangeKind::Deleted,
                    address: None,
                    chunked: false,
                })
                .unwrap(),
            ),
            (
                "ObjectCounts",
                serde_json::to_value(ObjectCounts::default()).unwrap(),
            ),
            (
                "AgentCheckReport",
                serde_json::to_value(AgentCheckReport {
                    end: End::NotStarted,
                    output_tail: String::new(),
                    outputs: vec![produced.clone()],
                    caches: Vec::new(),
                })
                .unwrap(),
            ),
            (
                "AgentRunReport",
                serde_json::to_value(AgentRunReport {
                    end: End::Exited { code: 0 },
                    stdout: Some(stream.clone()),
                    stderr: None,
                    objects: ObjectCounts::default(),
                    outputs: Vec::new(),
                    caches: Vec::new(),
                    changes: Vec::new(),
                    refused: Vec::new(),
                })
                .unwrap(),
            ),
        ];
        for (name, value) in cases {
            let (named, required) = properties(&schema(name));
            let sent = fields(&value);
            assert_eq!(sent, named, "{name}");
            assert!(required.is_subset(&sent), "{name}");
        }
        let secret = JobSecret {
            name: "TOKEN".to_owned(),
            value: "v".to_owned(),
        };
        let (named, required) = properties(&schema("JobSecret"));
        let sent = fields(&serde_json::to_value(&secret).unwrap());
        assert_eq!((&sent, &sent), (&named, &required));
        let secrets = serde_json::to_value(JobSecrets {
            secrets: vec![secret.clone()],
        })
        .unwrap();
        let (named, required) = properties(&schema("JobSecrets"));
        assert_eq!((fields(&secrets), fields(&secrets)), (named, required));
        assert_eq!(
            format!("{secret:?}"),
            r#"JobSecret { name: "TOKEN", value: "redacted" }"#
        );
        let identity = JobIdentityToken {
            token: "header.claims.signature".to_owned(),
        };
        let (named, required) = properties(&schema("JobIdentityToken"));
        let sent = fields(&serde_json::to_value(&identity).unwrap());
        assert_eq!((&sent, &sent), (&named, &required));
        assert_eq!(
            format!("{identity:?}"),
            r#"JobIdentityToken { token: "redacted" }"#
        );
        let (named, _) = properties(&schema("UploadGrants")["properties"]["grants"]["items"]);
        let sent = fields(
            &serde_json::to_value(UploadGrant {
                address: "sha256:0".to_owned(),
                upload: "0".repeat(32),
                grant: grant(),
            })
            .unwrap(),
        );
        assert_eq!(sent, named);
    }

    /// Each branch of the description and of `End` has the properties of its schema's branch.
    #[test]
    fn has_the_branches_of_the_description_and_the_end() {
        let check = serde_json::to_value(JobDescription::Check {
            id: 1,
            command: "true".to_owned(),
            timeout: 600,
            env: BTreeMap::new(),
            outputs: Vec::new(),
            caches: Vec::new(),
            files: Vec::new(),
        })
        .unwrap();
        let run = serde_json::to_value(JobDescription::Run {
            id: 1,
            command: "true".to_owned(),
            timeout: 600,
            env: BTreeMap::new(),
            outputs: Vec::new(),
            files: Vec::new(),
            add: Vec::new(),
            caches: Vec::new(),
        })
        .unwrap();
        let description = schema("JobDescription");
        for (index, value) in [check, run].into_iter().enumerate() {
            let (named, required) = properties(&description["oneOf"][index]);
            assert_eq!(fields(&value), named, "{index}");
            assert_eq!(fields(&value), required, "{index}");
        }
        let end = schema("End");
        for (index, value) in [
            End::Exited { code: 3 },
            End::Signalled { signal: 9 },
            End::NotStarted,
        ]
        .into_iter()
        .enumerate()
        {
            let value = serde_json::to_value(value).unwrap();
            let (named, _) = properties(&end["oneOf"][index]);
            assert_eq!(fields(&value), named, "{index}");
            assert_eq!(
                value["kind"],
                end["oneOf"][index]["properties"]["kind"]["const"]
            );
        }
        assert_eq!(
            serde_json::to_value(ChangeKind::Executable).unwrap(),
            json!("executable")
        );
    }

    /// The paths are those of the document.
    #[test]
    fn names_the_paths_of_the_document() {
        let spec: Value = serde_json::from_str(crate::JOB_OPENAPI).unwrap();
        for path in [
            "/v1/job/{id}",
            "/v1/job/{id}/uploads",
            "/v1/job/{id}/uploads/accept",
            "/v1/job/{id}/result",
            "/v1/job/{id}/identity-token",
        ] {
            assert!(spec["paths"].get(path).is_some(), "{path}");
        }
        assert_eq!(describe_path(7), "/v1/job/7");
        assert_eq!(uploads_path(7), "/v1/job/7/uploads");
        assert_eq!(accept_path(7), "/v1/job/7/uploads/accept");
        assert_eq!(result_path(7), "/v1/job/7/result");
        assert_eq!(identity_token_path(7), "/v1/job/7/identity-token");
    }
}
