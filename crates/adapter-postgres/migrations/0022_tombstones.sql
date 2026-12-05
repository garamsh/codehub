-- Deleting an organisation or a repository leaves a tombstone until it is purged (ADR 0072):
-- `deleted_at` is seconds since 1970-01-01T00:00:00Z and `deleted_by_*` the principal, all null
-- where it is not deleted. `deleted_with_organisation` says the repository was deleted by its
-- organisation's deletion, so that undeleting the organisation brings back those alone.
--
-- Every column is nullable or has a default, so the previous version's writes still meet the
-- table; adding them scans nothing, and the statements give up rather than queue behind a long
-- transaction.
set local lock_timeout = '5s';

alter table organisations
    add column deleted_at bigint,
    add column deleted_by_issuer text,
    add column deleted_by_subject text;

alter table repositories
    add column deleted_at bigint,
    add column deleted_by_issuer text,
    add column deleted_by_subject text,
    add column deleted_with_organisation boolean not null default false;
