-- People's passkeys (ADR 0108, step 2). Times are seconds since 1970-01-01T00:00:00Z.
-- `passkeys` holds each registered passkey under the credential id its authenticator chose: its
-- public key as the COSE_Key the authenticator encoded, the signature counter of its last
-- accepted use, whether it was registered as one that may be backed up and whether it was backed
-- up at its last accepted use, and what only its registration reports: the AAGUID its
-- authenticator claims (all zeros where none), the transports the browser reported, kept as they
-- came, at most 16 of at most 32 bytes each, and the name its person gave it, which may be empty.
-- `passkey_ceremonies` holds a ceremony started and not yet finished, under the SHA-256 of what
-- binds it to the browser that started it, until it is taken, which finishing does, or expires.
-- `subject` is the person a registration was started for, signed in by the session whose token
-- hashes to `key_hash`; it is null for a sign-in, whose own token hashes to `key_hash`.
create table login.passkeys (
    credential_id bytea primary key,
    subject uuid not null references login.people (subject) on delete cascade,
    public_key bytea not null,
    sign_count bigint not null,
    backup_eligible boolean not null,
    backed_up boolean not null,
    aaguid bytea not null check (octet_length(aaguid) = 16),
    transports text[] not null check (cardinality(transports) <= 16),
    name text not null,
    created_at bigint not null
);

create index passkeys_subject on login.passkeys (subject);

create table login.passkey_ceremonies (
    key_hash bytea primary key,
    challenge bytea not null,
    subject uuid references login.people (subject) on delete cascade,
    expires_at bigint not null
);

create index passkey_ceremonies_expiry on login.passkey_ceremonies (expires_at);
