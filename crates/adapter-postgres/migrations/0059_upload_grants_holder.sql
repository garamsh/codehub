-- no-transaction
-- The grants of one holder in one repository by content (ADR 0113,
-- `crates/adapter-postgres/src/store/content_holds.rs`): without it a holder's lookup by address
-- reads every grant of the repository.
-- Expand-only: an index the previous version ignores. It is built concurrently, so writes go on
-- while it scans the table, and so in a migration of its own outside a transaction, with this one
-- statement and none other, as `0037_runs_open_by_state.sql` says. A build that fails leaves an
-- invalid index of this name and the migration unrecorded, until
-- `drop index concurrently upload_grants_holder` removes it.
create index concurrently upload_grants_holder on upload_grants (repository, principal, draft, job, address);
