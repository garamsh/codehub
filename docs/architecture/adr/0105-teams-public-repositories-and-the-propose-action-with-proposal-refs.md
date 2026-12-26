# ADR 0105: The self-managed authorisation adds teams, public repositories and a `propose` action with proposal refs

> Status: accepted; the changeset a proposal ref points at superseded by ADR-0112, and a bundle carrying no proposal ref by ADR-0113; a proposal as a commit alone superseded by ADR-0115, and approvals kept outside codehub by ADR-0116
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Issue #446 decided (sauce, 2026-12-20) that authorisation is either the self-managed one or AuthZEN, and that the self-managed one gains team permissions, the reading of a public project and a permission to propose changes (issue #437 item 2). Until now it holds admins, members and per-member path-prefix grants alone (ADR 0021). Issue #447 item 13 decided that codehub itself holds a namespace of proposal refs and the `propose` permission only, and that the review's data model and screens live outside codehub, in garam, as Scion keeps review in a system of its own. ADR 0074 closed the ref namespace to `main`, `last-green`, `last-green/<folder>` and `release/<name>`; item 13 is the decision that opens it by one kind.

The first release is for operation inside the organisation and serves nothing publicly (issue #446). In external mode the decision point holds groups and attributes (ADR 0066), so none of this reaches it beyond the action's name.

Alternatives not taken:

- **Teams with roles of their own**, a team admin beside the organisation's. Roles stay two (ADR 0021); a team only carries grants.
- **Nested teams.** An inheritance prefix grants cannot express is the sign ADR 0021 names for a policy engine, which codehub does not grow (issue #437: no policy language of its own).
- **Public as a property of the repository in the directory.** Whether a repository is public is a fact the self-managed authorisation evaluates; in external mode the decision point decides it from its own data, so it belongs with the memberships, not with tenancy.
- **A public repository readable without a token.** The first release serves nothing publicly, and every route asks for a bearer token today (ADR 0024); an anonymous caller is a question for public serving (issue #437, needs-sauce).
- **Proposals as branches that land.** ADR 0012 rejects work branches; a proposal ref names a changeset and is never a landing target.
- **`write` including `propose`.** A member holding `write` on one prefix would hold `propose` on the whole repository, since `propose` is granted for the whole repository, and could then draft on every path it reads. Like `run` and `release`, `propose` is included by no other action.
- **A proposer drafting only where it may write.** A proposer is a principal that may not write; without a draft it has nothing to propose.
- **Reviews, comments and approvals in codehub.** Item 13 keeps them outside.

## Decision

**Teams**
- An organisation has teams, each named like an organisation (1 to 63 bytes of lowercase ASCII letters, digits and `-`). A team holds members of the organisation and grants of the same shape as a member's: a repository, a path prefix and an access.
- A member holds its own grants and the grants of every team it is in. Grants only add; there is no deny.
- Only a member may be put in a team, and a principal leaves every team when it leaves the organisation. Deleting a team removes its members' places and its grants.
- Teams are administered by the organisation's admins, under the action that administers members.

**Public repositories**
- An admin may make a repository public and private again. Every authenticated principal may `read` a public repository and every path in it, as a member holding `read` on the whole repository would; nothing else follows from it.

**`propose` and proposal refs**
- `propose` is a new action and access, granted for the whole repository only. It includes no other action, and none includes it; an admin may take it.
- A principal holding `propose` may work in its own draft on the paths it may read: opening, describing, discarding, uploading to and staging in a draft ask `write`, and where `write` is denied, `propose` on the repository with `read` on each path changed. Landing still asks `write` on every path the draft changes. This holds with the self-managed authorisation; under an outside decision point a draft asks `write` alone, since one that does not know `propose` fails the decision, and a failure refuses the call (ADR 0033), so asking it on every denied write would turn each denial into a server error.
- The ref namespace gains `proposal/<name>`, `<name>` of the form of a release name. A proposal ref points at a changeset made of its proposer's draft: the draft's changes on the draft's base as one changeset, authored by the proposer, appended to the log without moving `main`. The draft stays open.
- Creating, moving and deleting a proposal ref asks `propose` on the repository, and creating or moving one asks `read` on every path the draft changes. Each is a compare-and-swap on that ref alone (ADR 0012). A principal who may `read` the repository may read the proposal refs.
- The plain AuthZEN profile names the action `propose`, and the `grn` profile `codehub:repo.propose` (ADR 0043).
- The API, under `/v1/orgs/{org}`: `PUT` and `DELETE teams/{team}`, `teams/{team}/members` and `repos/{repo}/teams/{team}/grants`; `PUT` and `DELETE repos/{repo}/public`; `PUT` and `DELETE repos/{repo}/refs/proposal/{*name}`, the put carrying the draft, the expected target (absent to create) and a message; `GET repos/{repo}/refs` lists the proposal refs too. In external mode the team and public routes are refused as the member routes are (ADR 0030). `ch member add` takes `--propose`.

## Consequences

- An organisation grants a group of members at once, and a repository can be read by the whole install without a grant per principal.
- A principal that may read a repository and holds `propose` can put a change forward without being able to land it; someone holding `write` lands it, through a review that garam keeps.
- A proposal's changeset is in the log but on no first-parent chain of `main`, so object collection (ADR 0083) has to keep what a proposal ref reaches.
- Proposal refs are kept in the same table as `main` and `last-green`, so a repository's purge removes them with its refs. A repository bundle carries `main` and `last-green` only (ADR 0071), and so carries no proposal ref, as it carries no release ref.
- The decision point of a `grn`-profile install has to allow `codehub:repo.propose` before anyone proposes there; whether garam's does is garam's to settle. Until it is decided how a proposer drafts under an outside decision point, only a principal that may write a path drafts it there.

## Signs the decision was wrong

- Teams need nesting, a deny or a team admin, and the default adapter grows into a policy engine.
- Public repositories are asked to be read without a token often enough that a second reading path is kept outside codehub.
- Proposals are landed by hand from a copy of the proposer's draft because nothing lands the proposal's changeset itself.
- Members ask for `propose` on a prefix, because `propose` on the whole repository lets them draft where they should not.
