# Operations

How the server is run in production: what bounds a process under load, what it reports about itself, how the chart deploys its roles, and how the claim that no acknowledged landing is lost is tested. Roles and PostgreSQL modes are `ADR 0052` and `ADR 0054`; this file holds what an operator and a reviewer of the deployment need to know now, and when the pipeline runs its checks.

## Current decisions

### Bounds on a process

- **Every limit is a setting of the serving roles** (`api`, `runner-api`, `all`), per process unless said otherwise, with a default that a single process under the checks never meets (ADR 0055).
- **Rate:** a token bucket per authenticated principal on the user API, 100 requests a second with a burst of 200; over it is 429 with `Retry-After`. Runner routes are not rate limited.
- **Rate across replicas** (ADR 0063): `--rate-limit-scope replicas` keeps one bucket per principal in PostgreSQL for every process sharing it, taken a tenth of a second of the rate at a time; where the database does not answer within 250 ms, a process limits by itself for 5 s. The default, `process`, multiplies the limit by the replicas.
- **Size:** 1 MiB for a request body; the runner routes read up to 64 MiB, fixed. More is 413.
- **Time:** 60 seconds for a request, answered 503. The runner's claim, a landing and the runner's result are exempt from this bound and each has its own.
- **Concurrency:** 512 requests in flight per process, answered 503 with `Retry-After`. `/healthz`, `/readyz` and `/metrics` are outside every limit, so a busy process stays ready.
- **Calls a process makes** carry timeouts taken from the adapter's constructor: identity 10 s, decision point 10 s (at most 14), object store connect 3 s and read 10 s. A timeout is a 5xx, never a refusal of the caller.
- **Shutdown:** on SIGTERM the process answers `/readyz` with 503, goes on serving for a fifth of the deadline (at most 5 s), then stops accepting and finishes what is in flight until 25 s. The chart's grace period of each role exceeds that and the chart does not render where it does not.
- **PostgreSQL** pool, acquire and statement timeouts are ADR 0054's and are not repeated here.

### What the server reports

