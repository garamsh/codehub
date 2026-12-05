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

### Executors (ADR 0008)

- The server and the runner core do not know the execution environment.
- An executor driver both runs the job and attaches the images. Drivers: microvm (default), kubernetes (images attached via CSI), host.
- **Two drivers are decided**, selected by the runner's `--executor` option: `host` (the default, ADR 0034) and `gaon` (ADR 0046).
- **The host driver** runs a job's command under `/bin/sh -c` in a fresh directory on the runner's host, fetches the changeset's files by presigned URL and checks each against its address, gives the command the job's organisation, repository, changeset and check name in `CODEHUB_ORGANISATION`, `CODEHUB_REPOSITORY`, `CODEHUB_CHANGESET` and `CODEHUB_CHECK`, keeps the last 64 KiB of its combined output as the result's tail, stops the job's process group on cancel or timeout (a termination request, then a kill after a grace period), kills what the command left running, and removes the directory. For a run (ADR 0051) it sets `CODEHUB_DRAFT`, sets `CODEHUB_CHANGESET` to the workspace's base and leaves `CODEHUB_CHECK` unset, and keeps standard output and standard error apart, each whole up to 64 MiB. Every job's files come through the runner's object cache (`runner.md`). It isolates nothing: a runner on it must be trusted with what its jobs run. No image is attached.
- **The gaon driver** (ADR 0046) runs each job in a `runStrategy: Once` MicroVM on gaon, created from a configured image that holds `codehub-runner`. The job description, with its download URLs and a per-job result secret, goes into a `Secret` that the MicroVM takes as a file by reference. Inside, `codehub-runner run-job` runs the job as the host driver does and posts its end and output tail to the runner's result listener, authorised by the result secret; the runner reads the MicroVM's phase until it is `Succeeded` or `Failed`. A final phase with no result is an executor error, never an invented exit code. The driver deletes the MicroVM on cancel or timeout, deletes the MicroVM and the Secret after every job, and at start deletes what carries its runner name's label. A description over a Secret's bound (512 KiB) fails before anything is created. The listener speaks plain HTTP, and the runner runs in a gaon MicroVM, because gaon authenticates no other caller without a client certificate. No image is attached.
- The VMM is not chosen for a driver of codehub's own; under the gaon driver it is gaon's and mvmd's (ADR 0046).
- **gaon is discontinued** (garamsh/aurora#749 decision 18, garamsh/aurora#804 decision 1). The gaon driver stays in the tree as it is, built and tested against gaon's API server, and takes no new work. Its live run (#158, #136) does not happen.

### Ports

Declared in the application's terms (`docs/architecture/structure.md`); the adapters are the technologies named here.

- **Image store** — stores and retrieves derived images and issues time-limited access to them. Adapter: S3-compatible object storage, with presigned URLs.
- **Image builder** — derives an image from repository objects for a cache version. Adapter: not decided, see open questions.
- **Executor driver** — runs one job in a disposable environment with the given images attached. Adapters: host and gaon (the microvm driver of ADR 0008, with gaon placing the MicroVM); kubernetes is not decided. Lives on the runner side of the hexagon; the runner core, and `codehub-runner check-executor` (ADR 0047), call it without knowing which it is.
- **Cache refs** — the pointer from (repository, folder, cache path) to a cache's tree. A port of its own on the server side, described in `runner.md` §Ports.
- **Repository objects** — the source of truth images are derived from. Described in `source-control.md` and `tenancy.md`, not here.

## Rationale

- Cache model C and the rejected alternatives: ADR 0007.
- Object-storage delivery and executor drivers: ADR 0008.
- The host driver: ADR 0034. The gaon driver, and why a job reports its own result instead of gaon returning it: ADR 0046.
- Export excludes images, so export content is defined by `tenancy.md`.

## Open questions

- **VMM for a microvm driver of codehub's own**, should one be needed beside the gaon driver. Options: Firecracker, Cloud Hypervisor, QEMU microvm. Recommendation: choose after the image attach mechanism is fixed, because it decides which VMMs qualify.
- **A Kubernetes driver.** ADR 0046 rejected one only because aurora's cluster ran gaon; the platform is now Kubernetes clusters that naru provides, with the microVM as the boundary (garamsh/aurora#804). Open until a goal names it: whether the job's exit code and output come back through Kubernetes or, as under gaon, from the job itself, and how mvmd is selected. What such a driver would need is in garamsh/aurora#749 issuecomment-6852945163.
- **Image filesystem format.** Options: EROFS, SquashFS, ext4. Recommendation: EROFS for read-only layers, if the driver kernels support it; to be confirmed by measurement.
- **Layer composition in a job.** Which layers a job sees (organisation base, repository cache, source at a changeset, a per-job writable scratch layer) and how they combine. Options: overlay of read-only images with a writable scratch layer; one merged image per job. Recommendation: the four layers above, combined by overlay, since they change at different rates; the scratch layer is discarded with the job's environment.
- **Chunking and lazy fetch.** Options: whole-file fetch, chunked images fetched on demand. Recommendation: whole-file first, chunking when image size makes fetch time dominate.
- **Image cache eviction.** The runner's object cache is bounded and evicts the least recently used objects (ADR 0051); images have no cache yet. Options: least recently used per host, a fixed per-host budget, explicit retention per repository. Recommendation: least recently used within a per-host budget.
- **Scheduling by cache locality.** Options: ignore, prefer runners already holding the version, require it. Recommendation: prefer; expressed through the label and pool routing in `runner.md`.
- **Quotas of cache refs and outputs** per organisation, beyond their removal after the output retention (ADR 0083). Options: none until a store fills; a per-organisation budget enforced through garam. No recommendation yet.
- **Working-cache volumes attached to a microVM** in place of downloaded cache trees. This depends on naru and mvmd gaining disk clones and volume attachment (garamsh/aurora#811 issuecomment-6872422105).
