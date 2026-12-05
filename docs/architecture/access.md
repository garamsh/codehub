# Access

Who is calling the system and whether the call is allowed: the ports the core uses for identity and authorisation, and the standards their default adapters speak.

## Current decisions

- **The core holds no user directory, issues no identity tokens and evaluates no policy** (ADR 0006). It verifies who is calling and asks whether the call is allowed. It receives no provisioning: a principal's lifecycle is the identity provider's, and groups and a principal's attributes are the decision point's (ADR 0066). The one token it signs is a registry token: the decision point's answer for the image registry, which the core never accepts itself (ADR 0053, `registry.md`).
- **Identity and policy are external services.** A later service operated by the project owner replaces the default adapters without changing the application.
- **No codehub artefact contains or starts an identity provider or a decision point**, a single-machine deployment included (ADR 0065). An identity provider serves codehub when it issues tokens bound to codehub's audience with OpenID Connect discovery and a JWKS or with RFC 7662 introspection, and the Device Authorization Grant for `ch login`; Dex and Keycloak are the tested examples. A decision point serves external mode when it answers AuthZEN 1.0 Access Evaluation in one of the two profiles, matches a path prefix by whole components where it grants by path, and answers each evaluation of a batch on its own; Cerbos is the plain profile's reference and garam the `grn` profile's.
- **Token rules come from the RFCs**, not from the OAuth 2.1 draft: RFC 6749, RFC 6750, RFC 7519, RFC 7662, RFC 8693, RFC 8628 and RFC 7523. A draft is cited by number only for a rule no RFC states, and none is today (ADR 0065).
- **The core is an OAuth resource server.** It validates access tokens issued elsewhere; it is not an authorisation server. Its registry tokens are not OAuth tokens and are accepted only by the registry (ADR 0053).
- **The core is the policy enforcement point.** The policy decision point is outside the core, as are the policy engine and its data. The core defines what it asks.
- **There is one kind of principal** (ADR 0027), and runners are principals too (ADR 0034). The core does not tell agents from people, and how a token is obtained (device grant, token exchange, client credentials) is the issuer's and the client's.
- **An outside layer joins through standards** (ADR 0028). The core accepts only tokens bound to its one configured audience, shares organisation names with the outside layer with no mapping table, and resolves scope through the decision call. The exception is garam, joined through the AuthZEN `grn` profile: it names a repository by its id rather than its name, and receives repository changes through its own `ApplyEntityChanges` (ADR 0043, ADR 0044).
- **Identity is verified as an OIDC JWT offline or by RFC 7662 introspection**, one selected for the whole deployment by configuration (ADR 0029), not per action (ADR 0065). In both modes the core only rejects; token lifetimes stay the issuer's.
- **Authorisation is the PostgreSQL default or AuthZEN**, selected by configuration (ADR 0030). Selecting AuthZEN is the external mode: the core keeps no members or grants, the member endpoints are refused, creating an organisation writes no admin grant, and an organisation is created on first use when `CreateOrganisation` is allowed. An unreachable or failing decision point fails the request as a server error and allows nothing, with no caching (ADR 0033). An organisation is created under any valid name once `CreateOrganisation` is allowed, and nothing else is asked (ADR 0067).
- **An organisation is deleted only by an explicit call**, in both modes, asked as `DeleteOrganisation` on the organisation; codehub deletes nothing because a decision point denies or no longer holds an organisation (ADR 0067). What a deletion removes is `tenancy.md`'s (ADR 0072).

### Ports

Declared in the application's terms (`docs/architecture/structure.md`), named for the conversation. No token, certificate or claim set appears in a signature.

