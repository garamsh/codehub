-- Job secrets, sealed by name per repository, and the `secrets` grant (ADR 0095, ADR 0111). A
-- secret goes with its repository, and keeps the bytes it takes in a command's environment, by
-- which a repository's secrets are limited together. The grants constraints are replaced without scanning the
-- tables and validated after, under a bounded lock wait.
set local lock_timeout = '5s';

create table job_secrets (
    repository bigint not null references repositories (id) on delete cascade,
    name text not null,
    sealed bytea not null,
    size integer not null check (size > 0),
    primary key (repository, name)
);

alter table grants drop constraint grants_access_check;
alter table grants add constraint grants_access_check
    check (
        access in (
            'read', 'write', 'run', 'image_pull', 'image_push', 'release', 'propose', 'secrets'
        )
    ) not valid;
alter table grants validate constraint grants_access_check;

alter table team_grants drop constraint team_grants_access_check;
alter table team_grants add constraint team_grants_access_check
    check (
        access in (
            'read', 'write', 'run', 'image_pull', 'image_push', 'release', 'propose', 'secrets'
        )
    ) not valid;
alter table team_grants validate constraint team_grants_access_check;
