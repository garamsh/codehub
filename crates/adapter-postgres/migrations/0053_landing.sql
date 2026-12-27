-- A landing's fourth step (ADR 0115, "A landing") in one call, and what an attempt at a landing
-- was of. Nothing calls it yet.
--
-- Expand-only: nullable columns and a function in a schema the previous version never reads, and
-- a constraint every row of `principals` meets, since no server issues the id it refuses.
set local lock_timeout = '5s';

-- What an attempt was of: its repository, with which it is removed, and for a landing the opening
-- of a workspace and the version of it that it took.
alter table ledger.attempts
    add column repository bigint,
    add column draft bytea,
    add column instance bigint,
    add column version bigint,
    add constraint attempts_draft check ((draft is null) = (instance is null)
        and (draft is null) = (version is null));
create index attempts_of_repository on ledger.attempts (repository);

-- The move a commit arrived with, which a revert of the commit names.
create index moves_to_commit on ledger.moves (repository, after_name);

-- What codehub does by itself is recorded under this id (ADR 0128), which is therefore no
-- principal: a member, a grant and a sign-in each need a row here.
alter table principals add constraint principals_not_codehub
    check (id <> '00000000-0000-7000-8000-000000000000') not valid;
alter table principals validate constraint principals_not_codehub;

-- Records a landing and moves `main` to it, where all it rests on is as it was read. `landing`
-- holds the keys of the locks, the attempt, what was read, and the rows to write, each by its
-- table's columns.
--
-- The locks come first, each statement of a volatile function reading what was committed when it
-- began, so what is read after them is what was committed while they were waited for. A refusal
-- is raised within the block and caught at its end, which takes back what the block wrote.
--
-- The answer is `landed`, `repeated` for an attempt that landed before, `reused` for one that did
-- something else, `moved`, `term`, `rules`, `permissions`, `edits` where another version was the
-- first with the edits, which `change` and `version` then name, or `expired`.
create function ledger.land(landing jsonb) returns table (
    answer text, name text, "position" bigint, change bigint, version bigint, draft bytea,
    instance bigint, draft_version bigint
) language plpgsql volatile as $$
#variable_conflict use_column
declare
    in_repository constant bigint := (landing->'moved'->>'repository')::bigint;
    asked_by constant uuid := (landing->'attempt'->>'principal')::uuid;
    judged constant uuid := (landing->'change'->>'who_principal')::uuid;
    in_organisation constant text := landing->>'organisation';
    expected constant bytea := (landing->>'expected')::bytea;
    arriving constant bytea := (landing->>'target')::bytea;
    first_change bigint;
    first_version bigint;
    written bigint;