| Port | Direction | Conversation | Default adapter speaks |
|---|---|---|---|
| Identity verification | Driven by the application | Given a credential presented with a request, return who the caller is, a principal identified by issuer and subject, or reject it | Two adapters, one selected by configuration (ADR 0029): an OpenID Connect Core 1.0 JWT bearer access token verified offline as a resource server, or RFC 7662 token introspection, where the core authenticates to the endpoint with client credentials and rejects a response without `active: true` or without its audience |
| Authorisation decision | Driven by the application | Given subject, action, resource and context, return allow or deny; the resource carries the path (ADR 0021) | Default adapter: grants evaluated in PostgreSQL. Second adapter, selected by configuration (ADR 0030): OpenID AuthZEN Authorization API 1.0, Access Evaluation, and Access Evaluations where the operator turns it on and the decision point advertises it (ADR 0038, ADR 0041), over HTTP JSON, authenticated with a bearer token obtained by OAuth client credentials, with a client secret or, where configured, a `private_key_jwt` assertion and one client and token per organisation (ADR 0042). Two profiles, selected by configuration (ADR 0043): the plain profile maps Subject, Action and Resource in the application's terms with the path as a resource property; the GRN profile sends garam's names, a repository by its id and the path as `context.path` |
| Membership | Driven by the application | Add and remove organisation members and their grants (ADR 0021); the default authorisation adapter reads them in PostgreSQL | PostgreSQL tables, the same ones the default authorisation adapter evaluates; in external mode the member endpoints are refused and the port is not used |
| Directory change | Driven by the application | Deliver a repository creation or deletion, with the repository's id and sequence, to an outside layer, and say whether it was accepted (ADR 0044); organisation creation is reported at most once, through a second method (ADR 0030, ADR 0044); an organisation's deletion is reported after each of its repositories' (ADR 0067) | A no-op, an in-process adapter, and garam's HTTP `ApplyEntityChanges` (ADR 0044); repository changes go through an outbox written in the repository's transaction and are delivered at least once, in order per repository; a deletion is written to the outbox at the tombstone and an undeletion as a creation (ADR 0072) |
| Directory outbox | Driven by the application | Claim one repository's pending changes under a lease, release them, and delete one once delivered (ADR 0044) | A PostgreSQL table written in the repository's transaction; in memory for the in-memory composition |
| Registry token issuance | Driven by the application | Given a subject, a service, the granted image entries, the issue time and an expiry bound, return an opaque signed token and its lifetime (ADR 0053) | An ES256 JWT under the Distribution token specification's JWT profile, signed with a key read from a PEM file; a readable token for the harness |

- A runner is a principal and is verified by the identity verification port like any caller. The runner identity verification port with mutual TLS was dropped by ADR 0034; which principals take jobs is the runner registry's (`runner.md`).
- Per `structure.md`, each port has a second adapter for a test harness: a fixed set of identities and a decision table. A port whose second adapter proves unnecessary is dropped.
- `docs/architecture/runner.md` records runner registration and the credentials a runner is given. `docs/architecture/interfaces.md` records the `ch` CLI and its token sources, which present the tokens this document validates. `docs/architecture/tenancy.md` and `docs/architecture/source-control.md` define the organisations, repositories and resources that subject, action and resource name. This document records none of those.

### Roles and grants

