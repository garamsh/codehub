-- When each repository's bundle layout is next due for a backup or a prune, and the worker that
-- holds it (ADR 0071, point 10). Times are seconds since 1970-01-01T00:00:00Z.
-- A row outlives its repository on purpose: a purged repository's layout ages out whole, and its
-- row goes only once nothing is left there. So `repository_id` refers to no table.
-- `claim` tells one claim from every other: the sequence gives each value once, and only the holder
-- of the current one renews or releases. `lease_expires_at` is when that claim lapses.
-- Expand-only: a new table, which the previous version neither reads nor writes.
create sequence backup_claims;
create table repository_backups (
    repository_id bigint primary key,
    due_at bigint not null,
    claim bigint,
    lease_expires_at bigint
);
create index repository_backups_due on repository_backups (due_at, repository_id);

-- The value this installation keeps for itself, made once with its database: each backup records
-- it, so that an installation rebuilt with a new database and pointed at the same destination
-- never takes the old installation's layouts for its own (repository ids start again there). A
-- database restored from its own backup keeps it. One row, which `singleton` keeps to one.
-- Expand-only: a new table, which the previous version neither reads nor writes.
create table installation (
    singleton boolean primary key default true check (singleton),
    id text not null
);
insert into installation (id) values (gen_random_uuid()::text);
