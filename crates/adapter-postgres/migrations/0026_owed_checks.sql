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
-- The previous version meets this wherever it queues a changeset once.
--
-- It can have queued one twice: a swap of `main` whose outcome was unknown is answered as won where
-- `main` already holds the changeset, so two identical landings could both be answered so. Of the
-- jobs of one check the one holding the changeset's revert reservation is kept, and else the first.
-- Writes to `jobs` wait from the lock until the index is built, so none arrives between the two.
set local lock_timeout = '5s';
lock table jobs in share row exclusive mode;
delete from jobs
where id in (
    select id
    from (
        select id, row_number() over (
            partition by repository, changeset, folder, check_name
            order by exists (select 1 from revert_reservations r where r.job = jobs.id) desc, id
        ) as place
        from jobs
    ) as ranked
    where place > 1
);
create unique index jobs_check on jobs (repository, changeset, folder, check_name);