- **Roles are `admin` and `member`** (ADR 0021). Any authenticated principal may create an organisation and becomes its admin; an admin may take every action on the organisation and its repositories, deleting the organisation included (ADR 0067), administers members and grants, and administers runners (ADR 0034).
- **A member holds grants** of (repository, path prefix, `read`, `write` or `run`). `write` includes `read`; a prefix matches by whole components; the empty prefix is the whole repository. `run` executes a command on the organisation's runners against the caller's workspace (ADR 0051); it is granted for the whole repository only, so a `run` grant carries the empty prefix, and neither `read` nor `write` includes it. `image_pull` and `image_push` authorise pulling and pushing the repository's container images (ADR 0053), and `release` creating, moving and deleting its release refs (ADR 0074). Like `run`, each is granted for the whole repository only, and no other access includes them or is included by them. The registry's `delete` is granted where `image_push` is allowed (ADR 0073).
- **Deleting is an admin's action**: `DeleteOrganisation` on the organisation (ADR 0067) and `DeleteRepository` on the repository (ADR 0072), each covering its undelete; no grant includes them.
- **The core hands the path to the decision port as a property of the resource** (ADR 0021). The plain AuthZEN profile sends it as a resource property; the `grn` profile sends it as `context.path` (ADR 0043). `land` asks for `write` on every path the draft changes and rejects the whole landing, naming every denied path; `read` and `log` ask for `read` on their path. A listing asks `read` for every candidate path in one decision and answers only the paths allowed, omitting the rest with nothing to tell they exist; a directory appears only where a file below it is readable, and a listing with nothing readable is empty (ADR 0064). Starting a run asks, in one decision, `run` on the repository, `read` on every path it is sent and on `.codehub/run.toml`, and `read` on the whole repository where it would seed a cache from `main`'s; its write-back asks `write` on every path it changes (ADR 0051).
- **Decisions on many paths are asked in one call** (ADR 0038). The AuthZEN adapter sends one Access Evaluations request only where `CODEHUB_AUTHZEN_EVALUATIONS` is on, off by default, and the decision point advertises `access_evaluations_endpoint`; otherwise it sends one Access Evaluation per path. The other adapters decide each path (ADR 0041).
- **The AuthZEN adapter's token may be bound to an organisation** (ADR 0042). With `private_key_jwt` client authentication the client id is a template filled with the organisation of the resources decided, the adapter keeps one token per organisation, and a call spanning organisations is split by organisation, with the answers in the call's order. With a client secret one token serves every organisation.
- **Each AuthZEN endpoint may be pinned to its own CA** (ADR 0059): `CODEHUB_AUTHZEN_TOKEN_CA_FILE` for the token endpoint and `CODEHUB_AUTHZEN_CA_FILE` for the policy service, decisions and directory. A pinned client trusts only the certificates in its file, which may hold several; an unpinned one trusts the system roots. A file that is missing or holds no certificate refuses to start.
- **The GRN profile speaks garam's contract** (ADR 0043; garam ADR-0149 on garam `dev` at `adf2e1c8855dd75b463675f2035c661cd8aad957`). It sends the type `grn`; a repository as `grn:<org>/codehub/repo/<id>` by its never-reused id, and an organisation as `grn:root/iam/org/<org>`; the actions `codehub:org.use`, `codehub:repo.create`, `codehub:repo.read`, `codehub:repo.write`, `codehub:repo.run` (ADR 0051), `codehub:repo.image_pull` and `codehub:repo.image_push` (ADR 0053), `codehub:repo.release` (ADR 0074), `codehub:repo.delete` (ADR 0072), `codehub:org.delete` (ADR 0067) and `codehub:runner.administer`; and a path as `context.path`, only with a read or a write. The plain profile names the run action `run`, with no path property. garam's ADR-0149 at that commit lists none of `codehub:repo.run`, `codehub:repo.release`, `codehub:repo.delete` and `codehub:org.delete` among its examples, so whether garam's decision point allows them is garam's to settle. The plain profile names the deletions `delete_repository` and `delete_organisation`. No subject or resource properties are sent.
- **The profile is `CODEHUB_AUTHZEN_PROFILE`**, `plain` by default. `grn` requires `private_key_jwt` client authentication, and `CODEHUB_DIRECTORY_CHANGES=garam` requires `grn`; the server refuses to start otherwise (ADR 0043, ADR 0044). In that composition one per-organisation token client serves both the decision and the directory-change adapters.
- **A path that is not valid UTF-8 is denied without asking**, in both profiles (ADR 0043).
- **With `private_key_jwt` client authentication, a token request answered `unauthorized_client` denies** every decision asked for that organisation (ADR 0043). Every other refused or failed token request is a server error that allows nothing (ADR 0033, ADR 0042).
- **The default adapter keeps memberships and grants in PostgreSQL** and evaluates them there. With the AuthZEN adapter (external mode) the core keeps none and the decision point decides.

