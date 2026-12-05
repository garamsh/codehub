-- When each draft was opened, last recorded into or last described, which expiry reads (ADR 0075).
-- A draft already held counts from this migration. A trigger stamps the column, so that what the
-- previous version records or describes after the migration is stamped too.
set local lock_timeout = '5s';

-- now() is not volatile, so the column is added without rewriting the table.
alter table drafts add column recorded_at timestamptz not null default now();

create function drafts_stamp_recorded_at() returns trigger
language plpgsql as $$
begin
    new.recorded_at := now();
    return new;
end
$$;

create trigger drafts_recorded_at
before update of version, description on drafts
for each row execute function drafts_stamp_recorded_at();
