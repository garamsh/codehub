-- The scope of the bot's token a run was started with (ADR 0102), so that the run's changes are
-- written back under it once the token has expired: its space-separated values, null where no
-- actor started the run.
--
-- Expand-only: a nullable column the previous version neither reads nor writes. A run a bot
-- started under the previous version has an actor and no scope, and writes nothing back. The
-- constraint is added without scanning the table and validated after, and the statements give up
-- on a lock after a bounded wait, as in `0041_actors.sql`.
set local lock_timeout = '5s';

alter table runs add column actor_scope text;
alter table runs add constraint runs_actor_scope
    check (actor_scope is null or actor_issuer is not null) not valid;
alter table runs validate constraint runs_actor_scope;
