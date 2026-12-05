# ADR 0065: codehub receives no provisioning, and the SCIM intake is dropped

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0006 names SCIM 2.0 for provisioning, and `docs/architecture/access.md` lists a driving provisioning intake port served by a SCIM server, with its scope open: Users, Groups or both, and how provisioned groups reach the policy engine. Nothing of it is built: no crate under `crates/` names SCIM or provisioning (`grep -rniE 'scim|provision' --include=*.rs crates`, which matches neither, while the same expression over `docs/architecture/access.md` matches the port's row).

What provisioning would carry, and where each already lives:

- **Who exists.** The core holds no user directory (ADR 0006). It knows a principal only as the issuer and subject of a verified token (ADR 0027), and keeps it only where a grant, a membership, a draft or a run names it.
- **Who has left.** The identity provider stops issuing a departed principal's tokens. Introspection refuses its token at once; a JWT holds until it expires (ADR 0029). OpenID Connect Core 1.0 §2 has an issuer never reassign a subject, so a grant left behind is never inherited.
- **Groups.** In external mode the decision point reads its own entities (ADR 0030), garam's included, where a bot's grants are Cedar policies of its organisation (garam ADR-0189 decision 4, garam `dev` at `22bed766cf59dabca076cc3956900c5b679332ad`). The PostgreSQL default grants to one principal at a time (ADR 0021) and has no groups.

Alternatives not taken:

- **Serve SCIM Users and Groups, as `access.md` recommended.** The core would hold a copy of a directory that the identity provider or the decision point already owns, and keep it in step, which is the user directory ADR 0006 keeps out.
- **Serve SCIM Users only, to remove a departed user's grants.** The grants of a principal whose tokens are no longer issued grant nothing, and an administrator removes them with `member remove`.
- **Give the PostgreSQL default groups.** A deployment that needs groups runs a decision point that has them (ADR 0064).

## Decision

- The core receives no provisioning. The provisioning intake port and its SCIM adapter are dropped before they are built. This supersedes ADR 0006's "SCIM 2.0 for provisioning", its provisioning port, and the provisioning source among what an adapter change replaces.
- A principal's lifecycle is the identity provider's: the core learns of a principal only from a verified token.
- Groups, and every attribute of a principal a policy reads, are the decision point's. The PostgreSQL default grants to principals and has no groups.

## Consequences

- In the PostgreSQL default, the grants and memberships of a departed principal stay until an administrator removes them. They grant nothing while no token names that principal.
- In JWT mode a departed principal keeps access until its last token expires (ADR 0029).
- `access.md` loses the provisioning intake port and the SCIM row of its standards table.

## Signs the decision was wrong

- Operators of the PostgreSQL default ask for grants to be removed when a directory deactivates a user, or for groups, rather than move to an external decision point.
- An audit needs a principal's name or attributes, which only a directory copy in the core would give.
