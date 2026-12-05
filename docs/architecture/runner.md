# Runner

How a runner joins the system, receives jobs and runs them: registration, polling, labels, pools and the job lifecycle.

## Current decisions

### Model

- **Runners follow the GitHub Actions self-hosted model in shape** (ADR 0009): a runner polls outbound for jobs, the server never connects to a runner, jobs are routed by labels, and runners can run outside the server's host.
- **A runner is a registered principal** (ADR 0034). It calls with a bearer token from the configured issuer, verified like any caller (`access.md`). An organisation admin registers a principal (issuer and subject) as a runner of the organisation, or of one repository in it, with a set of labels. Registering, removing and listing take the administer-runners action on the organisation. There is no registration token, no runner credential issued by codehub, and no mutual TLS.
- **The runner speaks the HTTP JSON API under `/v1/runner/`** (ADR 0034):
  - a long-poll claim the server holds for a configured time, answered with a job or with none;
  - a heartbeat while the job runs, answered with continue or stop (cancelled or timed out);
  - a result report that ends the job.
- **Routing.** A job carries its organisation, repository and labels. It goes only to a runner registered for that organisation or that repository, whose labels include every label of the job. A principal with no registration is refused.
- **The runner is the binary `codehub-runner`**, a package beside `ch` (library and binary), holding the runner core, its two ports and their adapters. It authenticates with a token read again from a file before each request, or by the OAuth client-credentials grant with the secret read from a named environment variable, never logged and not passed into the job command's environment (the host driver does not keep it from a command run as the same user). Its options are `--server`, `--work-dir`, `--once` and `--executor` (`host` or `gaon`, `execution.md`; ADR 0046), with the gaon driver's settings, `codehub-runner run-job` is the single-job mode the gaon driver runs inside a MicroVM, and `codehub-runner check-executor --command <command>` runs one job with no files and that command through the configured executor, contacting no codehub server, and exits with the command's code, so that an operator can check an executor's setup before registering a runner (ADR 0047). The server's `CODEHUB_RUNNER_CLAIM_HOLD`, `CODEHUB_RUNNER_HEARTBEAT_INTERVAL` and `CODEHUB_RUNNER_LEASE` settings configure the claim hold, the heartbeat interval it asks of runners, and the lease; `codehub` refuses to start where the lease does not exceed the heartbeat interval.

### Job lifecycle

A job is queued for each post-land check of a landing whose key has not passed, once every check it needs has passed (`source-control.md`, ADR 0035, ADR 0049), and for each run of a workspace, as an unnamed check on it, routed by the labels of `.codehub/run.toml` and handed only to a runner whose executor is `host`, which a runner states when it claims (ADR 0051). Either job is then:
- **claimed** by a matching runner, which holds a lease renewed by heartbeats;
- **returned to the queue** when the lease passes without a heartbeat;
- **ended as timed out** past its timeout;
- **ended as cancelled** when an organisation admin cancels it;
- otherwise **reported passed or failed** by the runner.

The runner stops its job when a heartbeat answers stop.

### What a job receives (ADR 0049)

- **Only the files the check declares:**
  - the files its `inputs` match, at the landed changeset;
  - the output trees of the checks it needs, at the paths they declared;
  - the trees of its cache refs.

  No other file of the repository is granted, and nothing is cloned.
- **On a clean exit** the runner uploads the files under the check's `outputs`, and those under its `caches`, that the object store lacks. It reports their trees with the result.

### What a run's job receives and reports (ADR 0051)

