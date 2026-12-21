-- Teams with their members and grants, public repositories, and the `propose` grant (ADR 0105).
-- Each row goes with what it hangs on: a team with its organisation, a place in a team with the
-- team or the member, and a team's grant or a repository's publicity with the team or the
-- repository. The grants constraint is added without scanning the table and validated after,
-- under a bounded lock wait.
set local lock_timeout = '5s';

create table teams (
    organisation text not null references organisations (name) on delete cascade,
    name text not null,
    primary key (organisation, name)
);

create table team_members (
    organisation text not null,
    team text not null,
    principal uuid not null,
    primary key (organisation, team, principal),
    constraint team_members_team foreign key (organisation, team)
        references teams (organisation, name) on delete cascade,
    constraint team_members_member foreign key (organisation, principal)
        references members (organisation, principal) on delete cascade
);

create index team_members_of_principal on team_members (organisation, principal);

-- An empty prefix is the whole repository; otherwise components joined by '/', as in grants.
create table team_grants (
    organisation text not null,
    team text not null,
    repository bigint not null,
    prefix bytea not null,
    access text not null check (
        access in ('read', 'write', 'run', 'image_pull', 'image_push', 'release', 'propose')
    ),
    primary key (organisation, team, repository, prefix, access),
    constraint team_grants_team foreign key (organisation, team)
        references teams (organisation, name) on delete cascade,
    constraint team_grants_repository foreign key (repository, organisation)
        references repositories (id, organisation) on delete cascade
);

create table public_repositories (
    repository bigint primary key references repositories (id) on delete cascade
);

alter table grants drop constraint grants_access_check;
alter table grants add constraint grants_access_check
    check (
        access in ('read', 'write', 'run', 'image_pull', 'image_push', 'release', 'propose')
    ) not valid;
alter table grants validate constraint grants_access_check;
