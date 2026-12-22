-- Runner pools (ADR 0080): what a registration's jobs may be is its pool's to say.
--
-- The previous release keeps inserting registrations without a pool, which a trigger gives one,
-- and keeps claiming by `repository` alone, knowing no pool. So `repository` stays until a later
-- release drops it, and says what the previous release may hand out: the registration's own scope
-- while its pool admits just that, and otherwise 0, which is no repository's id and so matches no
-- job.
-- `runner_registrations` is one row for each runner an administrator registered, so the backfill,
-- the generated column, the not-null check and the foreign keys' checks are short; the statements
-- give up rather than queue behind a long transaction.
set local lock_timeout = '5s';

-- `repositories` null is every repository. A repository id listed and since purged admits nothing.
create table runner_pools (
    id bigint generated always as identity primary key,
    organisation text not null references organisations (name),
    name text not null,
    repositories bigint[],
    kinds text not null check (kinds in ('checks', 'runs', 'both')),
    isolation text not null check (isolation in ('none', 'container', 'vm')),
    unique (organisation, name)
);

alter table runner_registrations add column pool bigint references runner_pools (id);

-- The foreign key holds for every `repository` but 0.
alter table runner_registrations
    add column scoped_repository bigint generated always as (nullif(repository, 0)) stored,
    drop constraint runner_registrations_repository_organisation,
    add constraint runner_registrations_repository_organisation
        foreign key (scoped_repository, organisation) references repositories (id, organisation);

-- A registration naming no pool joins `default`, or `repository-<id>` where it names a
-- repository; the pool is made where it is missing. The upsert locks the pool it finds, so the
-- pool is neither removed nor changed before the registration commits.
create function assign_runner_pool() returns trigger language plpgsql as $$
declare
    scope bigint[] := case when new.repository is not null then array[new.repository] end;
    admits_scope boolean := false;
begin
    if new.pool is null then
        insert into runner_pools as p (organisation, name, repositories, kinds, isolation)
        values (
            new.organisation,
            coalesce('repository-' || new.repository, 'default'),
            scope,
            'both',
            'none'
        )
        on conflict (organisation, name) do update set name = excluded.name
        returning
            p.id,
            p.repositories is not distinct from scope and p.kinds = 'both' and p.isolation = 'none'
        into new.pool, admits_scope;
    end if;
    if not admits_scope then
        new.repository := 0;
    end if;
    return new;
end
$$;

create trigger runner_registrations_pool
    before insert on runner_registrations
    for each row execute function assign_runner_pool();

-- A pool whose rules changed is closed to the previous release.
create function close_changed_runner_pool() returns trigger language plpgsql as $$
begin
    update runner_registrations set repository = 0 where pool = new.id;
    return null;
end
$$;

create trigger runner_pools_changed
    after update on runner_pools
    for each row
    when (
        (old.repositories, old.kinds, old.isolation)
        is distinct from (new.repositories, new.kinds, new.isolation)
    )
    execute function close_changed_runner_pool();

insert into runner_pools (organisation, name, repositories, kinds, isolation)
select distinct
    organisation,
    coalesce('repository-' || repository, 'default'),
    case when repository is not null then array[repository] end,
    'both',
    'none'
from runner_registrations;

update runner_registrations r set pool = p.id
from runner_pools p
where p.organisation = r.organisation
    and p.name = coalesce('repository-' || r.repository, 'default');

alter table runner_registrations alter column pool set not null;

create index runner_registrations_of_pool on runner_registrations (pool);

-- What the server last heard from each runner process, and which one holds a job.
create table runner_instances (
    registration bigint not null references runner_registrations (id) on delete cascade,
    name text not null,
    seen_at bigint not null,
    primary key (registration, name)
);

-- `runs.instance` is already the workspace instance a run belongs to, so the runner process that
-- holds a job or a run is `runner_instance`.
alter table jobs add column runner_instance text;
alter table runs add column runner_instance text;
