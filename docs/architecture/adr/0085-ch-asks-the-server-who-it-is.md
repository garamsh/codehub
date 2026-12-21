# ADR 0085: `ch` learns the caller's identity from the server, and reads no token

> Status: accepted; the answer of only `issuer` and `subject` superseded by ADR-0091
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

`ch` needs the caller's issuer and subject in two places: `login` says who logged in, and `member add` and `member remove` default `--issuer` to the caller's own. It took both by decoding the access token as a JWT. RFC 6749 §1.4 leaves an access token's format to the issuer and calls it usually opaque to the client, and the server accepts opaque tokens by introspection (ADR 0029). Against an issuer that hands them out, no person could log in (issue #401).

Alternatives not taken:

- **Read the ID token of the `openid` scope.** It answers `login` only: a token source (ADR 0031) brings no ID token, so the `--issuer` default would still need the access token. It also says what the issuer told the client, which need not be what the server verifies: under introspection a response without `iss` takes the configured issuer.
- **Ask the issuer's UserInfo or introspection endpoint.** UserInfo is OpenID Connect's alone and answers no issuer, and introspection needs a client secret `ch` does not hold.
- **Keep decoding where the token is a JWT, and ask only otherwise.** Two sources for one fact, of which one is unverified.

## Decision

`GET /v1/principal` answers `{"issuer", "subject"}` of the principal the server verified the bearer token to be. It is a user route: authenticated and rate limited like any other, and it needs no grant.

`ch` does not read the access token. `login` asks the server before it saves its state and saves nothing where the answer is not given. `member add` and `member remove` without `--issuer` ask the server.

## Consequences

- A token of any format works, and what `ch` shows is what grants and memberships are matched against.
- `login` needs the server reachable and accepting the token. A token the server refuses fails the login, where before it was saved and failed at the next command.
- `member add` and `member remove` without `--issuer` make one more request.
- A `ch` newer than its server, against one without the route, fails `login` and the `--issuer` default; the server is upgraded first.

## Signs the decision was wrong

- A person has to log in while the server cannot be reached.
- A client needs a claim about the caller that the server does not keep, such as a display name.
