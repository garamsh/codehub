-- When each check's job was last queued, last claimed and ended, in seconds since 1970 by the
-- database's clock, which the answers of checks report (issue #595). A job that waits, or that
-- passed from the cache or was skipped, was never queued or claimed.
--
-- Expand-only: nullable columns, which PostgreSQL adds without rewriting the table, and which the
-- previous version neither reads nor writes. A job recorded before this, or moved by the previous
-- version during the rollout, says nothing for the time it missed. The statement gives up on its
-- lock after a bounded wait, as in `0041_actors.sql`.
set local lock_timeout = '5s';

alter table jobs
    add column queued_at bigint,
    add column started_at bigint,
    add column ended_at bigint;
