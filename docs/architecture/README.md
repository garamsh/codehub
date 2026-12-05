# Architecture

Current architecture of the system and the decisions behind it. This file is the index; workers read it before touching code, the PM keeps it honest.

## Structure

- **Responsibility documents** (one `.md` per domain or concern, e.g. `memory.md`, `gateway.md`) — the single source of truth for how the system is shaped *now*. To know the current state, read only these.
- **`adr/`** — the record of individual decisions: direction taken, context, rejected alternatives.

## Rules

1. **Responsibility document skeleton**: current decisions (consolidated) / rationale summary with links to the relevant ADRs / open questions. Do not copy ADR content — synthesize the present state.
2. **ADRs are append-only.** Once merged, the body is frozen. Exceptions: updating the status field (`accepted` → `superseded by ADR-XXXX`), fixing typos or broken links, and appending a dated entry under `## Errata` when the decision stands but a fact supporting it was wrong — the erratum names what falsified it, and the original text stays intact. A changed decision means a new ADR that supersedes the old one — never an edit.
3. **Decisions land in pairs.** A PR that adds or supersedes an ADR must update the affected responsibility documents in the same PR. A PR with only one of the two is rejected — the final state must always live in the responsibility documents.
4. Keep this index current: every responsibility document and every ADR is listed here. An ADR covers a decision that changes a project rule — a settled choice that does not affect the rules does not earn one.
5. **Every domain or concern has a responsibility document.** The PR that introduces one adds its document; the PR that removes one deletes it. A system with no code yet has `structure.md` (rule 6) and the document for each concern a recorded decision has introduced, and no other; a concern no decision has introduced has none, and that is the correct state.
6. **Structural rules live in `structure.md`.** The shape chosen at bootstrap imposes rules — what the unit is, what may reference what, when a new one is earned — and they belong in the responsibility document for that concern, where a reviewer cites one by line and a correction is an ordinary edit. Not the ADR: rule 2 freezes that body, so superseding the choice of shape would be the price of fixing a rule's wording.
7. **A point the structural rules leave to the project is settled in an ADR** — the one recording the shape where the question is met at bootstrap, a later one where it is met later. Which side is taken decides what counts as a defect, so it is a decision under rule 4, and the ADR still holds the record after bootstrap. Nothing obliges a project to settle a question it has not met: until then the point waits under `structure.md`'s open questions, where it binds nothing, and moves into that document's current decisions when the project takes a side.
8. **Structural rules yield only to what a framework imposes.** Where `structure.md` and a convention file decide the same case differently, `structure.md` governs, unless the stack-specific file that applies decides it as its framework imposes it — the alternative fails to build or run, so the project cannot restate it. A stack file's spelling of a structural rule is not that: the rule it spells is `structure.md`'s. The shape chosen at bootstrap is this project's own refinement of what a stack-neutral file states for every project. A project with no `structure.md` meets no such conflict, and this rule asks nothing of it.

## Index

