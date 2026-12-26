-- When each attempt in `attempts` stops being counted, its admission plus its limit's window, so
-- that admitting any attempt forgets every key's expired ones (issue #599). No release holds
-- `0002`, so an attempt kept before this one is not counted again.
alter table login.attempts add column expires_at bigint not null default 0;
alter table login.attempts alter column expires_at drop default;

create index attempts_expiry on login.attempts (expires_at);
