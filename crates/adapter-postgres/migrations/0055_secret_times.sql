-- When each job secret's value was last set, in Unix seconds, to be shown beside its name.
--
-- Expand-only: a nullable column the previous version neither reads nor writes. A secret set
-- before this migration, or by the previous version since, has none or keeps the one it had.
set local lock_timeout = '5s';

alter table job_secrets add column updated_at bigint;
