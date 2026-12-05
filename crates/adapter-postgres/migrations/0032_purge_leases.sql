-- The purge's claim on a deleted repository or organisation (ADR 0072). A column that is not null
-- says the purge has started, so what it names can no longer be undeleted; its value is when the
-- claim lapses, in seconds since 1970-01-01T00:00:00Z.
-- Expand-only: both columns are nullable and written only by the purge. The timeout bounds the wait
-- for the exclusive lock each column takes.
set local lock_timeout = '5s';
alter table repositories add column purge_lease_expires_at bigint;
alter table organisations add column purge_lease_expires_at bigint;
