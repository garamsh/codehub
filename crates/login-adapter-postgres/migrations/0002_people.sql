-- People, who sign in to the login module (ADR 0108, step 2). Times are seconds since
-- 1970-01-01T00:00:00Z, and every token and code is kept as the SHA-256 of what is presented.
-- `people` holds each person under the opaque subject their tokens name; `suspended` is set by an
-- admin, and while it is the person signs in by no session or recovery code and introspection
-- answers their tokens inactive.
-- `invitations` holds an invitation until it is accepted, which forgets it, or expires;
-- `invited_by` is the admin who made it, null for one no person made, as the operator's command
-- makes the first admin's, and a suspension of that admin forgets it.
-- `recovery_codes` holds a person's unused recovery codes: a code is forgotten when it is used.
-- `sessions` holds a signed-in person's sessions until they end or the person signs out.
-- `attempts` holds when each attempt counted under a limit was admitted, by the key it is counted
-- under; a success withdraws its own attempt, and the failures before it stay counted.
create table login.people (
    subject uuid primary key,
    name text not null,
    admin boolean not null,
    suspended boolean not null default false,
    created_at bigint not null
);

create table login.invitations (
    token_hash bytea primary key,
    name text not null,
    admin boolean not null,
    invited_by uuid references login.people (subject) on delete cascade,
    expires_at bigint not null
);

create index invitations_expiry on login.invitations (expires_at);
create index invitations_inviter on login.invitations (invited_by);

create table login.recovery_codes (
    code_hash bytea primary key,
    subject uuid not null references login.people (subject) on delete cascade
);

create index recovery_codes_subject on login.recovery_codes (subject);

create table login.sessions (
    token_hash bytea primary key,
    subject uuid not null references login.people (subject) on delete cascade,
    expires_at bigint not null
);

create index sessions_subject on login.sessions (subject);
create index sessions_expiry on login.sessions (expires_at);

create table login.attempts (
    key text not null,
    admitted_at bigint not null
);

create index attempts_key on login.attempts (key, admitted_at);
