-- The SHA-256 of each whole file stored as chunks, by the repository and the address of its chunk
-- list, in the store system's own schema (ADR 0114). The `worker` computes it as it names a large
-- file (ADR 0126), and the landing reads it in place of the chunks. A row is derived from content
-- alone, so one that is missing is computed again and written then.
--
-- Nothing here refers to another row: a purge removes a repository's rows by its id.
--
-- Expand-only: a new table in a new schema, which the previous version never reads or writes. A
-- file that version names while this one runs beside it has no row. The files already named are
-- copied from `chunked_files`, which is only read.
set local lock_timeout = '5s';

create schema store;

create table store.chunk_list_sha256 (
    repository bigint not null,
    list bytea not null check (octet_length(list) = 32),
    sha256 bytea not null check (octet_length(sha256) = 32),
    primary key (repository, list)
);

-- Several holders may have registered one list; their rows name it alike.
insert into store.chunk_list_sha256 (repository, list, sha256)
    select repository, list, sha256 from public.chunked_files where sha256 is not null
    on conflict do nothing;
