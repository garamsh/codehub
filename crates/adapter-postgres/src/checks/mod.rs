//! The checks' adapters: the backlog, cache refs, check planning, the job queue and its rows, job
//! secrets, owed checks, check positions, the runner registry and runs.

pub(crate) mod backlog;
pub(crate) mod cache_refs;
pub(crate) mod check_planning;
pub(crate) mod check_positions;
pub(crate) mod job_queue;
pub(crate) mod job_rows;
pub(crate) mod job_secrets;
pub(crate) mod owed_checks;
pub(crate) mod runner_registry;
pub(crate) mod runs;
