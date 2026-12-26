-- The party that acted for a principal, read from the token's `act` (ADR 0101): who opened a draft,
-- who started a run, and who deleted an organisation or a repository, beside the principal the
-- row already names. An actor is no principal, so it is kept as its issuer's and subject's text,
-- both null where the principal acted itself.
--
-- Expand-only: every column is nullable, so the previous version's writes still meet the tables
-- and are read as made by the principal itself. Each pair's constraint is added without scanning
-- the table and validated after, and the statements give up on a lock after a bounded wait.
-- Both steps share the migration's one transaction, so the validating scan still holds the lock the
-- add took; at the tables' present sizes that scan is short (a million rows in about 0.2 s).
set local lock_timeout = '5s';

alter table drafts
    add column actor_issuer text,
    add column actor_subject text;
alter table drafts add constraint drafts_actor
    check ((actor_issuer is null) = (actor_subject is null)) not valid;
alter table drafts validate constraint drafts_actor;

alter table runs
    add column actor_issuer text,
    add column actor_subject text;
alter table runs add constraint runs_actor
    check ((actor_issuer is null) = (actor_subject is null)) not valid;
alter table runs validate constraint runs_actor;

alter table organisations
    add column deleted_by_actor_issuer text,
    add column deleted_by_actor_subject text;
alter table organisations add constraint organisations_deleted_by_actor
    check ((deleted_by_actor_issuer is null) = (deleted_by_actor_subject is null)) not valid;
alter table organisations validate constraint organisations_deleted_by_actor;

alter table repositories
    add column deleted_by_actor_issuer text,
    add column deleted_by_actor_subject text;
alter table repositories add constraint repositories_deleted_by_actor
    check ((deleted_by_actor_issuer is null) = (deleted_by_actor_subject is null)) not valid;
alter table repositories validate constraint repositories_deleted_by_actor;

-- The previous version deletes and undeletes without the actor columns during the rollout. A
-- change of `deleted_at` that leaves them as they were clears them, so that its deletion is read
-- as made by the principal itself and its undeletion leaves no actor behind; the new version
-- writes them in the same statement as `deleted_at`.
create function deleted_by_actor_columns() returns trigger language plpgsql as $$
begin
    if new.deleted_at is distinct from old.deleted_at
        and new.deleted_by_actor_issuer is not distinct from old.deleted_by_actor_issuer
        and new.deleted_by_actor_subject is not distinct from old.deleted_by_actor_subject then
        new.deleted_by_actor_issuer := null;
        new.deleted_by_actor_subject := null;
    end if;
    return new;
end
$$;

create trigger organisations_deleted_by_actor before update on organisations
    for each row execute function deleted_by_actor_columns();
create trigger repositories_deleted_by_actor before update on repositories
    for each row execute function deleted_by_actor_columns();
