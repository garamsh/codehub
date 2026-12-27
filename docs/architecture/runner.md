# Runner

How a runner joins the system, receives jobs and runs them: registration, polling, labels, pools and the job lifecycle.

## Current decisions

### Model

- **Runners follow the GitHub Actions self-hosted model in shape** (ADR 0009): a runner polls outbound for jobs, the server never connects to a runner, jobs are routed by labels, and runners can run outside the server's host.
- **A runner is a registered principal** (ADR 0034). It calls with a bearer token from the configured issuer, verified like any caller (`access.md`), or presents an X.509-SVID over SPIFFE mTLS in place of one, which the owner's operation uses alone, its SPIFFE ID linked to the principal (ADR 0093). An organisation admin registers a principal, named by its id (ADR 0091), as a runner in a pool of the organisation (§Pools, ADR 0080) with a set of labels. Registering, removing and listing take the administer-runners action on the organisation. There is no registration token and no runner credential issued by codehub.
- **The runner speaks the HTTP JSON API under `/v1/runner/`** (ADR 0034):
  - a long-poll claim the server holds for a configured time, answered with a job or with none;
  - a heartbeat while the job runs, answered with continue, stop (cancelled or timed out) or `ended` when the job's agent has reported (ADR 0077);
  - a result report that ends the job;
  - a release that gives a held job back to the queue unchanged (ADR 0080);
  - a question of which of the named jobs a runner of the caller's organisations still holds, `POST /v1/runner/jobs/held`, which a driver's sweep asks before it removes what a job left (ADR 0080).
