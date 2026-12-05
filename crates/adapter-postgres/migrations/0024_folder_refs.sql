-- The `last-green` of a folder (ADR 0074). The folder is bytes, since a path need not be UTF-8.
create table folder_refs (
    repository bigint not null references repositories (id),
    folder bytea not null,
    target bytea not null check (length(target) = 32),
    primary key (repository, folder)
);
