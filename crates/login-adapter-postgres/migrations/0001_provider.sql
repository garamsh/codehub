-- The OpenID Connect provider's state, in the login module's own schema (ADR 0108), which the
-- migrator creates before this runs. Times are seconds since 1970-01-01T00:00:00Z. Every code and
-- token is kept as the SHA-256 of what is presented, never as itself.
-- `device_authorizations` holds a device authorization (RFC 8628) until it expires or its tokens
-- are issued: pending while `subject` is null and `denied` is false.
-- `authorization_codes` holds an approved code until it expires: `redeemed` is set in the
-- statement that finds it unset, and `grant_id` names the grant created for it. One presented again
-- once redeemed sets `presented_again`, which revokes that grant and keeps one from being created
-- for it from then (RFC 6749, section 4.1.2).
-- `grants` is what a person approved for a client: every token is issued under one, and `revoked`
-- ends them all at once. `expires_at` is when its last token expires; the grant and its tokens are
-- forgotten after that.
-- `refresh_tokens` are rotated at each use: `used` is set in the statement that finds it unset, and
-- a used one presented again revokes its grant.
-- `access_tokens` are kept so that introspection reads their grant.
create table login.device_authorizations (
    device_code_hash bytea primary key,
    user_code text not null unique,
    client_id text not null,
    scope text not null,
    expires_at bigint not null,
    poll_interval integer not null,
    last_polled_at bigint,
    subject uuid,
    denied boolean not null default false,
    check (not (denied and subject is not null))
);

create index device_authorizations_expiry on login.device_authorizations (expires_at);

create table login.authorization_codes (
    code_hash bytea primary key,
    client_id text not null,
    redirect_uri text not null,
    code_challenge text not null,
    scope text not null,
    subject uuid not null,
    expires_at bigint not null,
    redeemed boolean not null default false,
    presented_again boolean not null default false,
    grant_id uuid,
    check (redeemed or not presented_again),
    check (redeemed or grant_id is null)
);

create index authorization_codes_expiry on login.authorization_codes (expires_at);

create table login.grants (
    id uuid primary key,
    subject uuid not null,
    client_id text not null,
    scope text not null,
    expires_at bigint not null,
    revoked boolean not null default false
);

create index grants_expiry on login.grants (expires_at);

alter table login.authorization_codes
    add foreign key (grant_id) references login.grants (id) on delete set null;

create table login.refresh_tokens (
    token_hash bytea primary key,
    grant_id uuid not null references login.grants (id) on delete cascade,
    expires_at bigint not null,
    used boolean not null default false
);

create index refresh_tokens_grant on login.refresh_tokens (grant_id);

create table login.access_tokens (
    token_hash bytea primary key,
    grant_id uuid not null references login.grants (id) on delete cascade,
    token_id text not null,
    scope text not null,
    issued_at bigint not null,
    expires_at bigint not null
);

create index access_tokens_grant on login.access_tokens (grant_id);
create index access_tokens_expiry on login.access_tokens (expires_at);
