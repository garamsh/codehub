-- What a session was signed in with and for (issue #618).
-- `sessions.passkey` is the passkey it was signed in with, whose deletion ends it. Null for a session a recovery code or an invitation signed in, and for one kept by the
-- version before this one, which ends when it expires, at most 12 hours after it was signed in.
-- `sessions.signed_in_for` is the SHA-256 of the authorization request that sent the person to the
-- sign-in, which that request alone reads as its own; null where none did.
set local lock_timeout = '5s';

alter table login.sessions
    add column passkey bytea references login.passkeys (credential_id) on delete cascade,
    add column signed_in_for bytea;

create index sessions_passkey on login.sessions (passkey);
