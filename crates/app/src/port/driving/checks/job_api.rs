//! The job API, as a job's own agent sees it: its job described, uploads granted and its end
//! reported, each to the token its claim issued and to nothing else (ADR 0077).

use std::collections::BTreeMap;

use crate::domain::checks::job::{End, Job, JobId, Produced};
use crate::domain::checks::job_token::JobToken;
use crate::domain::checks::run::{ObjectCounts, Run, RunStream};
use crate::domain::checks::secret::{SecretName, SecretValue};
use crate::domain::source::changeset::Change;
use crate::domain::source::path::Path;
use crate::domain::source::upload::{RegisteredFileId, UploadId};
use crate::port::driven::source::content_holds::Registered;
use crate::port::driving::checks::job_files::{ClaimedCache, ClaimedFile};
use crate::port::driving::checks::jobs::JobsError;
use crate::port::driving::source::upload::{Acceptance, Registering, Upload, UploadAnswer};

/// What a job's agent asks of the application. Each operation is refused with
/// [`JobsError::TokenRefused`] unless `token` is the one the claim now holding `job` issued, and
/// that claim's lease and deadline have not passed at `now`, in seconds since
/// 1970-01-01T00:00:00Z.
#[async_trait::async_trait]
pub trait JobApi: Send + Sync {
    /// The job, with its files and caches, each with a download grant made at this call.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says.
    async fn describe(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<Description, JobsError>;

    /// What the job is told of each of `files`: what it holds or was sent is not granted again,
    /// and every other is granted an upload of its own (ADR 0113), whether or not the store holds
    /// it.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says, and [`JobsError::Uploads`] where the uploads
    /// were not granted.
    async fn grant_uploads(
        &self,
        job: JobId,
        token: &JobToken,
        files: Vec<Upload>,
        now: i64,
    ) -> Result<Vec<UploadAnswer>, JobsError>;

    /// Whether `token` speaks for `job` at `now`, as each other operation asks first; a caller that
    /// counts the job's calls asks this before it counts one.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says.
    async fn authorise(&self, job: JobId, token: &JobToken, now: i64) -> Result<(), JobsError>;

    /// Accepts each of `uploads` for the job, which then holds what each brought, answering each
    /// in order; an upload granted to another, or to none, is missing alike (ADR 0113).
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says, and [`JobsError::Uploads`] where the uploads
    /// were not accepted.
    async fn accept_uploads(
        &self,
        job: JobId,
        token: &JobToken,
        uploads: Vec<UploadId>,
        now: i64,
    ) -> Result<Vec<(UploadId, Acceptance)>, JobsError>;

    /// Registers for the job the file above 8 MiB that `file` describes, and answers its id and
    /// where it stands; registered again, the same file has the same id (ADR 0113 "Large files",
    /// ADR 0126). Each chunk must be held by the job, uploaded for it under a grant that still
    /// stands, or have been sent to it; otherwise it is answered missing. The `worker` then names
    /// the file, and only then may a run's report record it.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says, and [`JobsError::Uploads`] where the file
    /// exceeds the largest the server takes.
    async fn register_file(
        &self,
        job: JobId,
        token: &JobToken,
        file: Registering,
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), JobsError>;

    /// Where the file `id`, which the job registered, stands; `None` where it registered none of
    /// that id, whether or not another did.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says.
    async fn registered_file(
        &self,
        job: JobId,
        token: &JobToken,
        id: RegisteredFileId,
        now: i64,
    ) -> Result<Option<Registered>, JobsError>;

    /// Ends the job as `report` says; the token is refused from then on.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says; [`JobsError::Unstored`] where the report
    /// names an object the store lacks, [`JobsError::WrongKind`] where it is of the other kind of
    /// job, and [`JobsError::UnboundChanges`] as for a runner's report of a run. The job is then
    /// not ended.
    async fn report_job(
        &self,
        job: JobId,
        token: &JobToken,
        report: AgentReport,
        now: i64,
    ) -> Result<(), JobsError>;

    /// Every job secret of the job's repository with its value, in name order, for a trusted job:
    /// a check's job, whose changeset has landed on `main` (ADR 0095).
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says; [`JobsError::Untrusted`] for a run's job;
    /// [`JobsError::Secrets`] where they cannot be read or opened.
    async fn secrets(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<Vec<(SecretName, SecretValue)>, JobsError>;

    /// A check's job's identity token, issued at `now` (ADR 0094): opaque to the application, for
    /// the job to show a party outside codehub.
    ///
    /// # Errors
    ///
    /// [`JobsError::TokenRefused`] as the trait says; [`JobsError::NoIdentityTokens`] where none
    /// is issued here; [`JobsError::NotACheck`] for a run's job; [`JobsError::FolderNotText`]
    /// for a check in a folder whose name is not UTF-8; [`JobsError::IdentityToken`] where it
    /// cannot be signed.
    async fn identity_token(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<String, JobsError>;
}

/// A held job as its agent is told of it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Description {
    /// A check's job.
    Check {
        /// The job.
        job: Box<Job>,
        /// The files it is granted.
        files: Vec<ClaimedFile>,
    },
    /// A run's job.
    Run {
        /// The run.
        run: Box<Run>,
        /// The files it is sent.
        files: Vec<ClaimedFile>,
        /// Its cache paths with their files.
        caches: Vec<ClaimedCache>,
    },
}

/// What a job's agent reports of its end, with every file it names already uploaded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AgentReport {
    /// Of a check's job. It passed where the command exited with 0.
    Check {
        /// How the command ended.
        end: End,
        /// The command's output; only its tail is kept.
        output: Vec<u8>,
        /// The files it left.
        produced: Produced,
    },
    /// Of a run's job.
    Run {
        /// How the command ended.
        end: End,
        /// The command's standard output; `None` where it never started.
        stdout: Option<RunStream>,
        /// The command's standard error; `None` where it never started.
        stderr: Option<RunStream>,
        /// The object counts.
        objects: ObjectCounts,
        /// The files left under the run's outputs and cache paths.
        produced: Produced,
        /// What the command changed.
        changes: BTreeMap<Path, Change>,
        /// The sent or `add` paths that hold anything but a regular file.
        refused: Vec<String>,
    },
}
