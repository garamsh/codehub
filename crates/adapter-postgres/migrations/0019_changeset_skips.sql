-- Skip lists over first parents (ADR 0081): each changeset's depth and one jump pointer after
-- Myers (1983). Derived data, so rebuildable from `changesets`.

-- The one lock on an existing table, the foreign key's on `repositories`, is taken after the
-- backfill and given up on after a bounded wait.
set local lock_timeout = '5s';

create table changeset_skips (
    repository bigint not null,
    changeset bytea not null check (length(changeset) = 32),
    depth bigint not null check (depth >= 0),
    parent bytea check (length(parent) = 32),
    jump bytea check (length(jump) = 32),
    jump_depth bigint check (jump_depth >= 0),
    primary key (repository, changeset),
    check ((parent is null) = (depth = 0)),
    check ((jump is null) = (depth = 0)),
    check ((jump_depth is null) = (depth = 0))
);

-- Backfill in log order, parents before children: the roots, then one depth at a time. The first
-- parent sits at a fixed offset of format version 1 of the changeset encoding (ADR 0016).
create temporary table skip_backfill on commit drop as
    select repository,
           id,
           case
               when substring(encoding from 3 for 4) = '\x00000000'::bytea then null
               else substring(encoding from 12 for 32)
           end as parent
    from changesets;

create index on skip_backfill (repository, parent);
create index changeset_skips_backfill_depth on changeset_skips (depth);

insert into changeset_skips (repository, changeset, depth)
    select repository, id, 0 from skip_backfill where parent is null;

do $$
declare
    level bigint := 0;
    added bigint;
begin
    loop
        level := level + 1;
        insert into changeset_skips (repository, changeset, depth, parent, jump, jump_depth)
            select c.repository,
                   c.id,
                   level,
                   p.changeset,
                   case
                       when p.depth - p.jump_depth = p.jump_depth - j.jump_depth then j.jump
                       else p.changeset
                   end,
                   case
                       when p.depth - p.jump_depth = p.jump_depth - j.jump_depth
                           then j.jump_depth
                       else p.depth
                   end
            from changeset_skips p
            join skip_backfill c on c.repository = p.repository and c.parent = p.changeset
            left join changeset_skips j
                on j.repository = p.repository and j.changeset = p.jump
            where p.depth = level - 1;
        get diagnostics added = row_count;
        exit when added = 0;
    end loop;
end
$$;

drop index changeset_skips_backfill_depth;

alter table changeset_skips
    add foreign key (repository) references repositories (id);
