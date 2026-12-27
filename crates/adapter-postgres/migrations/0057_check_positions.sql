-- How far along main the checks of each repository are planned (ADR 0129).
--
-- Expand-only: a table the previous version never reads. The previous version goes on writing and
-- claiming `owed_checks`, and planning a changeset twice queues nothing twice.
set local lock_timeout = '5s';

create table check_positions (
    repository bigint primary key references repositories (id),
    -- The last changeset on main whose checks are queued; null before the first.
    planned bytea check (length(planned) = 32),
    -- The position of the ledger's move it arrived with, where the ledger records one.
    ledger_position bigint,
    lease_expires_at bigint,
    served_at bigint not null default 0
);

-- A repository that owes nothing is planned up to where its main is. One that owes checks gets no
-- row: it is planned from the oldest changeset on main that it owes, when first claimed.
insert into check_positions (repository, planned)
    select r.repository, r.target from refs r
    where r.name = 'main'
        and not exists (select from owed_checks o where o.repository = r.repository);

-- What the checks system states of a check (ADR 0129). Each column is left null by the previous
-- version, and by every statement that is not a check's.
alter table ledger.statements
    add column content_check bytea,
    add column content_path bytea,
    add column content_definition bytea,
    add column content_key bytea,
    add column content_report bytea;

-- Whether the ledger has been told how a job ended. The jobs there are when this runs are not
-- told of; every job written after it, by this version or the previous one, is.
alter table jobs add column stated boolean not null default true;
alter table jobs alter column stated set default false;

-- The checks system states under this id, which is therefore no principal, as codehub's is not
-- (ADR 0128).
alter table principals add constraint principals_not_checks
    check (id <> '00000000-0000-7000-8000-000000000001') not valid;
alter table principals validate constraint principals_not_checks;