- **Metrics** are served at `/metrics` on each serving role's listening address, or, where `--metrics-listen` gives one, on that address alone with the listening address answering it 404, except the `login` role, which takes no metrics address, and the login module's listener in `all`, which serves no `/metrics` (ADR 0125); Prometheus text format, no token (ADR 0056): request duration by method, route template and status; the landing gate's wait and hold, attempts and lost swaps; each outbound call's duration and errors by dependency; the database pool's connections and a probed acquire time; each statement's duration by its text and each connection acquire's duration (ADR 0063); and the backlog (`codehub_queue_depth`, `codehub_queue_oldest_age_seconds`, `codehub_outbox_pending`), with each runner pool's queued and held jobs and runs by organisation and pool (`codehub_runner_pool_jobs_queued`, `codehub_runner_pool_jobs_held`, ADR 0080).
- **`/metrics` is not exposed outside the cluster.** It names organisations and runner pools, and tenant-chosen label strings, to whoever reaches a pod's port, so it is scraped from inside the cluster only; the chart's routes do not carry it (Routing, below), and the chart serves it on a port of its own that a kubernetes runner's jobs, which reach `runner-api`'s http port, are not let reach (ADR 0125). That the scrape names a tenant's organisation and pools departs from ADR 0056's "names no tenant data", recorded in that ADR's errata.
- **The backlog gauges come from the `worker` and `all` roles only**, and every worker reports the whole backlog, not a share. Whatever sums them over pods multiplies the depth by the worker count.
- **Label sets of the queue gauges are bounded**: the 16 deepest per kind keep a series, the rest are folded into `other`, and the recorder forgets a series nothing has set for 5 minutes. The label string is a tenant's and is readable on the unauthenticated scrape.
- **Traces** are exported over OTLP, HTTP only, where the environment names an endpoint; a request continues an incoming `traceparent` and holds its statements' and acquires' timings as span events. The runner sends a `traceparent` with each call and, where the environment names an endpoint, exports a span per job, its execution and each call (ADR 0063). **Logs** are one JSON line a request on standard output, naming the trace, and one more at `ERROR` in the request's span for a server error a failure caused, naming the failure and its sources, such as the decision point's address, its status and the action asked (issue #496); no header, query or body is logged.

### The chart

- **`deploy/helm/codehub`** deploys `api`, `runner-api` and `worker` each as a Deployment with replicas, resources, an optional autoscaler, a disruption budget, pod anti-affinity and probes; `migrate` is a Job Helm runs before an install and an upgrade, on a direct PostgreSQL URL (ADR 0057).
- **No secret is a value:** each credential is an existing Secret named by name and key. PostgreSQL and S3 are values: the chart installs neither.
- **The pool is sized per pod:** `postgres.poolSize` is 10 and the sum over every pod that can run at once must stay below `max_connections` (ADR 0037); `values.yaml` states the sum.
- **Pods run non-root with a read-only root filesystem** and an `emptyDir` at `/tmp`.
- **`/metrics` is on the port `metrics.port`** (9090) of each role, named `metrics` on its pod and on the `api` and `runner-api` Services, with `CODEHUB_METRICS_LISTEN` set and the scrape annotations pointing at it; an empty `metrics.port` leaves it on the serving port, and a port a role already serves on fails the render (ADR 0125).
- **Routing** is an `Ingress`, a Gateway API `HTTPRoute` or both, each off by default and independent; both send `/v1/runner/` and `/v1/job/` to `runner-api` and the rest of `/v1/` to `api`, and route nothing else but the exact path `/.well-known/jwks.json` to `api` (ADR 0068) and, where `jobToken.issuer` is given, the exact paths `/.well-known/job-jwks.json` and `/.well-known/openid-configuration` (ADR 0122), so the probes and `/metrics` are not public (ADR 0060), and the registry's own `HTTPRoute` sends `/v2/` to it (ADR 0058). Where `web` is on, the `HTTPRoute` also sends `/`, `/assets`, `/auth` and `/web/api` to the `web` role, which therefore serves its probes and `/metrics` on its metrics address alone (ADR 0127). The 64 MiB body limit is the cluster's to set on the controller or the gateway; `ci/full.yaml` sets it for ingress-nginx.
- **`authzen.keySecret`** mounts the `private-key-jwt` key read-only into `api`, `runner-api` and `worker` and sets `CODEHUB_AUTHZEN_KEY_FILE`; a rotated key takes a rollout (ADR 0058). The Secret contract is in `docs/guide/deployment.md`.
- **`authzen.signer: transit`** signs in OpenBao Transit instead: no key is mounted, the `transit` values set `CODEHUB_TRANSIT_*`, and the same roles run as the ServiceAccount `serviceAccount.name` (`codehub-api`), whose token is mounted only in this mode; a rotated key version takes no rollout (ADR 0068).
- **`jobToken`** turns check jobs' identity tokens on where `issuer` is given and sets the `CODEHUB_JOB_TOKEN_*` settings (ADR 0122). With `signer: file` it mounts `keySecret` into `api` and `runner-api` alone, mode 0400 under the pod's `fsGroup`; with `signer: transit` it mounts no key and gives those two roles the ServiceAccount's token, as `authzen.signer: transit` gives all three.
- **`authzen.caSecret` and `authzen.tokenCaSecret`** mount the CA each endpoint is pinned to (the policy service, and the token endpoint) read-only into the same roles and set `CODEHUB_AUTHZEN_CA_FILE` and `CODEHUB_AUTHZEN_TOKEN_CA_FILE`; a rotated CA takes a rollout, with the new CA added beside the old one first (ADR 0059).
- **The `worker` runs backups, collection and purges:** a repository bundle daily where a backup destination is set, a daily sweep of each repository's unreferenced objects where it is turned on (`collection.enabled`, `collection.intervalHours` and `collection.graceDays` in the chart, `source-control.md`, ADR 0083), and the purge of each deletion past its retention (`tenancy.md`, ADR 0071, ADR 0072).
- **Examples, off by default:** a runner Deployment, which names itself by its X.509-SVID alone (`runner.spiffe`, which needs `runnerApi.mtls`; ADR 0093) and refuses the client-credentials values it no longer takes by name (ADR 0124), and a KEDA `ScaledObject` scaling it on its pool (`keda.pool`): by default the pool's queued plus held jobs, each the greatest any worker reports, against `runner.maxJobs` per replica (ADR 0080). An empty result is the scaler's error, not 0 (`ignoreNullValues: "false"`), so a worker that is down, a scrape gap, a failed backlog read or a misspelt `keda.pool` keeps the replicas there are instead of scaling them to 0.
  - **The held count keeps the replica count, not the replicas that hold jobs.** A pool whose runners keep up still has as many replicas as its running jobs need, but which pod a scale-down stops is the Deployment's choice, not the scaler's: a stopped runner drains, and a job longer than its `--drain-timeout` is released and starts over on another runner.
  - **One runner Deployment per pool.** A job more than one pool admits is counted in each of them, and a pool whose registrations offer different labels, or whose least isolation is above what that Deployment's runner states, counts jobs the Deployment's runners cannot claim, which scales it up for nothing. A pool scaled by one Deployment whose runners all register the same labels and state at least the pool's isolation counts only what they take.
- **The chart is released with the tag:** the release tag sets its `version` and `appVersion`, and it is pushed to `codehub/charts/codehub` in `registry.garam.sh`, which refuses to overwrite a tag, where aurora pins it by digest (ADR 0061, ADR 0110).
- **`web`** deploys the web role (ADR 0127), off by default: a Deployment and a Service, the sealing key file from a Secret or the ServiceAccount's token for Transit, and the built app from the server image; while it is off the chart renders as before, and with it on an empty `metrics.port` fails the render. Its pods fetch file content at `s3.publicEndpoint` where that is given, since `/v1`'s download URLs are signed for it.
- **`login`** deploys the login role (ADR 0108), off by default: a Deployment and a Service on its own port, with the same probes and `/metrics` as the other serving roles, a database URL and a signing key of its own from Secrets, none of the core's configuration, and the migrate Job given `CODEHUB_LOGIN_ISSUER` so that it migrates schema `login` too. An issuer that is more than an https origin fails the render, and `login.trustedProxies` names the proxies in front, without which everyone behind them counts as one address. The routes do not carry it; the cluster routes the issuer's URL to its Service.
- **`make helm-check`** lints and renders every set of values in `ci/` and is part of `make ci`.

### Fault runs

- **`make kind-faults`** (not part of `make ci`; a manual-dispatch workflow runs it) kills things under load in a kind cluster with CloudNativePG (three instances, synchronous replication, a PgBouncer pooler), RustFS (one server, `deploy/helm/tests/rustfs.yaml`; MinIO is not used, garamsh/codehub#447 item 5), Dex, the chart and the registry, and reads every acknowledged landing back (ADR 0057). A scenario passes where none is missing, changed or dangling and landings succeed again within its limit; recovery counts only an unanswered request or a 5xx, and needs a success at or after the fault.
- **The five scenarios and their limits:** an API pod force-killed, 30 s; the primary killed, 60 s; the same through the pooler, 75 s (60 plus PgBouncer's 15 s `server_login_retry`); the registry at three replicas, each serving uploads and blob reads; a restore drill, where what landed before the backup is intact and what landed after is absent or intact with its object.
- **A restore takes the database to a point no later than the copy of the objects.** The objects are copied after the base backup, so recover to the base backup's consistency point (`targetImmediate`) or to a target time at or before the object copy. Replaying all archived WAL past the object copy leaves landings that refer to missing objects, which the drill counts as dangling.
- **A database is not taken back further than the collection's grace against a bucket that went on** (ADR 0113): content may have been collected since. Going further back needs the bucket's copy of that time, or a bundle. Once the store and the ledger are on two servers, the ledger is restored to a point no later than the store's.
- **The limits are sums of their parts** derived from the settings in force, and are raised only with the part that explains it. The runs lift the rate limit (a test setting, not a bound) and set `synchronous` replication, without which a failover loses acknowledged landings.
- **A run fails with evidence:** the disk, the events, the pods' state and every pod's logs are printed and written to files before its cluster is deleted, a file that holds a credential the run made emptied first, and the workflow uploads them as an artifact; every step prints the free disk; and it refuses to start where a cluster of its name exists.

### The checks of a change

- **Three workflows check a change:** `ci` (`make ci`), `images` (`make images`) and `garam-e2e` (`make e2e-garam`), each on a pull request and on a push to `main` or a `goal/**` branch; a new run of a pull request cancels the one before it.
- **A draft pull request runs none of them:** each job is skipped, and marking the pull request ready runs them. GitHub reports a skipped job as successful and does not merge a draft.
- **`ci` runs on every pull request that is ready.** `images` and `garam-e2e` do not start for one that changes only paths their run does not read, which each workflow lists under `paths-ignore`; a path not listed runs them, and a push is not filtered.
- **Neither `images` nor `garam-e2e` can be a required status check as they stand:** GitHub leaves the check of a workflow skipped by a path filter pending, which would block the merge.
- **Dependabot groups the minor and patch versions of each ecosystem** into one pull request and leaves a major version its own (`.github/dependabot.yml`).

## Built

- **The checks of a change**: `.github/workflows/ci.yml`, `images.yml` and `garam-e2e.yml`, and the groups in `.github/dependabot.yml`.
- **The bounds**: `crates/codehub/src/overload.rs` and `crates/adapter-http/src/overload.rs`, and the rate across replicas in `crates/adapter-postgres/src/organisation/rate_allowance.rs`.
- **Reporting**: metrics and traces in `crates/codehub/src/telemetry.rs`, the runner's spans in `crates/codehub-runner/src/telemetry.rs`, and the OTLP export in `crates/otlp-export`.
- **The metrics address** `--metrics-listen` in `listen_and_serve` (`crates/codehub/src/lib.rs`), asserted per role by `crates/codehub/tests/roles.rs`.
- **The chart** `deploy/helm/codehub`: the roles' Deployments (`templates/roles.yaml`), with `/metrics` on its own port (`crates/codehub/tests/chart.rs`), the migrate Job, the `Ingress` and `HTTPRoute`, the runner and KEDA examples, checked by `make helm-check`; the release workflow `.github/workflows/release.yml` pushes it to `registry.garam.sh`.
- **The registry** is a Deployment of zot (`templates/registry.yaml`), one pod replaced whole, storing under `oci/` of the object store's bucket and collecting online (`registry.md`, ADR 0097).
- **The `worker`'s backups** (ADR 0071) where `--backup-destination` is set, `backup.destination` in the chart (`tenancy.md`).
- **The `worker`'s collection** of unreferenced objects (ADR 0083), `collection` in the chart (`source-control.md`).
- **The `login` role** (ADR 0108): its own listening address and database connection, schema `login` migrated by `migrate` and `all` where `--login-issuer` is given, `/readyz` 503 while that schema is older than the binary (`crates/codehub/src/login_role.rs`), and a chart Deployment and Service of its own, off by default (`templates/login.yaml`, `login` in the values); the privileges that keep its database user to schema `login` are the operator's to set (`docs/guide/deployment.md` §PostgreSQL; issue #470, lead decision of 2026-12-22).
- **The `web` role in the chart** (ADR 0127): a Deployment and a Service of its own, off by default, with its probes on `metrics.port`, which the render refuses to go without, and `/`, `/assets`, `/auth` and `/web/api` in the `HTTPRoute` (`templates/web.yaml`, `crates/codehub/tests/chart.rs`); the server image holds the app built in a stage of `deploy/server.Dockerfile` at `/usr/share/codehub/web`.
- **The fault runs**: `make kind-faults` runs `deploy/helm/tests/kind-faults.sh`, dispatched by `.github/workflows/kind-faults.yml`, which first removes from the runner what the run does not use and drops the Docker build cache once the server image is built.

## Decided, not built

- **The age of the permission copy as a metric**, the setting of its limits, the operator's command that puts a repository's rules back or to none, and the one that raises the term after a dump is loaded (ADR 0115, ADR 0116, ADR 0117).
- **A position for each follower of `main` as a metric**, for checks and the index, so that one falling behind is seen (ADR 0118, ADR 0119).

## Rationale

- Limits are per process and refuse quickly with a status the caller can act on, instead of queueing (ADR 0055); a shared limit uses the PostgreSQL the replicas already share, in batches, so most requests cost no statement (ADR 0063).
- Metrics are scraped and traces pushed, because a scrape needs no collector and a span lives in the process that holds it; `app` records through facades so it holds no registry (ADR 0056).
- `/metrics` may have an address of its own, which the chart uses, because the jobs of a kubernetes runner reach `runner-api`'s serving port and the scrape names organisations and pools (ADR 0125).
- A Deployment per role is what ADR 0052's split is for; the chart installs no database so the operator's choice of PostgreSQL mode stays theirs (ADR 0054, ADR 0057).
- The login module is one more role rather than a binary of its own, so one image, release and chart carry it, and its schema is its own so the core's migrations and an install without it are unchanged (ADR 0108).
- A fault run is real PostgreSQL promotion, a real pooler and real pod termination, since a mock of the cluster tests only the harness's idea of a failure (ADR 0057).

## Open questions

- A graceful drain and a rolling upgrade under load are not exercised by any run; the API scenario force-kills a pod.
- Faults the runs do not inject: a lost node, a partition between a role and PostgreSQL.
- That CloudNativePG keeps `synchronous_standby_names` right across a promotion is observed in the runs, not read from its documentation.