- `structure.md` — hexagonal structure: what the unit is, what may reference what, when a new port is earned
- `adr/0001-hexagonal-structure.md` — ADR 0001, the system is structured as a hexagon
- `adr/0002-rust-implementation-language.md` — ADR 0002, Rust is the implementation language
- `adr/0014-application-rings.md` — ADR 0014, the application is partitioned into a domain ring and an application ring
- `adr/0018-async-ports.md` — ADR 0018, ports are asynchronous traits dispatched statically, and the domain ring is synchronous; dispatch superseded by ADR 0050
- `adr/0003-server-centred-source-control.md` — ADR 0003, source control is server-centred and replaces Git, with server-side landing
- `adr/0004-organisation-workspace-tenancy.md` — ADR 0004, an organisation contains workspaces and a workspace is one codebase
- `adr/0005-workspace-export-and-backup.md` — ADR 0005, a workspace is exported and backed up as a bundle
- `source-control.md` — source control: objects, changesets, derived data, server-side landing, and the ports they imply
- `adr/0011-source-control-data-model.md` — ADR 0011, objects are SHA-256 addressed, changesets are deltas, and trees and file history are derived
- `adr/0012-refs-and-landing-merge.md` — ADR 0012, a workspace has named refs moved by compare-and-swap, and landing merges at line level
- `adr/0017-landing-merge-details.md` — ADR 0017, the landing merge diffs lines by histogram, tells binary by content, and detects no renames
- `adr/0019-file-kind-and-file-against-directory.md` — ADR 0019, the landing merge merges the file kind apart from content, and a file against a directory conflicts where a delta is applied to a tree
- `adr/0013-metadata-storage.md` — ADR 0013, PostgreSQL holds the metadata, the changeset log and the refs, and blobs stay in the object store
- `adr/0016-object-encoding-and-changeset-identifier.md` — ADR 0016, objects use a project-defined binary encoding, and a changeset is identified by its address
- `tenancy.md` — tenancy (organisation, repository, base layer) and repository export, backup and import
- `adr/0020-repository-replaces-workspace.md` — ADR 0020, a repository is what ADRs 0004 and 0005 call a workspace
- `adr/0021-tenancy-and-access-model.md` — ADR 0021, organisations have admins and members, and members hold path-prefix grants; its agent and Token Exchange parts are superseded by ADR 0027, and the path as a resource attribute by ADR 0043 in the `grn` profile
- `adr/0022-metadata-storage-details.md` — ADR 0022, metadata lives in one shared PostgreSQL schema, migrated forward-only at server start
- `adr/0023-object-storage-details.md` — ADR 0023, objects are keyed per repository, verified by checksum, and uploaded in one part
- `adr/0024-http-api-conventions.md` — ADR 0024, the HTTP API is versioned in the path, described by OpenAPI 3.1 and reports errors as problem details; bearer tokens set aside for `/healthz` and `/readyz` by ADR 0045, and for the registry token endpoint, which also takes Basic, by ADR 0053
- `adr/0025-cli-m2-verbs-and-state.md` — ADR 0025, the M2 CLI has a fixed set of verbs, keeps three items of local state and speaks plain HTTP; the verb list as the whole surface and the three items as all local state are superseded by ADR 0048 for views
- `interfaces.md` — the `ch` CLI and the API behind it: what each may do, and what stays server-side
- `adr/0010-cli-and-mcp-interfaces.md` — ADR 0010, the CLI and the MCP server are first-class interfaces over server-side work; the MCP part is superseded by ADR 0026
- `adr/0015-server-api-transport.md` — ADR 0015, the server API is HTTP with JSON described by OpenAPI, and object bytes move by presigned URL
- `access.md` — identity and authorisation ports and the standards their default adapters speak
- `adr/0006-authentication-and-authorisation-outside-the-core.md` — ADR 0006, authentication and authorisation are separated from the core and speak standards; the agent and Token Exchange parts are superseded by ADR 0027, and mutual TLS for runners by ADR 0034; "issues no tokens" narrowed by ADR 0053 for registry tokens; OAuth 2.1 as a standard spoken superseded by ADR 0065, and SCIM and the provisioning port by ADR 0066
- `adr/0026-no-mcp-server-in-codehub.md` — ADR 0026, codehub builds no MCP server, and its first-class interfaces are `ch` and the HTTP API
- `adr/0027-one-kind-of-principal.md` — ADR 0027, codehub knows one kind of principal, and how a token is obtained is the issuer's and the client's
- `adr/0028-federation-through-standards.md` — ADR 0028, codehub is federated through standards, with one audience and shared organisation names; standards only, repositories named the same on both sides and the path as a resource attribute are superseded by ADR 0043 in the `grn` profile
- `adr/0029-identity-verification-jwt-or-introspection.md` — ADR 0029, a token is verified as an OIDC JWT or by RFC 7662 introspection, selected by configuration
- `adr/0030-authorisation-through-authzen-and-external-mode.md` — ADR 0030, authorisation may go through AuthZEN in an external mode, and directory changes are reported through a port; the clause calling a failure a deny is superseded by ADR 0033, and its one configured bearer token by ADR 0042 for the `private_key_jwt` mode, the path as a resource property by ADR 0043 in the `grn` profile, and at-most-once delivery of repository changes by ADR 0044
- `adr/0031-ch-token-sources-and-exchange.md` — ADR 0031, `ch` reads a token from a file or an environment variable and may exchange it by RFC 8693
- `adr/0032-no-request-body-on-delete.md` — ADR 0032, no HTTP operation of codehub's API takes a request body on DELETE
- `adr/0033-failing-decision-point-is-a-server-error.md` — ADR 0033, a failing decision point fails the request as a server error and allows nothing; supersedes one clause of ADR 0030
- `execution.md` — caches, derived images, delivery through object storage, executor drivers and the environment contract
- `runner.md` — runner registration, polling, labels, pools, runner instances, job lifecycle
- `adr/0007-cache-model-c.md` — ADR 0007, caches are versioned workspace data with images derived from them
- `adr/0008-image-delivery-and-executor-drivers.md` — ADR 0008, images delivered through object storage, environment known only to executor drivers; microvm as the runner's default is superseded by ADR 0046
- `adr/0009-runner-registration-and-job-protocol.md` — ADR 0009, runners follow the GitHub Actions self-hosted runner model; the registration token, runner credentials and mutual TLS are superseded by ADR 0034
- `adr/0034-runners-are-principals-polling-over-http.md` — ADR 0034, a runner is a registered principal that long-polls the HTTP API and runs jobs on its host; the host driver as the only one built is superseded by ADR 0046, and labels within a scope as the only routing by ADR 0080
- `adr/0035-post-land-checks-last-green-and-revert.md` — ADR 0035, post-land checks are configured in the repository, move `last-green` and revert a blocking failure
- `adr/0036-server-retries-a-lost-landing-swap.md` — ADR 0036, the server retries a landing that lost the compare-and-swap on `main`, up to a bound
- `adr/0037-connection-pool-sizing.md` — ADR 0037, each server process pools 40 PostgreSQL connections by default, and the sum stays below the server's limit
- `adr/0038-decisions-batched-through-access-evaluations.md` — ADR 0038, a request asks one decision for all its paths, through AuthZEN Access Evaluations where offered; when the batch is sent is superseded by ADR 0041
- `adr/0039-fair-landing-gate-per-process.md` — ADR 0039, landings of one repository pass a fair gate in each server process, and no limit is set on how many wait
- `adr/0040-distributed-sql-trigger.md` — ADR 0040, the move to distributed SQL is triggered by a measured saturation of the PostgreSQL primary, after the cheaper steps
- `adr/0041-access-evaluations-only-when-configured.md` — ADR 0041, the AuthZEN adapter sends Access Evaluations only when the operator turns it on; supersedes one bullet of ADR 0038
- `adr/0042-authzen-client-by-private-key-jwt-per-organisation.md` — ADR 0042, the AuthZEN adapter may authenticate by `private_key_jwt`, with one client and one token per organisation; supersedes ADR 0030's one configured token for that mode; its server error for `unauthorized_client` is superseded by ADR 0043
- `adr/0043-authzen-grn-profile.md` — ADR 0043, the AuthZEN adapter has a GRN profile speaking garam's contract, naming a repository by its id and a path as context; supersedes ADR 0042's server error for `unauthorized_client`, and parts of ADR 0021, ADR 0028 and ADR 0030 in that profile
- `adr/0044-directory-changes-through-an-outbox.md` — ADR 0044, repository changes are delivered at least once from an outbox written in the repository's transaction; supersedes ADR 0030's at-most-once delivery for them
- `adr/0045-health-probes-outside-v1.md` — ADR 0045, the server answers unauthenticated liveness and readiness probes outside `/v1`; sets aside two statements of ADR 0024 for those routes
- `adr/0046-gaon-executor-driver.md` — ADR 0046, a gaon executor driver runs each job in a run-once MicroVM, and the job reports its result back to the runner; superseded by ADR 0077
- `adr/0047-runner-check-executor.md` — ADR 0047, `codehub-runner check-executor` runs one job with a given command through the configured executor, without a server; its gaon cleanup clause is superseded by ADR 0077
- `adr/0048-server-workspace-and-disposable-view.md` — ADR 0048, a draft is the caller's server-side workspace, opened as a disposable view and snapshotted by each `ch` command; supersedes ADR 0025's verb list as the whole surface and its three items of local state, for views; the refusal of a whole listing superseded by ADR 0064
- `adr/0049-folder-checks-inputs-needs-outputs-and-caches.md` — ADR 0049, checks are declared per folder with file inputs, run in `needs` order, hand on their outputs, start from cache refs and are skipped when their result is cached; extends ADR 0035
- `adr/0050-ports-dispatched-dynamically.md` — ADR 0050, ports are held as shared trait objects through async-trait; supersedes ADR 0018's dispatch
- `adr/0051-runs-in-the-server-workspace.md` — ADR 0051, a run executes a command against the caller's workspace on a runner, writes changed files back by compare-and-swap, and the runner caches objects by address; adds `run` to ADR 0048's snapshotting commands, and refines ADR 0049's dropped cache changes for a workspace's own cache refs; a run handed only to a `host` runner is superseded by ADR 0077
- `adr/0052-server-roles.md` — ADR 0052, the server binary runs as one role chosen by a subcommand (`api`, `runner-api`, `worker`, `migrate`, `all`; none is `all`), each with its own options, talking only through PostgreSQL and the object store; the roles that do not migrate are not ready while the schema is older than the binary; refines ADR 0022's migration at server start and ADR 0045's readiness
- `registry.md` — the container image registry: Distribution on the object store, codehub's token service at `GET /v1/registry/token`, which issues the registry's ES256 tokens, image names and actions
- `operations.md` — operations: the bounds a process keeps under load, what it reports (metrics, traces, logs), the Helm chart, the kind fault runs and the restore order (ADR 0055, ADR 0056, ADR 0057, ADR 0058, ADR 0059, ADR 0060, ADR 0061, ADR 0063)
- `adr/0053-image-registry-with-codehub-tokens.md` — ADR 0053, container images are held by CNCF Distribution on the object store, and codehub issues its registry tokens; narrows ADR 0006's "issues no tokens" and sets aside ADR 0024's bearer-only rule for its token endpoint
- `adr/0054-postgres-operating-modes.md` — ADR 0054, the server runs against a failing-over primary, a transaction-mode pooler that tracks prepared statements and a read replica of immutable reads; ADR 0055 cites it
- `adr/0055-overload-protection.md` — ADR 0055, a process bounds the rate, size, time and number of requests it takes on and the time of the calls it makes; narrows ADRs 0024, 0039, 0045 and 0052
- `adr/0056-observability.md` — ADR 0056, the server serves `GET /metrics` (Prometheus text, unauthenticated, outside `/v1`) on every role that serves, exports spans over OTLP HTTP where the environment names an endpoint, and logs JSON lines that name their trace; chooses `metrics`, `tracing` and OpenTelemetry crates; refines ADR 0045's probes with a third unauthenticated route
- `adr/0057-helm-chart-and-kind-fault-runs.md` — ADR 0057, the Helm chart deploys each role as a Deployment with a migrate hook Job, and kind fault runs (an API pod killed, the PostgreSQL primary killed direct and through a pooler, the registry at 3 replicas, a restore drill) check it, by manual dispatch; each recovery limit is a sum of the settings in force; builds on ADRs 0052, 0053, 0054, 0055 and 0056; its `Ingress` path split is superseded by ADR 0060
- `adr/0058-gateway-api-routes-and-the-authzen-key-mount.md` — ADR 0058, the chart routes through a Gateway API `HTTPRoute` as well as an `Ingress`, each off by default, with a route of its own for the registry's host, and mounts the `private-key-jwt` key from `authzen.keySecret`; builds on ADR 0057; its path split is superseded by ADR 0060
- `adr/0059-per-endpoint-ca-pinning.md` — ADR 0059, each AuthZEN endpoint (token endpoint, policy service) may be pinned to its own CA file, which may hold several certificates, checked at start and mounted by the chart from `authzen.caSecret` and `authzen.tokenCaSecret`; a process-wide `SSL_CERT_FILE` is rejected; builds on ADR 0042 and ADR 0058
- `adr/0060-the-public-routes-carry-only-v1-and-v2.md` — ADR 0060, the `Ingress` and the `HTTPRoute` route `/v1/` and `/v2/` only, so the probes and `/metrics` are not public; supersedes the path split of ADR 0057's `Ingress` and ADR 0058's `HTTPRoute`
- `adr/0061-the-release-tag-versions-and-publishes-the-chart.md` — ADR 0061, the release tag sets the chart's version and appVersion, and the chart is pushed to a tag-immutable ECR repository and pinned by digest
- `adr/0062-ch-find-and-edit.md` — ADR 0062, `ch find` lists the paths of `main` matching a gitignore-syntax pattern, and `ch edit` replaces exact text in a draft's file for a caller without a view
- `adr/0063-shared-rate-limit-and-timing.md` — ADR 0063, an optional rate limit across replicas taken from PostgreSQL in batches, statement and acquire timing from sqlx's events, and spans exported by the runner; revises ADR 0055's per-process rate and ADR 0056's timing and runner choices
- `adr/0064-listings-omit-paths-the-caller-may-not-read.md` — ADR 0064, a listing answers only the paths its caller may read and omits the rest with nothing to tell they exist; supersedes ADR 0048's refusal of the whole listing
- `adr/0065-identity-provider-and-decision-point-stay-outside-every-deployment.md` — ADR 0065, no codehub artefact contains an identity provider or decision point, each must meet stated conditions, token rules come from RFCs rather than the OAuth 2.1 draft, and introspection stays deployment-wide; supersedes ADR 0006's OAuth 2.1
- `adr/0066-no-scim-provisioning.md` — ADR 0066, codehub receives no provisioning and the SCIM intake is dropped; supersedes ADR 0006's SCIM and provisioning port
- `adr/0067-organisation-names-and-deletion-in-external-mode.md` — ADR 0067, in external mode an organisation takes any valid name the decision point allows, and is deleted only by an explicit call asked as `DeleteOrganisation`, never on inference
- `adr/0074-release-refs-and-last-green-per-folder.md` — ADR 0074, release refs point at checked changesets on `main` and move forward under a `release` action, and each folder that declares checks has its own `last-green`
- `adr/0075-workspaces-expire-and-can-be-discarded.md` — ADR 0075, a workspace closes when it lands, when its principal discards it, or after an idle time
- `adr/0076-owed-checks-through-an-outbox.md` — ADR 0076, a landing owes its checks through an outbox written in the swap's transaction, and queuing is idempotent; settles ADR 0035's open recovery
- `adr/0077-executor-contract-and-job-agent-api.md` — ADR 0077, an isolating executor driver runs the job agent in a disposable environment under the `executor/v1` contract, and the agent describes, uploads and reports through a versioned job API with a per-job token, never reaching the runner; drivers are built into `codehub-runner`; supersedes ADR 0046, ADR 0047's gaon cleanup and ADR 0051's host-only runs
- `adr/0078-kubernetes-executor-driver.md` — ADR 0078, the Kubernetes driver runs each job as a bare Pod in a job namespace per pool, under the restricted Pod Security level, a deny-by-default network policy and a resource quota, with no service-account token
- `adr/0079-microvm-driver-on-naru-machines.md` — ADR 0079, the microVM driver runs each job as a naru Machine through `machines/v1alpha1` as a caller, and codehub drives no VMM
- `adr/0080-runner-pools-lifecycle-and-several-jobs-per-runner.md` — ADR 0080, runners serve an organisation's pool that admits repositories, job kinds and a least isolation; a persistent runner instance drives up to `--max-jobs` environments, releases, drains and sweeps; supersedes ADR 0034's labels as the only routing
- `adr/0081-skip-lists-history-through-merges-and-blame.md` — ADR 0081, skip lists are one eager jump pointer per changeset, history walks every previous version, and blame is derived per file version
- `adr/0082-content-defined-chunking-of-large-files.md` — ADR 0082, a file above 8 MiB is stored as FastCDC chunks listed by a chunk-list object, in format version 1
- `adr/0083-object-retention-and-collection.md` — ADR 0083, objects reachable from history are kept forever, and others are collected after a grace period by a two-pass sweep
- `adr/0084-ch-object-cache.md` — ADR 0084, `ch` keeps a bounded object cache by address and lays out a view by copying from it
