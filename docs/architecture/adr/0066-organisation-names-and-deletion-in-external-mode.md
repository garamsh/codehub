# ADR 0066: In external mode an organisation takes any valid name the decision point allows, and is deleted only by an explicit, decided call

> Status: accepted
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

In external mode an organisation is created on first use under the name in the request, when the decision point allows `CreateOrganisation` (ADR 0030). `docs/architecture/access.md` left open whether codehub should also ask whether the name exists on the decision point's side, and how an organisation is deleted in that mode and what the decision point is asked for it. Nothing deletes an organisation or a repository today, in either mode, and what a deletion removes and whether a bundle recovers it are open in `docs/architecture/tenancy.md`, which issue #335 builds.

garam, the decision point of the `grn` profile, answers `unauthorized_client` for an organisation it does not hold, which codehub reads as a denial (ADR 0043), so no organisation garam lacks is created. garam#2085 installs codehub in every garam organisation, so every organisation garam holds is one codehub may serve.

Alternatives not taken:

- **Ask the decision point whether the name exists.** AuthZEN 1.0 has no such call, so it would be a vendor extension, and the allow of `CreateOrganisation` already is the decision point's answer that this caller may use this name.
- **Delete an organisation when the decision point stops allowing it**, on a denial or on `unauthorized_client`. A misconfigured policy or an outage on the other side would then destroy data, and a denial says only that this caller may not act now.
- **Leave deletion to the outside layer alone**, through a feed into codehub. The outside layer would hold a write path into codehub that no decision governs, and the PostgreSQL default would still need its own.

## Decision

- In external mode an organisation is created under any name codehub's rules for organisation names accept, once the decision point allows `CreateOrganisation`. Nothing else is asked.
- An organisation is deleted only by an explicit API call naming it, in both modes. The call asks the decision port one new action on the organisation: `DeleteOrganisation`, sent as `delete_organisation` in the plain profile and `codehub:org.delete` in the `grn` profile. In the PostgreSQL default an admin of the organisation is allowed it.
- codehub deletes nothing on inference: no denial, no `unauthorized_client`, and no absence on the outside layer deletes or closes an organisation.
- A deletion is reported through the directory-change port: each of the organisation's repositories as a repository deletion through the outbox (ADR 0044), then the organisation's own.
- What a deletion removes, when, and whether a bundle recovers it are `tenancy.md`'s, as is repository deletion.

## Consequences

- A mistyped name from a caller the decision point allows still creates an organisation (ADR 0030); the decision point's policy is what prevents it.
- garam's policy must allow `codehub:org.delete` before any garam organisation can be deleted in codehub; garam's contract (ADR 0043) lists no such action yet, so that is garam's to add.
- An organisation the outside layer has removed stays in codehub, refused by the decision point, until something calls the deletion.

## Signs the decision was wrong

- Organisations accumulate in codehub that their outside layer removed long ago, and operators delete them by hand.
- Lazily created organisations under mistyped names reach operators often enough that a name check is asked for.
