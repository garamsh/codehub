-- no-transaction
-- The jobs that ended and that the ledger is not told of, which the `worker` reads each pass
-- (ADR 0129); without it each pass reads the whole table.
-- Expand-only: an index the previous version ignores. It is built concurrently, in a migration of
-- its own, as `0037_runs_open_by_state.sql` says of `runs_open`. A build that fails leaves an
-- invalid index of this name and the migration unrecorded, until
-- `drop index concurrently jobs_unstated` removes it.
create index concurrently jobs_unstated on jobs (id)
    where not stated and state in ('passed', 'failed', 'timed_out', 'cancelled', 'cached');