begin
    perform pg_advisory_xact_lock_shared(1, 0);
    perform pg_advisory_xact_lock_shared(2, (landing->>'permissions_lock')::integer);
    perform pg_advisory_xact_lock_shared(3, (landing->>'rules_lock')::integer);

    insert into ledger.attempts
        select r.* from jsonb_populate_record(null::ledger.attempts, landing->'attempt') r
        on conflict do nothing;
    get diagnostics written = row_count;
    if written = 0 then
        return query select
            case when a.repository = in_repository and a.record = 'moves'
                and cardinality(m.arrived_changes) = 1
                and a.draft is not distinct from (landing->'attempt'->>'draft')::bytea
                and a.instance is not distinct from (landing->'attempt'->>'instance')::bigint
                and (m.undoes_ref, m.undoes_position) is not distinct from (
                    (landing->'moves'->-1->>'undoes_ref')::bytea,
                    (landing->'moves'->-1->>'undoes_position')::bigint)
                then 'repeated' else 'reused' end,
            m.after_name, m.position, m.arrived_changes[1], m.arrived_versions[1],
            a.draft, a.instance, a.version
            from ledger.attempts a left join ledger.moves m on m.record_digest = a.record_digest
            where a.principal = asked_by and a.id = (landing->'attempt'->>'id')::uuid;
        return;
    end if;

    begin
        if not exists (select from ledger.term t
            where t.term = (landing->>'term')::bigint and t.timeline = ledger.timeline()) then
            raise exception using errcode = 'LAND0', message = 'term';
        end if;
        if (select r.position from ledger.refs r
                where r.repository = in_repository and r.ref = 'rules'::bytea)
            is distinct from (landing->>'rules')::bigint then
            raise exception using errcode = 'LAND0', message = 'rules';
        end if;
        if not exists (select from repositories r join organisations o on o.name = r.organisation
                where r.id = in_repository and r.organisation = in_organisation
                    and r.deleted_at is null and not r.hidden and o.deleted_at is null)
            or (landing->>'admin')::boolean and not exists (select from members m
                where m.organisation = in_organisation and m.principal = judged
                    and m.role = 'admin')
            or exists (select from jsonb_to_recordset(landing->'grants')
                    as used (team text, prefix bytea, access text)
                where not exists (select from grants g
                        where used.team is null and g.organisation = in_organisation
                            and g.principal = judged and g.repository = in_repository
                            and g.prefix = used.prefix and g.access = used.access)
                    and not exists (select from team_grants g
                        join team_members m on m.organisation = g.organisation and m.team = g.team
                        where g.team = used.team and g.organisation = in_organisation
                            and m.principal = judged and g.repository = in_repository
                            and g.prefix = used.prefix and g.access = used.access))
            or clock_timestamp() >= (landing->>'answers_until')::timestamptz then
            raise exception using errcode = 'LAND0', message = 'permissions';
        end if;

        if landing->'version'->>'edits' is not null then
            insert into ledger.edits as row (repository, edits, first_change, first_version, count)
                select in_repository, v.edits, v.first_change, v.first_version, 1
                from jsonb_populate_record(null::ledger.versions, landing->'version') v
                on conflict (repository, edits) do update set count = row.count + 1
                returning row.first_change, row.first_version into first_change, first_version;
            if (first_change, first_version) is distinct from (
                (landing->'version'->>'first_change')::bigint,
                (landing->'version'->>'first_version')::bigint) then
                raise exception using errcode = 'LAND0', message = 'edits';
            end if;
        end if;

        -- The pointer every server reads until F8 (issue #497), and the row that a landing here
        -- and one by a server that records nothing contend for.
        if expected is null then
            insert into refs (repository, name, target) values (in_repository, 'main', arriving)
                on conflict do nothing;
        else
            update refs r set target = arriving
                where r.repository = in_repository and r.name = 'main' and r.target = expected;
        end if;
        get diagnostics written = row_count;
        if written = 0 or (select r.last_move from ledger.refs r
                where r.repository = in_repository and r.ref = 'main'::bytea)
            is distinct from (landing->>'last_move')::bytea then
            raise exception using errcode = 'LAND0', message = 'moved';
        end if;
        if clock_timestamp() >= (landing->>'held_until')::timestamptz then
            raise exception using errcode = 'LAND0', message = 'expired';
        end if;

        insert into ledger.changes
            select r.* from jsonb_populate_record(null::ledger.changes, landing->'change') r;
        insert into ledger.versions
            select r.* from jsonb_populate_record(null::ledger.versions, landing->'version') r;
        insert into ledger.bodies
            select r.* from jsonb_populate_record(null::ledger.bodies, landing->'used') r;
        insert into ledger.moves
            select r.* from jsonb_array_elements(landing->'moves') movement,
                jsonb_populate_record(null::ledger.moves, movement) r;
        insert into ledger.refs
            select r.* from jsonb_populate_record(null::ledger.refs, landing->'moved') r
            on conflict (repository, ref) do update set position = excluded.position,
                name = excluded.name, digest = excluded.digest, last_move = excluded.last_move;
        insert into owed_checks (repository, changeset, written_at)
            values (in_repository, arriving, extract(epoch from clock_timestamp())::bigint)
            on conflict (repository, changeset) do update
                set written_at = excluded.written_at, lease_expires_at = null;
        return query select 'landed', landing->'moved'->>'name',
            (landing->'moved'->>'position')::bigint, (landing->'change'->>'change')::bigint,
            (landing->'version'->>'version')::bigint, null::bytea, null::bigint, null::bigint;
        return;
    exception when sqlstate 'LAND0' then
        answer := sqlerrm;
    end;

    delete from ledger.attempts a
        where a.principal = asked_by and a.id = (landing->'attempt'->>'id')::uuid;
    if answer = 'moved' then
        name := (select 'sha256:' || encode(r.target, 'hex') from refs r
            where r.repository = in_repository and r.name = 'main');
    end if;
    change := first_change;
    version := first_version;
    return next;
end
$$;