- **The runner API's compatibility promise** (ADR 0090): runners built outside codehub's release attach to it, so within `/v1/runner/` an addition keeps the version, and a removal or a change of meaning is a new path prefix served beside the old one (ADR 0024). The promise counts from the first release: `…/{id}/uploads` and the files of a result were removed with no new prefix, since only test builds (`-dev`) had been released and no runner called them ([the decision on issue #502](https://github.com/garamsh/codehub/issues/502#issuecomment-8087841509)).
- **The job API under `/v1/job/{id}`** (ADR 0077, ADR 0090) is the job's own agent's: describe, grant uploads and accept them (ADR 0113), hand a trusted job its repository's secrets (ADR 0111), issue a check's job its identity token (ADR 0122) and report. It is served by `runner-api` beside the runner API and has an OpenAPI document and version of its own, `crates/api-spec/job.json`. It accepts only the job token of the claim now holding the job, and no other route accepts that token. A claim's answer carries the token, 32 random bytes of which the server keeps only the SHA-256, compared in constant time. It is refused once the job ends, is cancelled, times out or is released, and once the lease or the deadline has passed, whether or not expiry has acted. A report naming an object the job neither holds by an accepted upload nor was sent ends nothing, whether or not the store holds it (ADR 0113).
- **Routing.** A job carries its organisation, repository and labels, and goes only to a runner whose pool admits it and whose labels include every label of the job (§Pools). A principal with no registration is refused.
- **The runner is the binary `codehub-runner`**, a package beside `ch`, holding the runner core, `runner`, its ports and the drivers `driver-host` and `driver-kubernetes` (issue #447 item 17). It authenticates with a token read again from a file before each request, or by its X.509-SVID over SPIFFE mTLS (ADR 0093), and keeps no client secret: the options of the client-credentials grant are refused by name at start (ADR 0124). Its options are `--server`, `--work-dir`, `--once` and `--executor` (`host` or `kubernetes`, `execution.md`), with each driver's settings, and `--name`, `--max-jobs`, `--drain-timeout` and `--start-timeout` (ADR 0080).
- **The job agent is the crate and binary `job-agent`**, which depends only on `api-spec`'s `job` module and which every driver, host included, starts in the job's environment (ADR 0096, issue #447 item 17). The runner's options for it are `--job-agent-image` (kubernetes), `--job-agent-command` (host; `job-agent` by default), `--job-server-url` and `--job-token-file` (`/run/codehub/job-token` by default; empty, the token goes in the environment variable `CODEHUB_JOB_TOKEN`), and the agent receives `CODEHUB_SERVER`, `CODEHUB_JOB`, `CODEHUB_JOB_TOKEN_FILE` and `CODEHUB_CACHE_DIR` (issue #447 item 18).
- **`codehub-runner check-executor --command <command>`** runs one job with no files and that command through the configured executor, contacting no codehub server, and exits with the command's code, so that an operator can check an executor's setup before registering a runner (ADR 0047).
- **The server's `CODEHUB_RUNNER_CLAIM_HOLD`, `CODEHUB_RUNNER_HEARTBEAT_INTERVAL` and `CODEHUB_RUNNER_LEASE` settings** configure the claim hold, the heartbeat interval it asks of runners, and the lease; `codehub` refuses to start where the lease does not exceed the heartbeat interval.

### Pools (ADR 0080)

- **A pool** belongs to an organisation, by a name unique in it, and holds the repositories it admits (all, or a listed set), the job kinds it admits (checks, runs, or both) and its least isolation (`none`, `container` or `vm`; required, no default). Organisation admins administer pools under the administer-runners action; a pool with registrations is not removed.
- **A registration** names a principal, one pool of the organisation, and labels; a principal is in at most one pool per organisation.
- **Routing.** A job goes to a claiming runner whose pool admits its repository and kind, whose labels include every label of the job, and whose stated isolation is at least the pool's. A claim stating less than every pool of the caller asks is refused; one stating no isolation counts as `none`. The pool counts as it is when the job is taken: the job queue compares it in the statement that takes the job.
- A registration that names no pool joins `default`, or `repository-<id>` where it names a repository, making the pool where it is missing. The purge of a repository (`tenancy.md`) removes its `repository-<id>` with the registrations in it, unless the pool has come to admit another repository.
- **Migration.** An organisation-wide registration moves to a pool `default` (all repositories, both kinds), a repository registration to a pool `repository-<id>`; both take `none`. The release before pools, still running during an upgrade, claims no job for a registration of a named pool or of a pool whose rules changed.
- Pools are per organisation; none is shared across organisations.

### Runner instances (ADR 0080)

- **A runner is a persistent process**; each job gets a fresh environment, removed after it (`execution.md`). One-job runners are not used.
- **An instance name** (`--name`, by default the host name) is unique among a pool's instances and labels what the instance creates. Several instances may share one principal. The server records each instance's last claim or heartbeat and its held jobs, shown in the pool's listing.
- **Several jobs.** `--max-jobs <n>` (1 by default): an instance keeps one claim outstanding while it holds fewer than `n` jobs, each with its own heartbeat and environment.
- **Release.** A job whose environment did not start within the start timeout, `--start-timeout` (10 minutes), a job whose agent ended unreported with exit code 75, which it gives where it could not fetch the job's secrets (ADR 0111) or a check's identity token (ADR 0122), and each job held when a drain ends, is released: back to the queue at once, its job token refused, and a job, not a run, not claimed again for 10 seconds, doubled with each release up to 5 minutes (ADR 0111). The environment is removed first: the job is heartbeated until it is, a failed removal is asked again after a pause that doubles from 1 second up to a minute, and a job whose environment is not removed before the drain ends or the server stops holding it is not released and waits for its lease to expire, so that no other runner runs it beside its environment. A job whose end is reported is reported after one removal, and an environment that removal left is the sweep's. A failed stop is asked again the same way.
- **Drain.** On SIGTERM an instance stops claiming, lets its jobs run up to `--drain-timeout` (10 minutes), then stops and removes the rest, releases the jobs whose environments it removed and exits. A claim in flight at SIGTERM is dropped, so a job the server had already handed to it waits for its lease to expire.
- **Sweep.** At start and once a minute, an instance on an isolating driver removes each environment labelled with its pool whose job the server says no runner holds, and each environment of `check-executor` whose name says its time, ten minutes past its timeout, has passed.
- **Autoscaling.** The server reports queued and held jobs per pool in `/metrics`; a deployment scales instances on the queued count, and a cluster scales nodes on what waits for a place.

### Job lifecycle

A job is queued for each post-land check of a landing whose key has not passed, once every check it needs has passed (`source-control.md`, ADR 0035, ADR 0049), and for each run of a workspace, as an unnamed check on it, routed by the labels of `.codehub/run.toml` to a runner whose pool admits runs (ADR 0051, ADR 0077, ADR 0080). Either job is then:
- **claimed** by a matching runner, which holds a lease renewed by heartbeats; the claim also issues the job token the job's agent reports with (ADR 0077, ADR 0096);
- **returned to the queue** when the lease passes without a heartbeat;
- **ended as timed out** past its timeout;
- **ended as cancelled** when an organisation admin cancels it;
- **released** by the runner, back to the queue unchanged (ADR 0080);
- otherwise **reported passed or failed**, by the runner, or by the job's agent through the job API (ADR 0077).

The runner stops its job when a heartbeat answers stop.

### What a job receives (ADR 0049)

- **Only the files the check declares:**
  - the files its `inputs` match, at the landed commit;
  - the output trees of the checks it needs, at the paths they declared;
  - the trees of its cache refs.

  No other file of the repository is granted, and nothing is cloned.
- **On a clean exit** the job agent uploads the files under the check's `outputs`, and those under its `caches`, that the job neither holds nor was sent, and has them accepted (ADR 0113). It reports their trees with the result. A runner's result names no files, and one that does is refused with 400 (issue #502).

### What a run's job receives and reports (ADR 0051)

- **It receives** the run's files with a download grant each, the trees of the workspace's cache refs, the command, the run's `add` and `outputs` paths and the timeout.
- **It finds** the files of each cache tree with the modification time 1970-01-01T00:00:01Z, set after their bytes and permissions are written, and the run's own files with the time they were written. A build tool that compares times therefore sees every source as newer than what a cache holds.
- **It reads** every sent, `add` and `outputs` path without following a symbolic link; anything but a regular file is not reported as a change, and is recorded as refused, but for a symbolic link sent to the job and left with the same target, which is no change (ADR 0107).
- **It reports** how the run ended: exited with a code (128 plus the signal's number for a command ended by a signal), timed out, cancelled, or failed in the executor. Where the command started, whatever its end, it reports:
  - its standard output and standard error, kept apart, each uploaded as one object, whole up to 64 MiB and otherwise its last 64 MiB with the cut recorded;
  - the files under `outputs` and the cache paths, from which the server builds the output tree and the cache trees;
  - the object counts;
  - where it exited, the changes: each sent path whose content or kind changed or which is gone, and each `add` path that exists, never a path under a cache path.

  The job agent uploads what the run neither holds nor was sent, and has it accepted, before it reports; a run whose upload fails or is not accepted reports a failure in the executor and names no object.

### Object cache (ADR 0051)

- Every job takes its files through an object cache, a directory of files named by SHA-256; on host it is `objects/` under the runner's `--work-dir`, which every job's agent shares.
- The job agent uses it through `object-cache` at the directory the driver gives in `CODEHUB_CACHE_DIR`: on host the runner's cache directory, under kubernetes a volume. Jobs sharing it cannot give each other wrong content, because it is addressed by content (issue #447 item 19); it hides nothing between jobs on one host runner (ADR 0112).
- The cache is the `object-cache` library, which `ch`'s cache (ADR 0084) is built on too.
- An object enters it only once its bytes match its address, and is copied into the job's directory, never linked.
- An object enters it when the agent downloads it, and for each object it reports, whether it uploads it or finds the object store already holding it: the files a job leaves under its outputs and cache paths, and the changes a run reports. A later job is sent those objects and downloads none of them. Output streams are not kept, since no job is sent one.
- It is bounded at 10 GiB, or at what the runner's `--object-cache-size` gives on host: after each job its agent removes the partial files a killed agent left an hour before, then the least recently used objects until it is within the bound.
- For each job the agent counts the objects it downloaded and those it took from the cache, logs both and reports them with the result.
- A file above 8 MiB that a job leaves is uploaded as chunks with a chunk list, and a chunked file it is sent is assembled from its chunks (ADR 0082).

### Ports

Declared in the application's terms (`docs/architecture/structure.md`).

- **Runner registry** (server side): register, remove and list registrations, find a principal's registrations, and pools (ADR 0080). The job queue holds each instance's last contact and which instance holds a job. Adapters: PostgreSQL (ADR 0013) and in-memory.
- **Check planning** (server side): the checks of a landed commit, over the job records the job queue hands out (issue #472). It serves these operations:
  - record a commit's jobs, waiting until the checks they need have ended, then queue, skip or pass each from the result cache;
  - answer the result cache: whether a key passed in a repository, with the output tree of that run;
  - record a check whose definitions cannot be read as failed without running;
  - reserve and record a commit's revert;
  - list a commit's jobs.
  Adapters: PostgreSQL and in-memory, each over the same job records as its job queue.
- **Job queue** (server side): the job records, handed to runners. It serves these operations:
  - hand the oldest matching queued job to a claiming runner;
  - take heartbeats, results with the output tree, and cancellations; releases and the held question; answer the claim a job token may speak for, with the hash recorded at the claim, and end a job for its agent only under that claim (ADR 0077, ADR 0080);
  - expire leases and timeouts;
  - hold a workspace's runs: queue one, take its result with its changes, output streams and output tree, answer it to its principal, and list the runs of a workspace instance not yet ended (ADR 0051, ADR 0075).
  Adapters: PostgreSQL, where claims never hand one job out twice, and in-memory.
- **Cache refs** (server side): read the cache ref of a (repository, check, the check's scope, cache path), with its tree, changeset and declared digest, list those of a folder's checks for a cache path, and move one by compare-and-swap from the commit it records; read, move by compare-and-swap from the tree it holds, and remove a workspace's cache ref of (repository, workspace instance, cache path) (ADR 0051). That a ref moves only to a later landing on `main`'s first-parent line is the rule of the use case, not of the port. Adapters: PostgreSQL and in-memory.
- **Job source** (runner side): the claim, heartbeat and result conversation. Adapters: HTTP, and a test double.
- **Executor driver** (runner side): see `execution.md`.

## Built

- **The runner API** `/v1/runner/jobs/claim`, `…/{id}/heartbeat`, `…/{id}/result`, `…/{id}/release` and `/v1/runner/jobs/held`, and **the job API** `/v1/job/{id}`, `…/uploads`, `…/uploads/accept`, `…/uploads/files` and `…/uploads/files/{file}` (ADR 0126), `…/secrets`, `…/identity-token` and `…/result`, served by `runner-api` (`crates/adapter-http/src/lib.rs`, `crates/adapter-http/src/job_api.rs`); the claim issues the job token (`crates/app/src/domain/checks/job_token.rs`), and `crates/api-spec/job.json` describes the job API.
- **Registration** of a principal by its id (ADR 0091) into a pool, with labels, and routing by pool and labels (`crates/app/src/use_case/checks/runners.rs`, `crates/adapter-postgres/src/checks/runner_registry.rs`).
- **Pools** (ADR 0080): create, change, list and remove under administer-runners, the migration of existing registrations to `default` and `repository-<id>` (`crates/adapter-postgres/migrations/0035_runner_pools.sql`), the claim's stated isolation against every pool of the caller, and each instance's last contact and held jobs in the pool's listing (`crates/app/src/domain/checks/pool.rs`); `codehub-runner` states its executor, its driver's isolation and `--name` with each claim.
- **Autoscaling's report** (ADR 0080): the `worker` reads each pool's queued jobs and runs, by the claim's routing, and those its runners hold (`crates/adapter-postgres/src/checks/backlog.rs`, the runs found by the partial index of `crates/adapter-postgres/migrations/0037_runs_open_by_state.sql`) into `/metrics` (`crates/app/src/observability.rs`); the chart's KEDA example scales a runner Deployment on its pool's queued and held jobs (`deploy/helm/codehub/templates/keda.yaml`).
- **The check planning** with the result cache and revert reservations, **the job queue**, and **cache refs**, in PostgreSQL and in memory (`crates/adapter-postgres/src/checks/check_planning.rs`, `crates/adapter-postgres/src/checks/job_queue.rs`, `crates/adapter-postgres/src/checks/cache_refs.rs`), the first two passing the same contract scenarios (`crates/test-support/src/contract/check_planning.rs`, `crates/test-support/src/contract/job_queue.rs`). A job keeps when it was queued, started and ended, by the store's clock and to be shown only (`crates/adapter-postgres/migrations/0054_job_times.sql`): a job given back or whose lease lapsed has no start until it is claimed again, and a job from before the migration has none of the three.
- **`codehub-runner`** (`crates/codehub-runner/src/config.rs`): `--server`, `--work-dir`, `--once`, `--executor` `host` and `kubernetes` with the `--kubernetes-*` settings, `--job-agent-image`, `--job-agent-command`, `--object-cache-size`, `--job-server-url`, `--job-token-file`, a token file or an X.509-SVID, the client-credentials options refused by name (`crates/codehub-runner/src/config.rs` `REMOVED`, ADR 0124), `check-executor`, and `--name`, `--max-jobs`, `--drain-timeout` and `--start-timeout` (ADR 0080). Its core is the crate `runner` (`crates/runner`), with the job source and driver ports, and the drivers the crates `driver-host` and `driver-kubernetes` (issue #447 item 17). For each claim it starts the job agent in an environment of its own through the driver and heartbeats the lease, keeping one claim outstanding while it holds fewer than `--max-jobs` jobs; it starts the environment, waits for its end and stops it as operations of their own, releases a job whose environment did not start within `--start-timeout`, or whose agent gave it back with exit code 75, once its environment is removed, and removes every environment it started while it heartbeats the job; it reports a job only where the agent ended without reporting it, and never calls the job API (ADR 0096). On `SIGTERM` it drains, and releases the jobs left when the drain times out; under an isolating driver it sweeps at start and once a minute, asking `held` (`crates/runner/src/core.rs`).
- **SPIFFE mTLS between a runner and the server** (ADR 0093, issue #436): registration by a SPIFFE ID with `spiffe_id` in place of `principal`, refused with 403 before any principal is found or made where `--runner-spiffe-orgs` does not grant the organisation that ID, and otherwise the server creating the principal and linking the ID (`Runners::register_workload` in `crates/app/src/use_case/checks/runners.rs`, `SpiffeGrants` in `crates/app/src/domain/organisation/spiffe.rs`; issue #537), `runner-api`'s mTLS listener (`access.md`), and `codehub-runner`'s `--spiffe-certificate`, `--spiffe-key`, `--spiffe-bundle` and `--server-spiffe-id`, which check the server's exact SPIFFE ID and send no token (`crates/codehub-runner/src/lib.rs`); the chart's `runnerApi.mtls`, with a TLSRoute in passthrough for runners outside the cluster, and `runner.spiffe`.
- **The job agent `job-agent`** (`crates/job-agent`): describes its job through the job API, fetches and checks the files, runs the command, uploads what the job neither holds nor was sent through granted URLs, has it accepted and reports (`crates/job-agent/src/api.rs`), with `CODEHUB_SERVER`, `CODEHUB_JOB`, `CODEHUB_JOB_TOKEN_FILE` or `CODEHUB_JOB_TOKEN`, and `CODEHUB_CACHE_DIR` (issue #447 items 17 to 19); it depends on `api-spec`'s `job` module, not on `codehub-runner`.
- **A job's content taken only from what it uploaded and had accepted or was sent** (ADR 0113, issue #502): a check's or a run's report naming anything else is answered as naming what the store lacks (`crates/app/src/use_case/checks/jobs.rs`, `crates/app/src/use_case/checks/run_jobs.rs`), and the job API's acceptances are limited per job like a principal's (`source-control.md`).
- **The object cache** (`crates/object-cache`), shared with `ch`.
- **Chunked files** sent to and left by a job (ADR 0082): a chunked file is assembled from its chunks by the job agent (`crates/job-agent/src/local.rs`), and a file above 8 MiB that a job leaves is chunked as it is collected (`crates/job-agent/src/job.rs`) and uploaded as its chunks and their list; the runner itself never reads the job API (ADR 0096).

## Decided, not built

- **Checks as a system of their own** (ADR 0114, ADR 0118): its tables in a schema `checks`, planning from `main`'s moves by position, conclusions given to the ledger as statements by a principal of its own, when a check that failed passes again, the confirming runs before a revert, and a check that disagrees with itself too often losing the power to revert.

## Rationale

- A check's output shown only to who may read its inputs, and a job's content taken only from what it uploaded or was sent: ADR 0112, ADR 0113.
- The GitHub Actions model, and what would show it wrong: ADR 0009.
- Runner as principal, HTTP long-poll, label routing and the host driver: ADR 0034. The gaon driver and its result listener: ADR 0046, superseded by ADR 0077, under which a job reports to the server with its own job token and never reaches the runner. The job API under `/v1/job/` with a version of its own, the runner API's compatibility promise and the shared `api-spec` crate, over one prefix and one document for both: ADR 0090.
- Pools over label conventions, persistent runners over one-job runners, and several jobs per runner: ADR 0080. ADR 0034 supersedes ADR 0009's registration token and runner credentials, ADR 0006's mutual TLS for runners, and the runner identity verification port. Checking an executor's setup without a server: ADR 0047. Runs of a workspace on the check path, and the object cache, with why it copies rather than links: ADR 0051.
- Cache refs have a port of their own. Judged under `structure.md`'s rule for when a port is earned, in issue #204 (goal #205): a cache ref is a pointer in its own table, moved apart from any job. The result cache and revert reservations stayed on the job queue then, since a result-cache entry is a job record; issue #472 moved them, with the waiting for needed checks, to a check planning port of their own, so that the job queue only hands jobs to runners. Both ports keep the one job record. Cache refs and the result cache themselves: ADR 0049.
- Facts of the GitHub model this design relies on (GitHub documentation):
  - the runner needs only outbound HTTPS on port 443;
  - a job runs on a self-hosted runner that has all the labels it names;
  - runner groups limit which repositories use a runner;
  - an ephemeral runner is de-registered after one job.
- What checks own and what they give the ledger, and results reused only from runs the author could not write to: ADR 0118.

## Open questions

- **Pools across organisations** (hosted runners). They need an authority above an organisation admin, which codehub does not have (`access.md`). Open until one is decided.
