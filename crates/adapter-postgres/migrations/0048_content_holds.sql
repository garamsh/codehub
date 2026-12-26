-- Uploads and who holds what (ADR 0113, issue #502). Times are seconds since 1970-01-01T00:00:00Z.
-- A holder is a principal's draft, by its name (`principal`, `draft`), or a job or run (`job`),
-- never both.
-- `upload_grants` holds each upload granted: its holder, the content's SHA-256 and size, and when
-- its URL expires; `id` names the upload's own key under `incoming/`. A row outlives its URL by a
-- day, when the worker removes the key, there or not, and then the row.
-- `content_holds` holds each content a holder uploaded and the server accepted, and when it last
-- did.
-- `repositories.purge_looked_at` is when a purge's first look at the repository ended; the second
-- look, which frees the name, waits on it.
-- Expand-only: new tables and a nullable column, which the previous version neither reads nor
-- writes. Adding the column takes a brief lock on `repositories`, so it gives up after a bounded
-- wait.
set local lock_timeout = '5s';

create table upload_grants (
    repository bigint not null references repositories (id),
    id bytea not null check (length(id) = 16),
    principal uuid,
    draft text,
    job bigint,
    address bytea not null check (length(address) = 32),
    size bigint not null check (size >= 0),
    expires_at bigint not null,
    primary key (repository, id),
    check ((principal is not null and draft is not null and job is null)
        or (principal is null and draft is null and job is not null))
);
create index upload_grants_expiry on upload_grants (expires_at);

create table content_holds (
    repository bigint not null references repositories (id),
    principal uuid,
    draft text,
    job bigint,
    address bytea not null check (length(address) = 32),
    accepted_at bigint not null,
    check ((principal is not null and draft is not null and job is null)
        or (principal is null and draft is null and job is not null)),
    unique nulls not distinct (repository, principal, draft, job, address)
);
create index content_holds_accepted on content_holds (accepted_at);

alter table repositories add column purge_looked_at bigint;
