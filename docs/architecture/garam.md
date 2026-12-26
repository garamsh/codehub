# garam

What codehub holds of garam: the AuthZEN `grn` profile that speaks garam's contract, the repository changes delivered to garam, and the optional part of the build that carries both. The ports, the plain profile and external mode are `access.md`'s; the directory outbox and its relay are `tenancy.md`'s.

## Current decisions

- **garam's parts are one optional adapter** (ADR 0106): the `grn` profile and the directory changes to garam, and every name garam's contract gives, are in one adapter and in no other. The `codehub` package builds it with its cargo feature `garam`, on by default. Built without the feature, codehub refuses to start with `CODEHUB_AUTHZEN_PROFILE=grn` or `CODEHUB_DIRECTORY_CHANGES=garam`, naming the feature, and serves every other setting as before.
- **Another system joins on the same terms** (ADR 0106, issue #437 item 3): an adapter of its own that renders the application's subject, action and resources into the shared AuthZEN client, and a directory-change adapter of its own, behind a feature of its own. The shared client sends the requests, holds the bearer tokens, chooses between evaluation and evaluations and applies the failure rules for both profiles (ADR 0033, ADR 0038, ADR 0041, ADR 0042); it names no profile.
- **garam is joined through its own names, not through standards alone** (ADR 0043, partly superseding ADR 0028 and ADR 0030 in this profile): it names a repository by its never-reused id rather than its name, takes a path as context rather than as a resource property, and receives repository changes through its own `ApplyEntityChanges` (ADR 0044).
- **The `grn` profile speaks garam's contract** (ADR 0043; garam ADR-0149 on garam `dev` at `adf2e1c8855dd75b463675f2035c661cd8aad957`). It sends the type `grn`; a repository as `grn:<org>/codehub/repo/<id>` and an organisation as `grn:root/iam/org/<org>`; the actions `codehub:org.use`, `codehub:repo.create`, `codehub:repo.read`, `codehub:repo.write`, `codehub:repo.run` (ADR 0051), `codehub:repo.image_pull` and `codehub:repo.image_push` (ADR 0053), `codehub:repo.release` (ADR 0074), `codehub:repo.propose` (ADR 0105), `codehub:repo.secrets` (ADR 0111; garam takes it in garamsh/garam-server#160), `codehub:repo.delete` (ADR 0072), `codehub:org.delete` (ADR 0067) and `codehub:runner.administer`; and a path as `context.path`, only with a read or a write. A repository's whole contents is not sent: it is denied without asking until its form is agreed (ADR 0123, issue #530). No subject or resource properties are sent; a bot's call adds `context.actor` (ADR 0102). Administering members has no action, since external mode never asks it, and asking it is a server error. garam's ADR-0149 at that commit lists none of `codehub:repo.run`, `codehub:repo.release`, `codehub:repo.propose`, `codehub:repo.delete` and `codehub:org.delete` among its examples, so whether garam's decision point allows them is garam's to settle. `e2e/tests/garam.rs` asks the pinned image, 0.1.5-dev.4, every name the profile sends (issues #496, #556).
- **The subject is the token's `sub`**, as ADR 0043 states, and not the principal's id (ADR 0091) that the plain profile sends: garam holds both the identity and the decision, so garam's own name is the right one and garam changes nothing (issue #437, lead decision of 2026-12-22).
- **The `grn` profile requires `private_key_jwt` client authentication, and the garam changes require the `grn` profile** (ADR 0043, ADR 0044); the server refuses to start otherwise. In that composition one per-organisation token client serves both the decision and the directory changes, and its client id defaults to `grn:{organisation}/iam/installation/codehub`, codehub's installation in garam (ADR 0070).
- **With `private_key_jwt`, an organisation whose client the token endpoint refuses as `unauthorized_client` is denied** every decision asked for it, in both profiles, which garam answers for an organisation it does not hold; every other refused or failed token request is a server error that allows nothing (ADR 0043, ADR 0033).
- **A repository change is one `ApplyEntityChanges` request**, with the token of the change's organisation (ADR 0044): a creation is an upsert of `grn:<org>/codehub/repo/<id>` with its sequence, whose `org` and one parent are both the entity `grn:root/iam/org/<org>`, and a deletion a delete of the same entity. A change is accepted where garam wrote or dropped it and refused none, and delivered again otherwise; organisation changes are not sent, since garam holds the organisations.
- **One garam organisation is served by one codehub deployment**, since a repository's id is unique only within a deployment (ADR 0043).

## Built

- **The adapter** `crates/adapter-garam`: the decision port in the `grn` profile (`src/authorisation_decision.rs`, `GrnAuthorisationDecision`) and the directory changes (`src/directory_changes.rs`, `GaramDirectoryChanges`), tested against stand-ins that speak garam's contract (`tests/authorisation_decision.rs`, `tests/directory_changes.rs`).
- **`context.actor` on a bot's call in the `grn` profile** (ADR 0102), beside `context.path` where a path is sent (`crates/adapter-garam/src/authorisation_decision.rs`), with the rest of ADR 0102's checks in `access.md`.
- **The shared AuthZEN client** `crates/authzen-client`, used by `crates/adapter-authzen` for the plain profile and by `crates/adapter-garam` for the `grn` profile, over the token client of `crates/oauth-client`.
- **The feature** `garam` in `crates/codehub/Cargo.toml`, the composition in `crates/codehub/src/lib.rs` (`grn_decider`, `garam_changes`), and `make without-garam`, part of `make ci`, which builds codehub without it and runs its unit tests there.
- **The run against garam itself**: `make e2e-garam` (`e2e/tests/garam.rs`) runs codehub with garam as its OIDC issuer and decision point, from garam's published images (`compose.garam.yaml`), in the `garam-e2e` workflow.

## Decided, not built

- **garam's answers kept for up to 60 seconds** (ADR 0117), each for one principal, action, resource and whole context, `path` and `actor` included. codehub goes on that long for what was just asked; a landing on other paths asks garam each time. Access taken away works for up to 60 seconds after garam's policy service has the change, and how long a change takes to get there is garam's. garam sends no list of grants, since its policies do not reduce to one; a notice that an organisation's permissions changed has a place.

## Rationale

- Separating authorisation from the core, standards over a product's model, and the directory-change port: ADR 0006, ADR 0028, ADR 0030.
- The `grn` profile, the repository's id in its name, the path as context, the UTF-8 denial and `unauthorized_client` read as a denial, because garam's ADR-0149 states that contract: ADR 0043.
- A token per organisation by `private_key_jwt`, because garam binds codehub's principal to one organisation and offers no client secret: ADR 0042; the client id defaulting to codehub's installation, because garam installs codehub in every organisation under that principal: ADR 0070.
- Repository changes delivered at least once from an outbox, because a repository garam does not hold is denied there: ADR 0044.
- One optional adapter over a shared client, over a feature on each of two crates, an adapter naming another or copied request code, and why the feature is on by default: ADR 0106.
- Answers kept with a limit rather than asked each time: ADR 0117.

## Open questions

- **Whether `garam` stays a default feature** (ADR 0106, raised on issue #437). Options: on by default, as the owner's operation runs with garam; off by default, with the images and the garam e2e turning it on. Recommendation: on by default until a deployment without garam is shipped, since every build that serves garam today is a default build.
