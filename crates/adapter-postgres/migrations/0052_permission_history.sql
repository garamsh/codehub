-- What each change of an organisation's permissions was, by whom and when, under a number that
-- rises with each (ADR 0117), in the organisation system's own schema (ADR 0114). A change that
-- changed nothing takes no number.
--
-- Nothing here refers to another row: a line outlives the organisation, the repository, the team
-- and the principal it names, and says alone what changed. It holds ids, and the names that are
-- the only id an organisation and a team have, and no person's name or address. What fell with
-- something larger has no line of its own: a member taken out loses its grants and its places in
-- teams, a team its members and its grants, and a deleted organisation every permission in it. An
-- organisation made has a line, `new_organisation`, so the lines after it are of that organisation
-- and not of an earlier one of the same name.
--
-- Expand-only: new tables in a new schema, which the previous version never reads. A change the
-- previous version makes takes no number, and permissions that are older than this migration have
-- no line, nor has an organisation that is older, since who gave them and when is not known. So
-- an organisation the previous version made while this one ran beside it has no `new_organisation`,
-- and the lines before its first change may be of an earlier one of the name.
create schema organisation;

-- The number of the last change of each organisation's permissions, which outlives it so that no
-- number is given twice.
create table organisation.permission_numbers (
    organisation text primary key,
    number bigint not null check (number >= 1)
);

create table organisation.permission_changes (
    organisation text not null,
    number bigint not null check (number >= 1),
    at timestamptz not null,
    -- The principal that made the change, and the bot that acted for it, if one did (ADR 0101).
    changed_by uuid not null,
    actor_issuer text,
    actor_subject text,
    -- `new_organisation` is an organisation made; `organisation` and `repository` are deletions and
    -- what restores them; `public` is a repository that every principal may read.
    subject text not null check (subject in (
        'new_organisation', 'organisation', 'repository', 'public', 'member', 'team', 'team_member', 'grant',
        'team_grant'
    )),
    -- Whether the change gave it or took it away.
    given boolean not null,
    principal uuid,
    team text,
    role text,
    repository bigint,
    -- As in `grants`: empty for the whole repository, otherwise components joined by '/'.
    prefix bytea,
    access text,
    primary key (organisation, number),
    check ((actor_issuer is null) = (actor_subject is null)),
    check (subject <> 'new_organisation' or given),
    check ((principal is not null) = (subject in ('member', 'team_member', 'grant'))),
    check ((team is not null) = (subject in ('team', 'team_member', 'team_grant'))),
    check ((role is not null) = (subject = 'member' and given)),
    check ((repository is not null) = (subject in ('repository', 'public', 'grant', 'team_grant'))),
    check ((prefix is not null) = (subject in ('grant', 'team_grant'))),
    check ((access is not null) = (subject in ('grant', 'team_grant')))
);
