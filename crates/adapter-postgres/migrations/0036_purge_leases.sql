-- The purge's claim on a deleted repository or organisation (ADR 0072). A column that is not null
-- says the purge has started, so what it names can no longer be undeleted; its value is when the
-- claim lapses, in seconds since 1970-01-01T00:00:00Z.
-- `purge_claim` tells one claim from every other: a sequence gives each value once, across both
-- tables, and only the holder of the current one renews or removes.
-- Expand-only: the columns are nullable and written only by the purge. The timeout bounds the wait
-- for the exclusive lock each table takes.
set local lock_timeout = '5s';
create sequence purge_claims;
alter table repositories
    add column purge_lease_expires_at bigint,
    add column purge_claim bigint;
alter table organisations
    add column purge_lease_expires_at bigint,
    add column purge_claim bigint;

-- The previous version does not know a claim, and still undeletes and reveals during the rollout.
-- These refuse it once what it would bring back is being purged; without a claim they hold for
-- every row it writes. Each is added without scanning the table and validated after.
alter table repositories add constraint repositories_purged_is_gone
    check (purge_lease_expires_at is null or deleted_at is not null or hidden) not valid;
alter table repositories validate constraint repositories_purged_is_gone;
alter table organisations add constraint organisations_purged_is_gone
    check (purge_lease_expires_at is null or deleted_at is not null) not valid;
alter table organisations validate constraint organisations_purged_is_gone;

-- When the import writing a hidden repository last made progress (ADR 0071); one that records
-- none for long enough is purged as abandoned. The default, set apart from the column so that no
-- row is rewritten, dates a repository an earlier version creates; hidden rows already there are
-- dated now.
alter table repositories add column import_progressed_at bigint;
alter table repositories alter column import_progressed_at
    set default extract(epoch from clock_timestamp())::bigint;
update repositories set import_progressed_at = extract(epoch from clock_timestamp())::bigint
    where hidden;
