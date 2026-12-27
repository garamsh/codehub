//! The rows of `jobs`, which the job queue and the check planning both read.

use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{Job, JobTimes};
use app::port::driven::checks::check_planning::CheckPlanningError;
use app::port::driven::checks::job_queue::JobQueueError;
use sqlx::FromRow;

use crate::conversion;

/// The columns of a job, in the order [`JobRow`] reads them.
macro_rules! job_columns {
    () => {
        "id, organisation, repository, changeset, check_name, command, check_labels, blocking, \
         timeout_seconds, folder, inputs, needs, outputs, caches, state, runner, \
         lease_expires_at, deadline, exit_code, output, revert_landed, revert_conflicts, \
         revert_failed, check_key, output_tree, \
         queued_at, started_at, ended_at"
    };
}

pub(crate) use job_columns;

/// Now in seconds since 1970 by the database's clock, which every time of a job is read from.
macro_rules! now_seconds {
    () => {
        "extract(epoch from now())::bigint"
    };
}

pub(crate) use now_seconds;

/// A row of `jobs` that does not read as a job; carries a description.
pub(crate) struct RowError(String);

fn backend(error: impl ToString) -> RowError {
    RowError(error.to_string())
}

impl From<RowError> for JobQueueError {
    fn from(error: RowError) -> Self {
        Self::Backend(error.0)
    }
}

impl From<RowError> for CheckPlanningError {
    fn from(error: RowError) -> Self {
        Self::Backend(error.0)
    }
}

/// A row of `jobs`, as [`job_columns`] selects it.
#[derive(FromRow)]
pub(crate) struct JobRow {
    pub(crate) id: i64,
    organisation: String,
    repository: i64,
    changeset: Vec<u8>,
    check_name: String,
    command: String,
    check_labels: Vec<String>,
    blocking: bool,
    timeout_seconds: i64,
    folder: Vec<u8>,
    inputs: Vec<String>,
    needs: Vec<String>,
    outputs: Vec<Vec<u8>>,
    caches: Vec<Vec<u8>>,
    state: String,
    runner: Option<i64>,
    lease_expires_at: Option<i64>,
    deadline: Option<i64>,
    exit_code: Option<i32>,
    output: Vec<u8>,
    revert_landed: Option<Vec<u8>>,
    revert_conflicts: Option<Vec<Vec<u8>>>,
    revert_failed: Option<String>,
    check_key: Option<Vec<u8>>,
    output_tree: Option<Vec<u8>>,
    queued_at: Option<i64>,
    started_at: Option<i64>,
    ended_at: Option<i64>,
}

impl JobRow {
    /// The job this row records, in the error of the port that read it.
    pub(crate) fn job<E: From<RowError>>(self) -> Result<Job, E> {
        self.read().map_err(E::from)
    }

    fn read(self) -> Result<Job, RowError> {
        Ok(Job {
            id: conversion::job(self.id).map_err(backend)?,
            organisation: self.organisation.parse().map_err(backend)?,
            repository: conversion::repository(self.repository).map_err(backend)?,
            changeset: conversion::address(self.changeset).map_err(backend)?,
            check: conversion::check(&conversion::CheckColumns {
                name: &self.check_name,
                command: &self.command,
                labels: &self.check_labels,
                blocking: self.blocking,
                timeout_seconds: self.timeout_seconds,
                folder: &self.folder,
                inputs: &self.inputs,
                needs: &self.needs,
                outputs: &self.outputs,
                caches: &self.caches,
            })
            .map_err(backend)?,
            state: conversion::state(&self.state, self.lease_expires_at, self.deadline)
                .map_err(backend)?,
            key: self
                .check_key
                .map(|bytes| conversion::address(bytes).map(CheckKey::from_address))
                .transpose()
                .map_err(backend)?,
            output_tree: self
                .output_tree
                .map(conversion::address)
                .transpose()
                .map_err(backend)?,
            runner: self
                .runner
                .map(conversion::registration)
                .transpose()
                .map_err(backend)?,
            exit_code: self.exit_code,
            output: self.output,
            revert: conversion::revert(conversion::RevertColumns {
                landed: self.revert_landed,
                conflicts: self.revert_conflicts,
                failed: self.revert_failed,
            })
            .map_err(backend)?,
            times: JobTimes {
                queued_at: self.queued_at,
                started_at: self.started_at,
                ended_at: self.ended_at,
            },
        })
    }
}

/// The jobs `rows` record, in the error of the port that read them.
pub(crate) fn jobs<E: From<RowError>>(rows: Vec<JobRow>) -> Result<Vec<Job>, E> {
    rows.into_iter().map(JobRow::job).collect()
}
