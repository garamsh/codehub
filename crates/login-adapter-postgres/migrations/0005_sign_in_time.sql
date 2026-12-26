-- When a person signed in, and what an authorization request asks its ID token to repeat (issue
-- #618). Times are seconds since 1970-01-01T00:00:00Z.
-- `sessions.authenticated_at` is null for a session kept by the version before this one, which
-- counts as no recent sign-in. `authorization_codes.authenticated_at` is the approving session's,
-- null where that is, and `nonce` is the request's, null where it carried none.
set local lock_timeout = '5s';

alter table login.sessions add column authenticated_at bigint;
alter table login.authorization_codes
    add column nonce text,
    add column authenticated_at bigint;
