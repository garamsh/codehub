-- Release refs and the `release` grant (ADR 0074). The constraint is added without scanning the
-- table and validated after, under a bounded lock wait.
set local lock_timeout = '5s';

create table release_refs (
    repository bigint not null references repositories (id),
    name text not null,
    target bytea not null check (length(target) = 32),
    -- The folder whose last-green bounds the ref, `/`-separated; null for the repository's.
    folder bytea,
    primary key (repository, name)
);

alter table grants drop constraint grants_access_check;
alter table grants add constraint grants_access_check
    check (access in ('read', 'write', 'run', 'image_pull', 'image_push', 'release')) not valid;
alter table grants validate constraint grants_access_check;
