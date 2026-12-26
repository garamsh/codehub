-- Files above 8 MiB that a holder registered for the worker to name (ADR 0113 "Large files", ADR
-- 0126, issue #512). Times are seconds since 1970-01-01T00:00:00Z. A holder is stored as in
-- `content_holds`.
-- `id` is the registration's own, drawn at random, which its holder asks after it by. `list` is the
-- address of the file's chunk list and `chunks` its encoding, which the worker reads the chunks in
-- the order of; `size` is the size its holder last stated, which a registration refused for it
-- starts over at another of. A registration is pending while `sha256`, `missing` and `refused` are all null:
-- `sha256` is the whole file's, once the worker has read every chunk; `missing` holds the addresses
-- of the chunks it found neither held nor uploaded, 32 bytes each; `refused` says why it can never
-- be named. `claimed_until` is when the worker naming it is taken over, and `attempt` counts the
-- claims, so that one taken over writes nothing more. `registered_at` is when the holder last
-- asked; the worker removes the row with the holder's holds.
-- `upload_grants.kept_for` names the chunk list whose registration keeps the upload from the sweep
-- while it is pending.
-- Expand-only: a new table, and a nullable column the previous version neither reads nor writes.
-- Adding the column takes a brief lock on `upload_grants`, so it gives up after a bounded wait.
set local lock_timeout = '5s';

create table chunked_files (
    repository bigint not null references repositories (id),
    id bytea not null check (length(id) = 16),
    principal uuid,
    draft text,
    job bigint,
    list bytea not null check (length(list) = 32),
    chunks bytea not null,
    size bigint not null check (size >= 0),
    sha256 bytea check (length(sha256) = 32),
    missing bytea check (length(missing) % 32 = 0),
    refused text,
    registered_at bigint not null,
    claimed_until bigint,
    attempt bigint not null default 0,
    primary key (repository, id),
    check ((principal is not null and draft is not null and job is null)
        or (principal is null and draft is null and job is not null)),
    check (num_nonnulls(sha256, missing, refused) <= 1),
    unique nulls not distinct (repository, principal, draft, job, list)
);
create index chunked_files_pending on chunked_files (claimed_until)
    where sha256 is null and missing is null and refused is null;
create index chunked_files_registered on chunked_files (registered_at);

alter table upload_grants add column kept_for bytea check (length(kept_for) = 32);
