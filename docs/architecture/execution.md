# Execution

How a job's environment is built from repository data: caches, images, their delivery to a runner, and the executor drivers that run the job.

## Current decisions

### Caches and images (ADR 0007)

- Users see only the repository. A cache is versioned repository data; repository objects are the source of truth.
- A read-only filesystem image used for mounting is derived data: rebuildable, cacheable anywhere, excluded from export.
- An organisation holds a base layer shared by its repositories (`tenancy.md`). How it and other layers combine in a job is open.
- Promoting a new cache version is a server policy limited to trusted jobs, because an untrusted job writing the cache would poison later jobs.
- **A build cache is a cache ref** (ADR 0049).
  - The ref maps (repository, folder, cache path) to a tree in the object store.
  - A job starts from the ref's tree.
  - The ref advances to the tree the job leaves only when the job passed and its changeset is later on `main` than the one the ref records. Otherwise the job's changes are dropped.
  - A trusted job is a post-land job on `main`.
  - A cache is not part of a check's key.
  - A ref neither advanced nor read for `CODEHUB_OUTPUT_RETENTION_DAYS` (30 by default) is removed, and a check's output tree is kept for that long after its job ended; a result-cache entry whose output tree is past it is removed, so the check runs again (ADR 0083). Not implemented.
- **A workspace has its own cache refs** (ADR 0051).
  - Each maps (repository, workspace instance, cache path) to a tree, for each cache path `.codehub/run.toml` names. The first run naming the path creates it from the root folder's ref of that path on `main`, or empty; seeding from `main`'s needs `read` on the whole repository.
  - It moves to the tree a run leaves when the command ended with an exit code, whatever the code, and the instance is open, by compare-and-swap from the tree the run started from; a ref moved meanwhile keeps the newer tree.
  - Moving on a job not on `main` refines the trusted-job limit above and ADR 0049's dropped changes: only the workspace's own runs, by the principal who wrote it, read the ref.
  - A run never moves a ref of `main`, and a workspace's refs are removed when its instance closes.

### Delivery (ADR 0008)

- Images live in object storage behind an S3-compatible API.
- A runner fetches an image through a short-lived presigned URL the server issues, caches it on its host keyed by version hash, and refetches only when the version changes.
- Images are kept as image files, not extracted.

### Executors (ADR 0008, ADR 0077)

- The server and the runner core do not know the execution environment. An executor driver runs the job and removes its environment; attaching images is image-based job environments' (#329).
- **Three drivers are decided**, built into `codehub-runner` and selected by `--executor`: `host` (the default, ADR 0034), `kubernetes` (ADR 0078) and `machine` (ADR 0079). The gaon driver (ADR 0046) is superseded by ADR 0077; it stays in the tree, taking no new work, until #328 removes it with its settings. The kubernetes and machine drivers are decided and not yet built. There is no out-of-process driver protocol: the backends are themselves versioned public interfaces (the Kubernetes API, naru's `machines/v1alpha1`), and the runner protocol is public (ADR 0077).
- **Each driver states its isolation**, which the runner states at claim and a pool may require (`runner.md` §Pools): `none` (host), `container` (kubernetes), `vm` (machine, or kubernetes with a RuntimeClass the operator states runs each Pod in its own virtual machine).
- **The host driver** runs a job's command under `/bin/sh -c` in a fresh directory on the runner's host, fetches the changeset's files by presigned URL and checks each against its address, gives the command the job's organisation, repository, changeset and check name in `CODEHUB_ORGANISATION`, `CODEHUB_REPOSITORY`, `CODEHUB_CHANGESET` and `CODEHUB_CHECK`, keeps the last 64 KiB of its combined output as the result's tail, stops the job's process group on cancel or timeout (a termination request, then a kill after a grace period), kills what the command left running, and removes the directory. For a run (ADR 0051) it sets `CODEHUB_DRAFT`, sets `CODEHUB_CHANGESET` to the workspace's base and leaves `CODEHUB_CHECK` unset, and keeps standard output and standard error apart, each whole up to 64 MiB. Every job's files come through the runner's object cache (`runner.md`). It isolates nothing: a runner on it must be trusted with what its jobs run. It takes no job token.
- **An isolating driver runs the job agent** (ADR 0077). The environment contract, `executor/v1`, is what every isolating driver gives it:
  - the configured image, holding `codehub-runner`, started as `codehub-runner run-job`;
  - `CODEHUB_SERVER` and `CODEHUB_JOB` in the environment, and the job token as a file at `/run/codehub/job-token`, mode 0400;
  - a writable working directory and the configured resources;
  - egress to the server and the object store, and to the destinations the operator lists; no path to the runner or to another job's environment;
  - no other credential;
  - removal after the job.

  An addition keeps `executor/v1`; anything else is `executor/v2`.