## Rationale

- Separation from the core and the choice of standards: ADR 0006; its agent and Token Exchange parts are superseded by ADR 0027.
- Ports are what let an adapter be replaced: ADR 0001.
- Roles, grants, the path as a resource attribute, the default adapter and the CLI's Device Authorization Grant, and the alternatives not taken: ADR 0021; its agent and Token Exchange parts are superseded by ADR 0027.
- One kind of principal, and why a token's origin is not the core's concern: ADR 0027.
- One audience, shared organisation names and no claim mapping: ADR 0028.
- JWT or introspection, and the rules for an introspection response: ADR 0029.
- The AuthZEN adapter, external mode, fail-closed on failure and the directory-change port: ADR 0030; a failure answered as a server error rather than a denial: ADR 0033.
- One decision call for many paths, and the fallback where the batch endpoint is not offered: ADR 0038. The batch only on the operator's setting, because Cerbos 0.57.0 answers every evaluation sharing a resource id with the first one's decision: ADR 0041.
- Client authentication by `private_key_jwt` and a token per organisation, because garam binds codehub's principal to one organisation and offers no client secret: ADR 0042.
- The GRN profile, the repository's id in its name, the UTF-8 denial and `unauthorized_client` read as a denial, because garam's ADR-0149 (garam `dev` at `adf2e1c8855dd75b463675f2035c661cd8aad957`) states that contract: ADR 0043.
- Repository changes through an outbox, delivered at least once, because a repository garam does not hold is denied there: ADR 0044.
- The `run` action apart from `write`, granted for the whole repository: ADR 0051.
- The `image_pull` and `image_push` actions, granted for the whole repository, and asked by the registry token endpoint: ADR 0053. `delete` under `image_push`: ADR 0073.
- Deletion as an admin's action, reported through the outbox: ADR 0072.
- The `release` action, granted for the whole repository, over releasing under `write`: ADR 0074.
- The CLI's token sources and RFC 8693 exchange: ADR 0031.
- Listings that omit unreadable paths, over refusing the whole listing or showing names and refusing the read: ADR 0064; it supersedes ADR 0048's refusal of the whole listing.
- No identity provider or decision point bundled, the conditions each must meet, the RFCs over the OAuth 2.1 draft, and introspection kept for the whole deployment: ADR 0065.
- No provisioning, because the directory a SCIM intake would copy is already the identity provider's or the decision point's: ADR 0066.
- Lazily created names accepted as allowed, and deletion only by an explicit decided call, never inferred from a denial: ADR 0067.
- Runners as registered principals, with no runner credential and no mutual TLS: ADR 0034.

Status of each standard, checked on 2026-11-11 against its specification page, and RFC 7523 on 2026-11-13 against its RFC Editor record:

| Standard | Status |
|---|---|
| OpenID Connect Core 1.0 incorporating errata set 2 | Final, 15 December 2023 |
| The OAuth 2.1 Authorization Framework | Internet-Draft draft-ietf-oauth-v2-1-17, not an RFC; datatracker dates it 2026-10-30; watched, not a reference (ADR 0065) |
| RFC 8693, OAuth 2.0 Token Exchange | Proposed Standard |
| RFC 7662, OAuth 2.0 Token Introspection | Proposed Standard, October 2015 |
| OpenID Authorization API 1.0 (AuthZEN) | Final, 11 January 2026 |
| RFC 7523, JWT Profile for OAuth 2.0 Client Authentication and Authorization Grants | Proposed Standard, May 2015; updated by RFC 10070 (Proposed Standard, November 2026), which makes the issuer identifier the sole audience of a client authentication assertion |

## Open questions

None. The questions this document held are decided: the decision point and the single-machine identity provider, the OAuth 2.1 reference and introspection per action by ADR 0065; listings by ADR 0064; SCIM by ADR 0066; lazily created names and deletion in external mode by ADR 0067.
