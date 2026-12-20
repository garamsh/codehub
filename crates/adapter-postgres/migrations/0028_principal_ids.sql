-- A principal is named by an opaque UUIDv7 and the identities it signs in with are linked to it
-- (ADR 0091). `principal_identities` links each (issuer, subject) to one principal; `linked`
-- orders a principal's identities, its first being the one it is known by where only the id is
-- stored. Every stored reference to a principal gains a `principal` column, and the new version
-- reads only that.
--
-- The previous version still reads and writes the issuer and subject columns during the rollout,
-- so they stay, and triggers keep the two forms of each row in step: a row written with only the
-- identity gets its principal, linking a new principal where the identity has none, and a row
-- written with only the principal gets the principal's first identity. Dropping the identity
-- columns and these triggers waits for a release after no version that writes them can run.
--
-- The backfill and the `not null` constraints scan the tables they change under a lock. No
-- deployment holds rows in them yet (issue #447, item 1, lands this before the first operating
-- data), so each scan reads nothing; the statements still give up on a lock after a bounded wait.
set local lock_timeout = '5s';

create table principals (
    id uuid primary key,
    created_at timestamptz not null default now()
);

create table principal_identities (
    issuer text not null,
    subject text not null,
    principal uuid not null references principals (id),
    linked bigint generated always as identity,
    primary key (issuer, subject)
);

create index principal_identities_of_principal on principal_identities (principal, linked);

-- The principal an identity is linked to, linking it to a new principal where it is linked to none.
-- A writer that lost the race to link the same identity removes the principal it made.
create function principal_of_identity(of_issuer text, of_subject text) returns uuid
language plpgsql as $$
declare
    linked_to uuid;
    made uuid;
begin
    select principal into linked_to from principal_identities
        where issuer = of_issuer and subject = of_subject;
    if linked_to is not null then
        return linked_to;
    end if;
    made := uuidv7();
    insert into principals (id) values (made);
    insert into principal_identities (issuer, subject, principal)
        values (of_issuer, of_subject, made)
        on conflict (issuer, subject) do nothing;
    if found then
        return made;
    end if;
    delete from principals where id = made;
    select principal into linked_to from principal_identities
        where issuer = of_issuer and subject = of_subject;
    return linked_to;
end
$$;

-- Fills whichever of the principal and the identity columns a new row lacks.
create function principal_columns() returns trigger language plpgsql as $$
begin
    if new.principal is null then
        new.principal := principal_of_identity(new.issuer, new.subject);
    elsif new.issuer is null or new.subject is null then
        select issuer, subject into new.issuer, new.subject from principal_identities
            where principal = new.principal order by linked limit 1;
    end if;
    return new;
end
$$;

-- Keeps who deleted an organisation or a repository in step, from whichever form was written.
create function deleted_by_columns() returns trigger language plpgsql as $$
begin
    if new.deleted_by is distinct from old.deleted_by then
        if new.deleted_by is null then
            new.deleted_by_issuer := null;
            new.deleted_by_subject := null;
        else
            select issuer, subject into new.deleted_by_issuer, new.deleted_by_subject
                from principal_identities
                where principal = new.deleted_by order by linked limit 1;
        end if;
    elsif new.deleted_by_issuer is distinct from old.deleted_by_issuer
        or new.deleted_by_subject is distinct from old.deleted_by_subject then
        if new.deleted_by_issuer is null or new.deleted_by_subject is null then
            new.deleted_by := null;
        else
            new.deleted_by := principal_of_identity(new.deleted_by_issuer, new.deleted_by_subject);
        end if;
    end if;
    return new;
end
$$;

-- Members and their grants.
alter table members add column principal uuid references principals (id);
update members set principal = principal_of_identity(issuer, subject);
alter table members alter column principal set not null;
alter table members add constraint members_principal unique (organisation, principal);
create trigger members_principal before insert on members
    for each row execute function principal_columns();

alter table grants add column principal uuid references principals (id);
update grants set principal = principal_of_identity(issuer, subject);
alter table grants alter column principal set not null;
create index grants_of_principal on grants (organisation, principal, repository);
create trigger grants_principal before insert on grants
    for each row execute function principal_columns();

-- Workspaces.
alter table drafts add column principal uuid references principals (id);
update drafts set principal = principal_of_identity(issuer, subject);
alter table drafts alter column principal set not null;
alter table drafts add constraint drafts_principal_name unique (repository, principal, name);
create trigger drafts_principal before insert on drafts
    for each row execute function principal_columns();

-- Runner registrations.
alter table runner_registrations add column principal uuid references principals (id);
update runner_registrations set principal = principal_of_identity(issuer, subject);
alter table runner_registrations alter column principal set not null;
create index runner_registrations_of_principal_id on runner_registrations (principal, id);
create trigger runner_registrations_principal before insert on runner_registrations
    for each row execute function principal_columns();

-- Runs, which the principal who started them reads.
alter table runs add column principal uuid references principals (id);
update runs set principal = principal_of_identity(issuer, subject);
alter table runs alter column principal set not null;
create index runs_workspace_principal on runs (repository, principal, draft, instance, id);
create trigger runs_principal before insert on runs
    for each row execute function principal_columns();

-- Rate limit buckets.
alter table rate_allowance add column principal uuid references principals (id);
update rate_allowance set principal = principal_of_identity(issuer, subject);
alter table rate_allowance alter column principal set not null;
alter table rate_allowance add constraint rate_allowance_principal unique (principal);
create trigger rate_allowance_principal before insert on rate_allowance
    for each row execute function principal_columns();

-- Tombstones: who deleted an organisation or a repository.
alter table organisations add column deleted_by uuid references principals (id);
update organisations
    set deleted_by = principal_of_identity(deleted_by_issuer, deleted_by_subject)
    where deleted_by_issuer is not null and deleted_by_subject is not null;
create trigger organisations_deleted_by before update on organisations
    for each row execute function deleted_by_columns();

alter table repositories add column deleted_by uuid references principals (id);
update repositories
    set deleted_by = principal_of_identity(deleted_by_issuer, deleted_by_subject)
    where deleted_by_issuer is not null and deleted_by_subject is not null;
create trigger repositories_deleted_by before update on repositories
    for each row execute function deleted_by_columns();