- **The job agent** describes its job through the job API (`/v1/job/`, served by `runner-api`; the job token is accepted there only; ADR 0090), fetches and checks the files, runs the command as the host driver does, uploads what the object store lacks through granted URLs, reports its end and what `runner.md` says a job reports, and exits with the command's code. It never contacts the runner. The runner heartbeats the lease meanwhile, removes the environment when the heartbeat answers `ended`, and reports an executor error naming the backend's reason when the environment ends with no report taken, never an invented exit code.
- **The kubernetes driver** (ADR 0078) runs each job as a bare Pod (`restartPolicy: Never`, `activeDeadlineSeconds` of the timeout plus a minute) with the job token from a Secret the Pod owns, in a job namespace per pool that enforces the `restricted` Pod Security level, a deny-by-default `NetworkPolicy` and a `ResourceQuota`. The Pod has no service-account token, runs as non-root with every capability dropped and `RuntimeDefault` seccomp, and has requests equal to limits. The runner's `Role` there covers Pods and Secrets only, with no exec, attach or logs. A Pod unschedulable or not pulled at the start timeout (10 minutes) releases its job.
- **The machine driver** (ADR 0079) runs each job as a naru Machine `cj-<job id>` through `machines/v1alpha1`, as a `caller` whose key and certificate the runner keeps and renews, with the token in `files`, an egress `networkPolicy` of the server, the object store and the listed destinations, and no volume or service. It follows `GET .../events` and deletes the Machine after any end. naru restarts a Machine whose entrypoint exits; a restarted agent finds its token refused and exits. codehub drives no VMM.
- **Job secrets belong to a repository** (ADR 0095). The job API hands them only to a trusted job, one whose changeset has landed on `main` or whose ref is a release ref; no driver mounts them, so the executor and its backend hold none, and the agent passes them to the command. An outside cloud is reached by exchanging the job identity token (`access.md`, ADR 0094) where it offers that. How they are kept at rest and which action administers them are open in `access.md`. Not implemented.
- **`codehub-runner check-executor`** (ADR 0047) starts one environment through the configured driver with no server, the agent taking a description from a file the driver places, and prints the end and log tail the backend gives.

### Ports

Declared in the application's terms (`docs/architecture/structure.md`); the adapters are the technologies named here.

- **Image store** — stores and retrieves derived images and issues time-limited access to them. Adapter: S3-compatible object storage, with presigned URLs.
- **Image builder** — derives an image from repository objects for a cache version. Adapter: not decided, see open questions.
- **Executor driver** — starts a disposable environment for one job, waits for its end, stops and removes it, lists the environments its pool's runners made, and states its isolation. Adapters: host, kubernetes (ADR 0078) and machine (ADR 0079). Lives on the runner side of the hexagon; the runner core, and `codehub-runner check-executor` (ADR 0047), call it without knowing which it is.
- **Cache refs** — the pointer from (repository, folder, cache path) to a cache's tree. A port of its own on the server side, described in `runner.md` §Ports.
- **Repository objects** — the source of truth images are derived from. Described in `source-control.md` and `tenancy.md`, not here.

## Rationale

- Cache model C and the rejected alternatives: ADR 0007.
- Object-storage delivery and executor drivers: ADR 0008.
- The host driver: ADR 0034. The gaon driver it replaced: ADR 0046.
- Why an isolating driver's job reports to the server with a per-job token, not to the runner, and why drivers are built in rather than plugged in: ADR 0077.
- Per-repository secrets handed to trusted jobs by the job API, over per-pool secrets a driver mounts, secrets for every job and exchange only: ADR 0095.
- The Kubernetes driver's bare Pod, namespace and restrictions: ADR 0078. naru Machines over a VMM codehub drives: ADR 0079.
- Export excludes images, so export content is defined by `tenancy.md`.

## Open questions

- **What naru's Machine API offers a job** (ADR 0079), asked of naru's lead: a run-once option or an entrypoint exit code in the status; egress named by host where addresses move; pulling the job image from codehub's registry; a caller's create and delete rate and quota; whether the Machine API is reachable from aurora's Kubernetes Pods. The driver holds without the first two.
- **Image filesystem format.** Options: EROFS, SquashFS, ext4. Recommendation: EROFS for read-only layers, if the driver kernels support it; to be confirmed by measurement.
- **Layer composition in a job.** Which layers a job sees (organisation base, repository cache, source at a changeset, a per-job writable scratch layer) and how they combine. Options: overlay of read-only images with a writable scratch layer; one merged image per job. Recommendation: the four layers above, combined by overlay, since they change at different rates; the scratch layer is discarded with the job's environment.
- **Chunking and lazy fetch.** Options: whole-file fetch, chunked images fetched on demand. Recommendation: whole-file first, chunking when image size makes fetch time dominate.
- **Image cache eviction.** The runner's object cache is bounded and evicts the least recently used objects (ADR 0051); images have no cache yet. Options: least recently used per host, a fixed per-host budget, explicit retention per repository. Recommendation: least recently used within a per-host budget.
- **Scheduling by cache locality.** Options: ignore, prefer runners already holding the version, require it. Recommendation: prefer; expressed through the label and pool routing in `runner.md`.
- **Quotas of cache refs and outputs** per organisation, beyond their removal after the output retention (ADR 0083). Options: none until a store fills; a per-organisation budget enforced through garam. No recommendation yet.
- **Working-cache volumes attached to a microVM** in place of downloaded cache trees. Under the machine driver this builds on naru's Machine volumes, available now (ADR 0079); under the Kubernetes driver it needs a node-local cache (ADR 0078). Executor caches (#330) decide it.
