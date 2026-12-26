-- A repository's description, which the screens show (issue #592). A constant default adds the
-- column without rewriting the table, and a row the previous version writes takes it.
set local lock_timeout = '5s';

alter table repositories add column description text not null default '';
