-- A repository an import is still writing: it holds its name and is not found (ADR 0071).
-- Expand-only: the default keeps the previous version's inserts working. A constant default adds
-- no table rewrite; the timeout bounds the wait for the exclusive lock the column takes.
set local lock_timeout = '2s';
alter table repositories add column hidden boolean not null default false;
