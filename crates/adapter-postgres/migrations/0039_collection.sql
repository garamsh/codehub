-- Collection (ADR 0083). Times are seconds since 1970-01-01T00:00:00Z.
-- `collection_marks` holds each object a sweep found unreferenced and old enough, from the sweep
-- that marked it until the object is deleted or referenced again. `claimed` is set by a later
-- sweep, in a statement that finds it unset, before that sweep deletes the object; a request that
-- references the object removes an unclaimed mark and answers a claimed one as missing, so the
-- row lock decides which of the two wins.
-- `repository_collections` is when each repository is next swept, and the worker that holds it,
-- as `repository_backups` is for backups (migration 0038), claims taken from the same sequence.
-- Its row of a purged repository goes when a sweep next claims it.
-- Expand-only: new tables, which the previous version neither reads nor writes.
create table collection_marks (
    repository bigint not null references repositories (id),
    address bytea not null check (length(address) = 32),
    marked_at bigint not null,
    claimed boolean not null default false,
    primary key (repository, address)
);
create table repository_collections (
    repository_id bigint primary key,
    due_at bigint not null,
    claim bigint,
    lease_expires_at bigint
);
create index repository_collections_due on repository_collections (due_at, repository_id);
