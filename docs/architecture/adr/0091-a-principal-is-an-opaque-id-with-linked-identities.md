# ADR 0091: A principal is named by an opaque internal id, and the identities it signs in with are linked to it

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0027 identifies a principal by the issuer and subject of the token it presents, and ADR 0085 has `GET /v1/principal` answer those two. Grants, runner registrations, workspaces and the member API all carry that pair. The pair is the issuer's naming, not codehub's: when the issuer changes, the same person becomes a different principal.

Issue #446 ("정해진 것", 로그인) adds a login module in the same install with external OIDC beside it, and says people are identified by an internal principal id and a list of linked identities. Issue #446 ("정해진 것", 서버 사이 인증) adds SPIFFE mTLS between servers, and issue #447 (item 12) makes linking a SPIFFE ID to a principal one kind of that linking. So one principal can be reached by several identities, from more than one issuer or trust domain. Issue #447 (item 1) fixes the form before the login module and before the first operating data.

Alternatives not taken:

- **Keeping (issuer, subject) as the key, with an alias table.** Every stored reference would still name one issuer's subject, and a switch of issuer would rewrite them.
- **An id that carries meaning** (an email address, a user name). It changes when the person's details change, and it leaks what the opaque id does not.
- **A sequential integer id.** It tells how many principals exist and in what order they came, across organisations.

## Decision

- **A principal is named by an opaque internal id, a UUIDv7**, assigned by codehub. It carries no meaning a client may read.
- **The issuer and subject of a verified token are a linked identity** of a principal. A principal has a list of them; each (issuer, subject) pair is linked to at most one principal. A SPIFFE ID presented over mTLS is linked the same way (issue #447, item 12).
- **A verified identity linked to no principal is given a new principal**, holding no grant, as any verified caller is a principal holding nothing until granted today (ADR 0021, issue #437).
- **The core resolves each verified identity to its principal's id**, and everything after verification works with the id. ADR 0027's one kind of principal stands: the id says nothing of whether the principal is a person or a bot.
- **Stored references use the id**: grants and memberships, runner registrations, workspaces and audit records.
- **`GET /v1/principal` answers the caller's id**, beside the identity the token was verified as. This supersedes ADR 0085's answer of only the issuer and the subject; that `ch` reads no token and asks the server stands.
- **The member API names a principal by its id**, and so do the requests that register a runner.
- **An AuthZEN subject's id is the principal's id** (issue #447, item 1). How this meets the `grn` profile, where garam decides for the GRN in a token's `sub` (ADR 0043, ADR 0087), is not decided here: it is an open question in `access.md`, raised on issue #437.
- **It lands before the login module** (issue #447, item 1), so the login module's users and an outside issuer's are linked identities from the start.
- This supersedes ADR 0027's "the identity port returns a principal, identified by issuer and subject". ADR 0027's one kind of principal, and a token's origin being the issuer's and the client's, stand.

## Consequences

- A principal keeps its id, its grants and its registrations when an identity is added or the issuer changes, as long as the new identity is linked to it.
- Verification costs one more lookup: from (issuer, subject) or a SPIFFE ID to the id.
- A client that shows who a caller is shows the id, which means nothing to a reader without the linked identities beside it.
- Rows written with (issuer, subject) are moved to ids by a migration; there are none in operation.
- An outside decision point that knew principals by their issuer's subject must know codehub's id, or be sent the identity as well; the open question in `access.md` is which.

## Signs the decision was wrong

- Operators routinely need to find a principal by an identity and the id gets in the way, so the identity becomes the key again in practice.
- Two principals have to be merged because a person reached codehub through two identities before they were linked, often enough that a merge operation is the main work of linking.
- A decision point cannot be given the id and keeps deciding on the issuer's subject, so the id is a second name nobody decides on.
