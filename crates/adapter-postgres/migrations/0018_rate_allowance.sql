-- The buckets the replicas share for the rate limit across them (ADR 0063): one row per principal
-- that called lately. `full_at` is when its bucket is full again, so a row whose time has passed
-- says nothing an absent row does not and is deleted. `granted` is what the last take was given,
-- which the statement that writes it reads back. The table is new, so no lock is held on a table
-- in use.
create table rate_allowance (
    issuer text not null,
    subject text not null,
    full_at timestamptz not null,
    granted bigint not null,
    primary key (issuer, subject)
);
create index rate_allowance_full_at on rate_allowance (full_at);
