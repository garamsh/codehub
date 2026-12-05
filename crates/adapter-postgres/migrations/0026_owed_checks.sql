-- The checks a landing owes (ADR 0076): written by the swap of `main` that lands a changeset, and
-- deleted once its checks are queued. No entry is written for a landing made before this table.
create table owed_checks (
    repository bigint not null references repositories (id) on delete cascade,
    changeset bytea not null check (length(changeset) = 32),
    written_at bigint not null,
    lease_expires_at bigint,
    primary key (repository, changeset)
);
create index owed_checks_written_at on owed_checks (written_at);

-- A job is unique by its changeset and its check, which is named within its folder, so that
-- queuing a changeset's checks again adds only the ones missing. Runs are in a table of their own.
-- The previous version meets this wherever it queues a changeset once. Writes to `jobs` wait
-- while the index is built.
set local lock_timeout = '5s';
create unique index jobs_check on jobs (repository, changeset, folder, check_name);
