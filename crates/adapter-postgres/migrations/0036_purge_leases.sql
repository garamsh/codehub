-- The purge's claim on a deleted repository or organisation (ADR 0072). A column that is not null
-- says the purge has started, so what it names can no longer be undeleted; its value is when the
-- claim lapses, in seconds since 1970-01-01T00:00:00Z.
-- Expand-only: both columns are nullable and written only by the purge. The timeout bounds the wait
-- for the exclusive lock each column takes.
set local lock_timeout = '5s';
alter table repositories add column purge_lease_expires_at bigint;
alter table organisations add column purge_lease_expires_at bigint;

-- When the import writing a hidden repository last made progress (ADR 0071); one that records
-- none for long enough is purged as abandoned. The default, set apart from the column so that no
-- row is rewritten, dates a repository an earlier version creates; hidden rows already there are
-- dated now.
alter table repositories add column import_progressed_at bigint;
alter table repositories alter column import_progressed_at
    set default extract(epoch from clock_timestamp())::bigint;
update repositories set import_progressed_at = extract(epoch from clock_timestamp())::bigint
    where hidden;
