-- Runner pools (ADR 0080): what a registration's jobs may be is its pool's to say.
--
-- Every change adds: the previous release keeps inserting registrations without a pool, which
-- the trigger gives one, and reading `repository`, which stays until a later release drops it.
-- `runner_registrations` is one row for each runner an administrator registered, so the backfill
-- and the foreign key's check are short; the statements give up rather than queue behind a long
-- transaction.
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

-- A registration naming no pool joins `default`, or `repository-<id>` where it names a
-- repository; the pool is made where it is missing.
create function assign_runner_pool() returns trigger language plpgsql as $$
declare
    pool_name text := coalesce('repository-' || new.repository, 'default');
begin
    if new.pool is null then
        insert into runner_pools (organisation, name, repositories, kinds, isolation)
        values (
            new.organisation,
            pool_name,
            case when new.repository is not null then array[new.repository] end,
            'both',
            'none'
        )
        on conflict (organisation, name) do nothing;
        select id into new.pool from runner_pools
        where organisation = new.organisation and name = pool_name
        for share;
    end if;
    return new;
end
$$;

create trigger runner_registrations_pool
    before insert on runner_registrations
    for each row execute function assign_runner_pool();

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