- **It receives** the run's files with a download grant each, the trees of the workspace's cache refs, the command, the run's `add` and `outputs` paths and the timeout.
- **It finds** the files of each cache tree with the modification time 1970-01-01T00:00:01Z, set after their bytes and permissions are written, and the run's own files with the time they were written. A build tool that compares times therefore sees every source as newer than what a cache holds.
- **It reads** every sent, `add` and `outputs` path without following a symbolic link; anything but a regular file is not reported as a change, and is recorded as refused.
- **It reports** how the run ended: exited with a code (128 plus the signal's number for a command ended by a signal), timed out, cancelled, or failed in the executor. Where the command started, whatever its end, it reports:
  - its standard output and standard error, kept apart, each uploaded as one object, whole up to 64 MiB and otherwise its last 64 MiB with the cut recorded;
  - the files under `outputs` and the cache paths, from which the server builds the output tree and the cache trees;
  - the object counts;
  - where it exited, the changes: each sent path whose content or kind changed or which is gone, and each `add` path that exists, never a path under a cache path.

  The runner uploads what the object store lacks before it reports; a run whose upload fails reports a failure in the executor and names no object.

### Object cache (ADR 0051)

- Every job takes its files through the runner's object cache, a directory of files named by address under `--work-dir` (`objects/`).
- An object enters it only once its bytes match its address, and is copied into the job's directory, never linked.
- An object enters it when the runner downloads it, and for each object it reports, whether it uploads it or finds the object store already holding it: the files a job leaves under its outputs and cache paths, and the changes a run reports. A later job is sent those objects and downloads none of them. Output streams are not kept, since no job is sent one.
- It is bounded by `--object-cache-size`, 10 GiB by default; after each job the least recently used objects are removed until it is within the bound.
- For each job the runner counts the objects it downloaded and those it took from the cache, logs both and reports them with the result.
- A file above 8 MiB that a job leaves is uploaded as chunks with a chunk list, and a chunked file it is sent is assembled from its chunks (ADR 0082). Not implemented.

### Ports

Declared in the application's terms (`docs/architecture/structure.md`).

- **Runner registry** (server side): register, remove and list registrations, and find a principal's registrations. Adapters: PostgreSQL (ADR 0013) and in-memory.
- **Job queue** (server side): the job records. It serves these operations:
  - record a changeset's jobs, waiting until the checks they need have ended, then queue, skip or pass each from the result cache;
  - hand the oldest matching job to a claiming runner;
  - take heartbeats, results with the output tree, and cancellations;
  - expire leases and timeouts;
  - answer the result cache: whether a key passed in a repository, with the output tree of that run. A result-cache entry is a passed job record, so the cache stays on this port;
  - reserve and record a changeset's revert;
  - hold a workspace's runs: queue one, take its result with its changes, output streams and output tree, and answer it to its principal (ADR 0051).
  Adapters: PostgreSQL, where claims never hand one job out twice, and in-memory.
- **Cache refs** (server side): read the cache ref of a (repository, folder, cache path), and move it by compare-and-swap from the changeset it records; read, move by compare-and-swap from the tree it holds, and remove a workspace's cache ref of (repository, workspace instance, cache path) (ADR 0051). That a ref moves only to a later landing on `main`'s first-parent line is the rule of the use case, not of the port. Adapters: PostgreSQL and in-memory.
- **Job source** (runner side): the claim, heartbeat and result conversation. Adapters: HTTP, and a test double.
- **Executor driver** (runner side): see `execution.md`.

## Rationale

- The GitHub Actions model, and what would show it wrong: ADR 0009.
- Runner as principal, HTTP long-poll, label routing and the host driver: ADR 0034. The gaon driver, and the result listener that is the runner's only inbound connection: ADR 0046. ADR 0034 supersedes ADR 0009's registration token and runner credentials, ADR 0006's mutual TLS for runners, and the runner identity verification port. Checking an executor's setup without a server: ADR 0047. Runs of a workspace on the check path, and the object cache, with why it copies rather than links: ADR 0051.
- Cache refs have a port of their own, while the result cache and revert reservations stay on the job queue. Judged under `structure.md`'s rule for when a port is earned, in issue #204 (goal #205): a cache ref is a pointer in its own table, moved apart from any job, whereas a result-cache entry is a job record. Cache refs and the result cache themselves: ADR 0049.
- Facts of the GitHub model this design relies on (GitHub documentation):
  - the runner needs only outbound HTTPS on port 443;
  - a job runs on a self-hosted runner that has all the labels it names;
  - runner groups limit which repositories use a runner;
  - an ephemeral runner is de-registered after one job.

## Open questions

- **Pool semantics.** Options: a pool as a named label set; a pool as a first-class entity with an access policy (GitHub's runner groups), possibly shared across organisations. Recommendation: none until a placement need appears that labels within one organisation cannot express (ADR 0034).
- **Runner lifecycle.** Options: ephemeral only; persistent hosts with a disposable environment per job. Recommendation: persistent hosts, since the host's image cache is what ADR 0008 relies on. The host driver gives each job a fresh directory, not an isolated environment.
- **Jobs per runner.** A runner runs one job at a time. Options: keep it; let one runner process run several. Recommendation: keep it until host use shows the need.
