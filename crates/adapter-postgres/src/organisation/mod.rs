//! The organisation system's adapters (ADR 0114, ADR 0120): the repository directory, its outbox,
//! purge and backup schedule, the installation, principals, membership, the history of
//! permissions, the authorisation decision and the rate allowance.

pub(crate) mod authorisation_decision;
pub(crate) mod backup_schedule;
pub(crate) mod directory_outbox;
pub(crate) mod directory_purge;
pub(crate) mod installation;
pub(crate) mod membership;
mod permission_history;
pub(crate) mod principal_directory;
pub(crate) mod rate_allowance;
pub(crate) mod repository_directory;
