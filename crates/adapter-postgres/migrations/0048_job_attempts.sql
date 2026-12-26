-- How many times a runner has claimed each check's job, which the job identity token carries as
-- `attempt` (ADR 0094): a claim counts one more, and a release or a lapsed lease leaves the count.
--
-- Expand-only: a column with a constant default, which PostgreSQL adds without rewriting the
-- table, and which the previous version neither reads nor writes. A claim the previous version
-- makes during the rollout does not count, so a job claimed then repeats the attempt before it.
-- The statement gives up on its lock after a bounded wait, as in `0041_actors.sql`.
set local lock_timeout = '5s';

alter table jobs add column attempt integer not null default 0;
