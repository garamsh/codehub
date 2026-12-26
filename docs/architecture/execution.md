# Execution

How a job's environment is built from repository data: caches, images, their delivery to a runner, and the executor drivers that run the job.

## Current decisions

### Caches and images (ADR 0007)

- Users see only the repository. A cache is versioned repository data; repository objects are the source of truth.
- A read-only filesystem image used for mounting is derived data: rebuildable, cacheable anywhere, excluded from export.
- An organisation holds a base layer shared by its repositories (`tenancy.md`). How it and other layers combine in a job is open.
- Promoting a new cache version is a server policy limited to trusted jobs, because an untrusted job writing the cache would poison later jobs.
- **A build cache is a cache ref** (ADR 0049).
  - The ref maps (repository, check, the check's scope, cache path) to a tree in the object store, so that no other check starts from it and a change of `inputs` or `needs` starts an empty one (ADR 0112).
  - A job starts from the ref's tree.
  - The ref advances to the tree the job leaves only when the job passed and its commit is later on `main` than the one the ref records. Otherwise the job's changes are dropped.
  - A trusted job is a post-land job on `main`.
  - A cache is not part of a check's key.
  - A ref neither advanced nor read for `CODEHUB_OUTPUT_RETENTION_DAYS` (30 by default) is removed, and a check's output tree is kept for that long after its job ended; a result-cache entry whose output tree is past it is removed, so the check runs again (ADR 0083).
- **A workspace has its own cache refs** (ADR 0051).
  - Each maps (repository, workspace instance, cache path) to a tree, for each cache path `.codehub/run.toml` names. The first run naming the path creates it from the latest of the root checks' refs of that path on `main`, or empty; seeding from `main`'s needs `read` on the repository's whole contents, and a caller denied it starts the ref empty and runs (ADR 0123).
  - It moves to the tree a run leaves when the command ended with an exit code, whatever the code, and the instance is open, by compare-and-swap from the tree the run started from; a ref moved meanwhile keeps the newer tree.
  - Moving on a job not on `main` refines the trusted-job limit above and ADR 0049's dropped changes: only the workspace's own runs, by the principal who wrote it, read the ref.
  - A run never moves a ref of `main`, and a workspace's refs are removed when its instance closes.

### Delivery (ADR 0008)

- Images live in object storage behind an S3-compatible API.
- A runner fetches an image through a short-lived presigned URL the server issues, caches it on its host keyed by version hash, and refetches only when the version changes.
- Images are kept as image files, not extracted.

### Executors (ADR 0008, ADR 0077, ADR 0096)

- The server and the runner core do not know the execution environment. An executor driver runs the job and removes its environment; attaching images is image-based job environments' (#329).
- **The parts are coupled loosely** (ADR 0096, issue #446): the server and a runner meet only over `/v1/runner`, a job agent only over the job API with its job token, a runner and an executor only through the driver port, and the executor knows nothing of codehub. Reading `.codehub/checks.toml`, choosing checks and reusing results are the server's. They share `api-spec` alone.
- **The drivers are `host` and `kubernetes`**, built into `codehub-runner` and selected by `--executor`: `host` is the default (ADR 0034), `kubernetes` is ADR 0096's. They are the crates `driver-host` and `driver-kubernetes` of issue #447 item 17. The naru Machine driver of ADR 0079 is not built, and the gaon driver (ADR 0046), superseded by ADR 0077, goes with its settings, `dev/gaon` and `make e2e-gaon` (bundle H of issue #446). There is no out-of-process driver protocol (ADR 0096).
- **Each driver states its isolation**, which the runner states at claim and a pool may require (`runner.md` §Pools): `none` (host), or under kubernetes the level its RuntimeClass is verified to meet, as §Isolation levels sets it against a revision of garamsh/sandbox-capabilities (ADR 0096); a RuntimeClass not verified there is stated as `container`, never higher.
- **A job's command runs** under `/bin/sh -c` in a fresh directory, with the commit's files fetched by presigned URL and each checked against its SHA-256, an entry unsafe to write held back and named in the log (ADR 0112), but for `.git` in a cache, a run's or under a check's cache path, which the check made and whose Git checkouts need it; it is given the job's organisation, repository, commit and check name in `CODEHUB_ORGANISATION`, `CODEHUB_REPOSITORY`, `CODEHUB_COMMIT` and `CODEHUB_CHECK`; the last 64 KiB of its combined output is the result's tail; on cancel or timeout its process group is stopped (a termination request, then a kill after a grace period); what it left running is killed, and the directory is removed. For a run (ADR 0051) `CODEHUB_DRAFT` is set, `CODEHUB_COMMIT` is the workspace's base and `CODEHUB_CHECK` is unset, and standard output and standard error are kept apart, each whole up to 64 MiB. Every job's files come through an object cache (`runner.md`). The host driver isolates nothing: a runner on it must be trusted with what its jobs run.
- **The environment contract is `executor/v2`** (ADR 0096), and every driver, host included, gives it to the job agent: the configured agent image or host path, started with the configured command; the server's URL and the job's id in environment variables whose names are configured; the job token as a file at a configured path or in an environment variable of a configured name; a writable working directory and the configured resources; egress to the server, the object store and the destinations the operator lists, and no path to the runner or to another job's environment; no other credential and no codehub secret; removal after the job. It names no binary or fixed path. The job agent is the crate and binary `job-agent`, sharing only `api-spec` with the server; the runner's options and the variables' names that fill the contract are in `runner.md` (issue #447 items 17 and 18).
- **The job agent** describes its job through the job API (`/v1/job/`, served by `runner-api`; the job token is accepted there only; ADR 0090), fetches and checks the files, laying a symbolic link out as one and failing the job before its command where a link's target leaves the repository or a file would be written through a link (ADR 0107), runs the command as above, uploads what the job neither holds nor was sent through granted URLs and has it accepted (ADR 0113), reports its end and what `runner.md` says a job reports, and exits with the command's code. A check's command is handed the job's identity token in a file named by `CODEHUB_ID_TOKEN_FILE`, kept current while it runs (`access.md`); where the token cannot be fetched within the retry window the agent runs nothing and exits with 75, as for secrets. It never contacts the runner. The runner heartbeats the lease meanwhile, removes the environment when the heartbeat answers `ended`, and reports an executor error naming the backend's reason when the environment ends with no report taken, never an invented exit code.
- **The host driver starts the job agent** as a process on the runner's host under `executor/v2` (ADR 0096), so every job reports through the job API. The agent keeps its objects in `object-cache` at the directory the driver gives in `CODEHUB_CACHE_DIR`, the runner's cache directory on host and a volume under kubernetes (issue #447 item 19).
- **The kubernetes driver** (ADR 0096) runs each job as an agent-sandbox `Sandbox` in the pool's job namespace, with the RuntimeClass the operator configures. The Pod is the one agent-sandbox makes of the Sandbox, of the Sandbox's name; its one container runs the configured job agent image with the configured command and the environment's variables, the environment's files come from a `Secret` of the same name mounted read-only at their directories, and `CODEHUB_CACHE_DIR` and the working directory are volumes of its own. The driver starts by creating both and returns once the container runs: a Pod waiting for a place or for its image keeps the start waiting until the runner's start timeout releases the job, and a container whose image name is not valid or that cannot be made fails the start with the kubelet's reason. It watches the Pod to its end, taking the exit code, the termination reason and the termination message as the end and the log, and reads no logs. It stops the job by deleting the Sandbox, and removes the environment by deleting both. Everything it makes carries the labels `codehub.garam.sh/pool` and `codehub.garam.sh/environment`, by which the sweep lists and removes another runner's leftovers of the pool. Its Pod keeps what ADR 0078 laid on a job's Pod: no service-account token, a non-root user with every capability dropped and `RuntimeDefault` seccomp, requests equal to limits; the namespace enforces the `restricted` Pod Security level, a deny-by-default `NetworkPolicy` and a `ResourceQuota`, and the runner's `Role` there has no exec, attach or log access.
- **Job secrets belong to a repository** (ADR 0095, ADR 0111). The job API hands them only to a trusted job, one whose changeset has landed on `main` or whose ref is a release ref: today a check's job, and never a run's; no driver mounts them, so the executor and its backend hold none. The agent passes each to the command as the environment variable of its name, and replaces each value in the output's tail with `***`, deciding where the tail starts before masking and masking whole a value that start cuts; what masking cannot hide is listed in ADR 0111. Where the secrets cannot be fetched within the agent's 30-second retry window, as when OpenBao stalls, the agent runs nothing and exits with 75, and the runner releases the job to the queue rather than report a failure, so a sound change is not reverted (`runner.md`). An outside cloud is reached by exchanging the job identity token (`access.md`, ADR 0094) where it offers that. How they are kept and administered is in `access.md`.
- **`codehub-runner check-executor`** (ADR 0047) starts one environment through the configured driver with no server, the agent taking a description from a file the driver places, and prints the end and log tail the backend gives.

### Isolation levels (ADR 0096, issue #381 step 4)

Set against garamsh/sandbox-capabilities at tag `v1.0.0-rc.3`, commit `65b793c783c6d03322a1a6785dc7fd99765d3b00` (its `capabilities.md` and `conformance.md`). The repository was archived after that tag: its README at commit `d6b6771b73c5cf5318280299aedbb41cc1170ec2` places the spec in garamsh/garam `specs/sandbox-capabilities/`, tagged there from `specs/sandbox-capabilities/v1.0.0-rc.3`.

| Level | Where it is stated | What the environment gives | Capabilities at that revision |
|---|---|---|---|
| `none` | host driver | the job agent runs as the runner's user on the runner's machine | none: no Sandbox and no RuntimeClass |
| `container` | kubernetes driver, under the configured RuntimeClass or the cluster's default | one Pod in a sandbox, ended with its disk when the Sandbox is deleted (basic functions Create and Delete; BASE-1, BASE-2), under the Pod and namespace restrictions of the kubernetes driver bullet above | the basic functions alone, which every Sandbox RuntimeClass serves with or without an announcement |
| `vm` | kubernetes driver, under a RuntimeClass verified to give each Pod a kernel of its own | a virtual machine per Pod | none: no v1 capability guarantees a kernel per sandbox (`multi-container/v1` says "one VM, for a VM runner" only of a runner that is one), so no RuntimeClass is verified at this revision and the kubernetes driver states `container` |

What the kubernetes driver's Pod asks of a RuntimeClass, against the same revision:

| The Pod's | What the spec says of it | mvmd, the spec's known implementation |
|---|---|---|
| `runtimeClassName` | basic function Create | served |
| one container and no init container | refused without `multi-container/v1` (BASE-8); the driver's Pod has exactly one | admitted |
| `resources.limits.ephemeral-storage` | sizes the root disk (BASE-6) | sized so from its dev.10 release |
| the `Secret` volume holding the environment's files | an implementation may refuse a Pod that refers to a Secret (basic functions, "What an implementation may refuse") | refused |
| the `emptyDir` volumes of `CODEHUB_CACHE_DIR` and the working directory | an implementation refuses or ignores each other volume type, and a caller relies on none being mounted (BASE-7) | ignored |
| no capability | the driver reads no announcement and uses no annotation, CRD or node API call of a capability; egress is the namespace's `NetworkPolicy`, not `egress/v1` | — |

### Ports

Declared in the application's terms (`docs/architecture/structure.md`); the adapters are the technologies named here.

- **Image store** — stores and retrieves derived images and issues time-limited access to them. Adapter: S3-compatible object storage, with presigned URLs.
- **Image builder** — derives an image from repository objects for a cache version. Adapter: not decided, see open questions.
- **Executor driver** — starts a disposable environment, given an image, a command, environment variables, files, resources and outgoing network, waits for its end, stops and removes it, lists the environments its pool's runners made, and states the capabilities its environments give; it names no job, check or repository (ADR 0096). Adapters: host and kubernetes. Lives on the runner side of the hexagon; the runner core, and `codehub-runner check-executor` (ADR 0047), call it without knowing which it is.
- **Cache refs** — the pointer from (repository, check, the check's scope, cache path) to a cache's tree, kept with the digest of the check's own `inputs` and `needs`. A port of its own on the server side, described in `runner.md` §Ports.
- **Repository objects** — the source of truth images are derived from. Described in `source-control.md` and `tenancy.md`, not here.

## Built

- **Cache refs** of a check and scope, and of a workspace, seeded from the root checks' ref at the latest landing on `main` whose digest is that of the check as `main` defines it, then by the smaller name (`crates/app/src/use_case/checks/cache_refs.rs`, `crates/adapter-postgres/src/cache_refs.rs`). Beside the key a ref keeps the digest of its check's own `inputs` and `needs`, each sorted with repeats left out (`CheckDefinition::declared_digest`); a check that declares another finds no cache, as decided on issue #501, and a job of an older changeset does not replace the ref of a later one.
- **The driver port in environment terms and the host driver** (`crates/runner/src/driver.rs`, `crates/driver-host/src/lib.rs`): start an environment, wait for its end, stop it and remove it, each an operation of its own, so that the runner bounds the start by `--start-timeout` (ADR 0080), with the driver's isolation and, for the sweep, list. The host driver starts at once. The host driver isolates nothing, so it lists nothing; it starts the job agent as a process group in a directory of its own, mode 0700, with the job token in a file there made with mode 0600, gives the agent the object cache's size, `--object-cache-size`, holds a lock on each environment's directory while the runner lives, and at start removes the directories no living runner holds, so runners may share a work directory, and stops it with `SIGTERM`, then `SIGKILL`; **the job agent** (`crates/job-agent`), which lays a job's files out by the rules of `crates/layout-rule` and names each entry it holds back in the job's output and its log (`crates/job-agent/src/local.rs`); and `check-executor` (`crates/runner/src/check_executor.rs`), which stops the job as timed out at `--timeout` whether it is still starting or running. `--executor` takes `host` and `kubernetes`.
- **The kubernetes driver** (`crates/driver-kubernetes`): the Sandbox and the Secret it owns of each environment (`src/objects.rs`), the Pod's states read from its status (`src/pod.rs`), start, wait, stop, list and remove through a client of the API server that lists, watches, creates and deletes (`src/api.rs`), a list or watch that fails for a reason that passes made again with a growing pause, and a Pod of another UID than the first seen taken as the end of the job, its Sandbox deleted, and the Pod's non-root user and group (`--kubernetes-user`), every capability dropped, `RuntimeDefault` seccomp, no service-account token and no service links, requests equal to limits (`--kubernetes-cpu`, `--kubernetes-memory`, `--kubernetes-ephemeral-storage`), and `activeDeadlineSeconds` a minute past the job's timeout, which the claim gives. The chart's runner with `runner.executor: kubernetes` (`deploy/helm/codehub/templates/runner-jobs.yaml`) renders the job namespace at the `restricted` level, a `NetworkPolicy` admitting no ingress and egress only to cluster DNS, the runner-api Pods, the object store and the destinations listed, refusing a rule that admits every address (a CIDR ending in `/0`), whole namespaces or the namespace's other jobs, a peer with an `ipBlock` and a selector, an empty selector, and the release's own namespace as the job namespace, a `ResourceQuota`, and the runner's `ServiceAccount` with a `Role` there alone granting `sandboxes`, `pods` and `secrets` and no subresource; `crates/codehub/tests/chart.rs` asserts them. `--executor` takes `kubernetes`, with `--job-agent-image` and the `--kubernetes-*` settings; it states `container` under every RuntimeClass, configured or not, none being verified above it at the revision of §Isolation levels (`crates/driver-kubernetes/tests/fake_api_server.rs`).
- **The server's side of the job API**: describe, uploads, their acceptance and result under `/v1/job/{id}` with the claim's job token (`crates/adapter-http/src/job_api.rs`), and the secrets of a check's job (`crates/adapter-http/src/secrets.rs`), which the job agent passes to the command and masks out of the tail (`crates/job-agent/src/local.rs`), and the identity token of a check's job, which the agent hands to the command in the file `CODEHUB_ID_TOKEN_FILE` names, written again before it expires (`crates/job-agent/src/identity.rs`).

## Decided, not built

- **`CODEHUB_COMMIT`** (ADR 0112): the agent still sets `CODEHUB_CHANGESET`.
- **The removal of unused cache refs and outputs after the output retention** (ADR 0083).
- **Images**: the image store, the image builder and delivery by presigned URL (ADR 0007, ADR 0008); issues #329 and #330.
- **The tool image and the environment in a check's key**, and a planner that writes which files each check reads (ADR 0118).

## Rationale

- Holding back an entry unsafe to lay out, over failing the job: ADR 0112.
- Cache model C and the rejected alternatives: ADR 0007.
- Object-storage delivery and executor drivers: ADR 0008.
- The host driver: ADR 0034. The gaon driver it replaced: ADR 0046.
- Why an isolating driver's job reports to the server with a per-job token, not to the runner, ADR 0077; why drivers are built in rather than plugged in: ADR 0096.
- Per-repository secrets handed to trusted jobs by the job API, over per-pool secrets a driver mounts, secrets for every job and exchange only: ADR 0095.
- Contract v2 with nothing named, the driver port in environment terms, the host driver starting the agent, and the kubernetes driver on agent-sandbox with ADR 0078's restrictions kept, over v1, a bare Pod and the naru Machine driver: ADR 0096. The bare Pod and the Machine driver it supersedes: ADR 0078, ADR 0079.
- Export excludes images, so export content is defined by `tenancy.md`.

## Open questions

- **How a RuntimeClass is verified to meet `vm`.** No capability of garamsh/sandbox-capabilities at the revision of §Isolation levels guarantees a kernel per sandbox, so the kubernetes driver states `container` under every RuntimeClass. Options and a recommendation are on issue #381 (`needs-sauce`).
- **Image filesystem format.** Options: EROFS, SquashFS, ext4. Recommendation: EROFS for read-only layers, if the driver kernels support it; to be confirmed by measurement.
- **Layer composition in a job.** Which layers a job sees (organisation base, repository cache, source at a changeset, a per-job writable scratch layer) and how they combine. Options: overlay of read-only images with a writable scratch layer; one merged image per job. Recommendation: the four layers above, combined by overlay, since they change at different rates; the scratch layer is discarded with the job's environment.
- **Chunking and lazy fetch.** Options: whole-file fetch, chunked images fetched on demand. Recommendation: whole-file first, chunking when image size makes fetch time dominate.
- **Image cache eviction.** The runner's object cache is bounded and evicts the least recently used objects (ADR 0051); images have no cache yet. Options: least recently used per host, a fixed per-host budget, explicit retention per repository. Recommendation: least recently used within a per-host budget.
- **Scheduling by cache locality.** Options: ignore, prefer runners already holding the version, require it. Recommendation: prefer; expressed through the label and pool routing in `runner.md`.
- **Quotas of cache refs and outputs** per organisation, beyond their removal after the output retention (ADR 0083). Options: none until a store fills; a per-organisation budget enforced through garam. No recommendation yet.
- **Working-cache volumes attached to a job's environment** in place of downloaded cache trees. Under the kubernetes driver it needs a node-local cache or a volume the `Sandbox` mounts (ADR 0096). Executor caches (#330) decide it.
