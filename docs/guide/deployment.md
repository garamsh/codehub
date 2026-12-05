# Deployment

How to run the codehub server and runner images: what each image holds, what it is configured with, what it needs, and what to probe.

This file is the contract between codehub and whoever declares its deployment. Its two settings tables are compared with `codehub all --help` and `codehub-runner --help` by `crates/codehub/tests/deployment.rs` and `crates/codehub-runner/tests/deployment.rs`, and the Roles column of the server table with each role's own `--help`, so a setting added or removed in code, or moved between roles, fails the tests until this file says so.

## Contents
- Images
- Server roles
- Exporting and importing a repository
- Kubernetes
- Secret contract
- Server settings
- Runner options
- Checking an executor
- The runner on gaon
- What the server needs
- Identity provider and decision point
- PostgreSQL
- Health
- Telemetry
- How the runner reaches the server

## Images

A tag `vX.Y.Z`, `vX.Y.Z-dev.N` or `vX.Y.Z-rc.N` of this repository publishes both images, tagged with the version (the tag without its `v`) and never `latest` (`.github/workflows/release.yml`). N is a positive number with no leading zero. A tag with a suffix makes a GitHub pre-release that is not marked latest; any other tag publishes nothing. Each is built from the repository root with the Dockerfile named below.

| Image | Dockerfile | Entrypoint | Notes |
|---|---|---|---|
| `codehub/server:<version>` | `deploy/server.Dockerfile` | `/usr/local/bin/codehub` | Exposes port 8080. |
| `codehub/runner:<version>` | `deploy/runner.Dockerfile` | `/usr/local/bin/codehub-runner` | Holds `/bin/sh` and coreutils, which the host driver runs a job's command under. |

The same tag publishes the Helm chart as an OCI artifact, `codehub/charts/codehub:<version>`, in the registry of the images, with the chart's `version` and `appVersion` set to the release version and its digest in the GitHub release. Pull it by that digest: the repository is tag-immutable, so a version is pushed once.

- Both run as user 10001, not root, and are based on `debian:trixie-slim` with CA certificates.
- Both carry `org.opencontainers.image.version` and `org.opencontainers.image.revision` labels.
- No address, URL or secret is set at build time. Every setting comes from the variables below at run.
- The container takes a role first (`api`, `runner-api`, `worker`, `migrate` or `all`), then that role's options, after the entrypoint; with no role it runs `all`.
- A push that fails between the two images leaves only the server published. The repositories are tag-immutable, so a re-run cannot repair it and the repair is the next version.

## Server roles

The server binary runs as one role, named by its first argument (ADR 0052). The roles talk to each other only through PostgreSQL and the object store, so each can be deployed, scaled and restarted on its own.

| Role | Runs |
|---|---|
| `api` | The `/v1` API of users and agents, except `/v1/runner/`. |
| `runner-api` | The `/v1/runner/` API runners call: claim, heartbeat, result and uploads. |
| `worker` | The background work: delivering the directory outbox (ADR 0044), and queuing the checks a landing left unqueued (ADR 0076). |
| `migrate` | Applies the migrations the database has not had, and exits 0. |
| `all` | Migrates, then serves every route and does the background work of `worker`, in one process. |
| `bundle` | `export` or `import` of one repository, then exits (below); it is run by an operator, not deployed. |

- With no role, `codehub` runs `all`, so a deployment of one process is unchanged.
- Only `migrate` and `all` change the schema. Run `migrate` once, before `api`, `runner-api` and `worker` of a new version start.
- Each role takes only the options its row in the table below lists, and refuses another with exit code 2. An environment variable of an option a role does not take is ignored.
- `api` and `runner-api` serve the probes below on the listening address, as `worker` does for its own.

## Exporting and importing a repository

`codehub bundle export` writes a repository as a full bundle into an OCI image layout (ADR 0071), and `codehub bundle import` creates a new repository from a bundle in one. Both run once and exit, and reach PostgreSQL and the object store as the roles do, so they take `--postgres-*`, `--s3-*` and `--log-*` settings; neither migrates the database.

```sh
codehub bundle export --organisation acme --repository widgets --to /var/backups/widgets
codehub bundle import --from /var/backups/widgets --organisation acme --repository widgets-restored
```

- `--to` and `--from` take a directory or `s3://bucket/prefix`. An `s3` layout is reached with `--bundle-s3-endpoint`, `--bundle-s3-region`, `--bundle-s3-access-key` and `--bundle-s3-secret-key` (`CODEHUB_BUNDLE_S3_*`), each defaulting to the object store's setting.
- A layout holds one repository's bundles; exporting another repository into it is refused. `import --bundle <name>` picks one by its name in `index.json`; the newest is the default.
- The organisation must exist and the repository's name must be free. The imported repository has a new id and no grants. An import that fails after creating the repository leaves it hidden, holding its name.
- A bundle is not encrypted; encrypt the destination at rest.
- Memory: an export and an import hold one layer whole, its entries (under 1 GiB unpacked) together with its compressed blob, so allow 2 GiB beyond the process's own use. An object larger than 1 GiB is a layer of its own and is held whole as well.

## Kubernetes

`deploy/helm/codehub` deploys the `api`, `runner-api` and `worker` roles as Deployments, runs `codehub migrate` as a pre-install and pre-upgrade Job on a direct PostgreSQL URL (`postgres.migrateUrlSecret`), and installs neither PostgreSQL nor the object store. Every credential is an existing Secret named by `name` and `key`. Behind a transaction-mode pooler set `postgres.statementCache` to 1 or more and run the pooler with `max_prepared_statements` above 0 and `ignore_startup_parameters` holding `options` (ADR 0054). `terminationGracePeriodSeconds` must exceed `CODEHUB_SHUTDOWN_DEADLINE_SECONDS`, or the chart fails to render. `/metrics` is scraped by pod annotation. A restore must take the database to a point no later than the copy of the objects, the base backup's consistency point or a target time at or before the object copy: replaying all archived WAL past the object copy leaves landings that refer to missing objects (ADR 0057). `make helm-check` checks the chart; `make kind-faults` runs the fault runs, which `make ci` does not; they need docker, kind, kubectl, helm, crane and the AWS CLI, and public DNS for the registry's token realm (ADR 0057).

### Routing

The chart renders an `Ingress` (`ingress.enabled`), a Gateway API `HTTPRoute` (`httpRoute.enabled`), both, or neither where the cluster routes by its own means. Each is off by default, and enabling both renders both.

- **Choose `ingress`** where the cluster's entry is an ingress controller, and `httpRoute` where it is a Gateway (ADR 0058). Enable both only while moving from one to the other, on different hosts.
- **Both split the same way:** `/v1/runner/` goes to `runner-api`, the rest of `/v1/` and the exact path `/.well-known/jwks.json` (the public keys garam verifies codehub's assertions with, ADR 0068) to `api`; nothing else is routed, so `/healthz`, `/readyz` and `/metrics` stay inside the cluster (ADR 0060). The `HTTPRoute` takes `parentRefs` verbatim and `hostnames` from `httpRoute`.
- **The registry** has its own host, so its route has its own switch: `registry.httpRoute.{enabled,hostnames}` renders an `HTTPRoute` that sends `/v2/` to the registry, on the same `httpRoute.parentRefs`. The registry has no `Ingress`.
- **The 64 MiB body limit** (ADR 0055) is the cluster's to set on whichever route is used, and the chart sets it on neither: for ingress-nginx an annotation (`nginx.ingress.kubernetes.io/proxy-body-size: 64m`, set in `ingress.annotations`); for Envoy Gateway a `ClientTrafficPolicy` or `BackendTrafficPolicy` on the Gateway or the route. Where it is lower, a runner's result or an upload list is refused before the server sees it.

### Registry garbage collection

Where the registry is enabled the chart renders the CronJob `<release>-registry-gc` (`registry.gc`, ADR 0073), weekly by default (`registry.gc.schedule`). It makes the registry Deployment read-only, waits for the rollout, runs `registry garbage-collect --delete-untagged`, and makes the registry writable again whether the collection succeeded or not.

- **Pushes are refused while it runs**; pulls go on. Choose a quiet hour.
- **Deleting an image** takes `image_push`: `crane delete <registry>/<org>/<repo>/<name>@<digest>` removes the manifest, and deleting a tag removes the tag only. The next collection reclaims the bytes.
- **An image to keep carries a tag**: a manifest no tag reaches, such as one pushed by digest only, is removed. A multi-platform image pushed by tag keeps every platform.
- **A run killed without warning** (its node is lost) can leave the registry read-only until the next run. Make it writable by hand: `kubectl set env deployment/<release>-registry REGISTRY_STORAGE_MAINTENANCE_READONLY-`.
- **The kubectl image** (`registry.gc.kubectlImage`) needs `kubectl` and `sh`.

## Secret contract

Every Secret the chart reads, by value path. A Secret is never a value: it exists in the release's namespace before the install, and the chart reads it by `name` and key. The default key is the value's own `key` (`pemKey` and `jwksKey` for the registry's); a Secret of another key is named by setting it.

| Value path | Default key | Holds | Format | Roles that read it | Required |
|---|---|---|---|---|---|
| `postgres.urlSecret` | `url` | The URL of the writable primary the roles connect to, a transaction-mode pooler's where one is used (ADR 0054). | PostgreSQL URL | `api`, `runner-api`, `worker`; `migrate` where `postgres.migrateUrlSecret` names none | yes |
| `postgres.migrateUrlSecret` | `url` | A direct URL of the primary, which holds the advisory lock the migrations take. | PostgreSQL URL | `migrate` | no; `postgres.urlSecret` where it names none |
| `postgres.readUrlSecret` | `url` | The URL of a read replica. | PostgreSQL URL | `api`, `runner-api` | no; reads go to the primary where it names none |
| `s3.secretKeySecret` | `secret-key` | The object store's secret key. | string | `api`, `runner-api`, `worker` | yes |
| `registry.storage.secretKeySecret` | `secret-key` | The secret key the registry stores images with, and the purge removes them with. | string | registry, `worker` | where `registry.enabled` |
| `registry.httpSecret` | `http-secret` | The `http.secret` the registry's replicas share. | random string | registry | where `registry.enabled` |
| `registry.keySecret` (`pemKey`) | `signing.pem` | The key the registry's tokens are signed with. | PEM PKCS#8, ES256 (P-256) | `api`, `worker` | where `registry.enabled` |
| `registry.keySecret` (`jwksKey`) | `jwks.json` | The JWKS of that key's public half, whose `kid` is `registry.keyId`. | JSON (RFC 7517) | registry | where `registry.enabled`; the same Secret as `pemKey` |
| `authzen.keySecret` | `key.pem` | The private key that signs the `private-key-jwt` assertions (ADR 0042); mounted at `/etc/codehub/authzen/key.pem`, named by `CODEHUB_AUTHZEN_KEY_FILE`. | PEM PKCS#8, RSA or P-256 | `api`, `runner-api`, `worker` | where `CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION` is `private-key-jwt`; nothing is mounted where it names none |
| `transit.caSecret` | `ca.crt` | The certificate authorities OpenBao's certificate must chain to (ADR 0068); mounted at `/etc/codehub/transit-ca/ca.crt`, named by `CODEHUB_TRANSIT_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` | no; read only where `authzen.signer` is `transit`, and OpenBao is trusted through the system roots where it names none |
| `authzen.tokenCaSecret` | `ca.crt` | The certificate authorities the token endpoint's certificate must chain to, in place of the system roots (ADR 0059); mounted at `/etc/codehub/authzen-token-ca/ca.crt`, named by `CODEHUB_AUTHZEN_TOKEN_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` | no; the token endpoint is trusted through the system roots where it names none |
| `authzen.caSecret` | `ca.crt` | The certificate authorities the decision point's and garam's policy service's certificates must chain to, in place of the system roots (ADR 0059); mounted at `/etc/codehub/authzen-ca/ca.crt`, named by `CODEHUB_AUTHZEN_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` | no; the policy service is trusted through the system roots where it names none |
| `secretEnv[]` | the entry's `key` | Any secret setting of the server, such as `CODEHUB_AUTHZEN_CLIENT_SECRET`, as the variable the entry names. | string | api, runner-api, worker | no |
| `runner.clientSecretSecret` | `client-secret` | The runner example's OAuth client secret. | string | the runner example | where `runner.enabled` |
| `imagePullSecrets[]` | by `name` | The credentials for pulling the images. | `kubernetes.io/dockerconfigjson` | every pod and the `migrate` Job | no |

- **Names on the cluster that runs codehub for garam** (garamsh/discussions#6, discussioncomment-19779859, agreed 2026-11-21): namespace `codehub`, release `codehub`.
  - `codehub-db-runtime`, `codehub-db-migrate` and `codehub-db-read`, key `url`, for the three PostgreSQL values: the pooler, `-rw` directly, and `-ro`.
  - `codehub-s3`, key `secret-key`, for both `s3.secretKeySecret` and `registry.storage.secretKeySecret`; its identity is scoped to the buckets `codehub` and `codehub-registry`.
  - `codehub-registry-http`, key `secret`, so `registry.httpSecret.key` is `secret`.
  - `codehub-registry-signing`, keys `key.pem` and `jwks.json`, so `registry.keySecret.pemKey` is `key.pem`.
  - `codehub-authzen-key`, key `key.pem`: RSA PKCS#8, which garam accepts (garamsh/discussions#6, discussioncomment-19779853 says RSA only, at most two keys per service, `kid` the RFC 7638 thumbprint; from garam#2085 the keys are the deployment's, under the `codehub` app). Its public JWK goes to garam; set `CODEHUB_AUTHZEN_KEY_ID` to the thumbprint. With `authzen.signer: transit` this Secret is not used: the key is aurora's Transit key `codehub-authzen` (mount `transit`, Kubernetes auth role `codehub-transit` bound to the ServiceAccount `codehub-api`), and garam reads its public keys from `/.well-known/jwks.json` (ADR 0068).
  - `garam-policy-ca`, key `ca.crt`, for `authzen.caSecret`: the CA of garam's policy service, which serves the decision point and the directory changes. `garam-server-root`, key `ca.crt`, for `authzen.tokenCaSecret`: the root CA of garam's token endpoint. Both are in namespace `codehub`, and each holds one or several certificates (discussioncomment-19779859, 2026-11-21).
  - `ecr-pull`, in `imagePullSecrets`.
- **codehub's principal in garam** (ADR 0070): a garam with garam#2085 knows `grn:<org>/iam/installation/codehub`, the default under the `grn` profile, so `CODEHUB_AUTHZEN_CLIENT_ID` is left unset; a deployment that sets `grn:{organisation}/iam/service/codehub` removes it when garam moves to that release. A garam without it needs that value set.
- **The pooler behind `codehub-db-runtime`** (ADR 0054): PgBouncer 1.21 or later in transaction mode, with `max_prepared_statements` above 0 and `ignore_startup_parameters` holding `options`, and `postgres.statementCache` set to 1 or more. `max_connections` and `default_pool_size` cover the pods' pool sizes (50 at the chart's defaults: replicas times `postgres.poolSize`), the migrate connection and headroom (ADR 0037).
- **Restore order** (ADR 0057): take the database to a point no later than the copy of the objects, the base backup's consistency point or a target time at or before the object copy. Replaying all archived WAL past the object copy leaves landings that refer to missing objects.
- **A rotated key or Secret takes a rollout.** A mounted Secret file is updated in place, but a role reads `CODEHUB_AUTHZEN_KEY_FILE`, `CODEHUB_AUTHZEN_TOKEN_CA_FILE`, `CODEHUB_AUTHZEN_CA_FILE` and the registry key at start, and a Secret read as a variable is fixed at the pod's start; restart the Deployments after replacing one.
- **Rotating a pinned CA without a gap** (ADR 0059): a CA file holds any number of certificates and a client trusts every one. Add the new CA to the file beside the old one, restart the Deployments, and once garam serves certificates the new CA signed, remove the old one and restart again. A server restarted with only the new CA, before garam changed, refuses every call to garam.

## Server settings

Every setting is an option and a variable of the same name, the option's name upper-cased with the prefix `CODEHUB_`. A variable and the option both given: the option wins. A secret is marked `yes` below, and its value is hidden in the help output and in the server's configuration output.

The roles that serve listen on `127.0.0.1:8080` unless `CODEHUB_LISTEN` says otherwise, so in a container set it to an address that is reachable, such as `0.0.0.0:8080`. On SIGTERM or SIGINT it answers `/readyz` with 503 for a fifth of `CODEHUB_SHUTDOWN_DEADLINE_SECONDS` (at most 5 s), then stops accepting and finishes the requests in flight, for at most the deadline from the signal.

| Option | Variable | Secret | Roles | Purpose |
|---|---|---|---|---|
| `--listen` | `CODEHUB_LISTEN` | no | api, runner-api, worker, all | The address to listen on. |
| `--postgres-url` | `CODEHUB_POSTGRES_URL` | yes | api, runner-api, worker, migrate, all | The PostgreSQL database holding the metadata. |
| `--postgres-pool-size` | `CODEHUB_POSTGRES_POOL_SIZE` | no | api, runner-api, worker, migrate, all | Connections each server process holds; the sum over processes stays below PostgreSQL's `max_connections` (ADR 0037). |
| `--postgres-acquire-timeout` | `CODEHUB_POSTGRES_ACQUIRE_TIMEOUT` | no | api, runner-api, worker, migrate, all | Seconds taking a connection from the pool waits before the request fails; 1 to 3600, default 5. |
| `--postgres-statement-timeout` | `CODEHUB_POSTGRES_STATEMENT_TIMEOUT` | no | api, runner-api, worker, migrate, all | Seconds one statement may run before PostgreSQL cancels it; 0 sets no limit, default 30. Sent as a startup option; behind PgBouncer set `ignore_startup_parameters=options` and set it on the role. Needs no privilege. |
| `--postgres-statement-cache` | `CODEHUB_POSTGRES_STATEMENT_CACHE` | no | api, runner-api, worker, migrate, all | Prepared statements kept per connection, default 100. Behind a transaction-mode pooler it must be 1 or more and the pooler must track prepared statements (PgBouncer 1.21 or later, `max_prepared_statements` above it). 0 sends every statement unnamed, for a direct connection or a session-mode pooler; it fails behind a transaction pooler (ADR 0054). |
| `--postgres-read-url` | `CODEHUB_POSTGRES_READ_URL` | yes | api, runner-api, all | A read replica; serves only immutable address-keyed reads, a miss is read from the primary. Unset serves every read from the primary. |
| `--postgres-migrate-url` | `CODEHUB_POSTGRES_MIGRATE_URL` | yes | migrate, all | The URL migrations use, a direct connection to the primary where the main URL is a pooler (migrations take a session advisory lock). Unset uses `--postgres-url`. |
| `--landing-attempts` | `CODEHUB_LANDING_ATTEMPTS` | no | api, runner-api, worker, all | How often a landing is tried while `main` moves under it (ADR 0036). |
| `--owed-checks-grace-seconds` | `CODEHUB_OWED_CHECKS_GRACE_SECONDS` | no | worker, all | Seconds, 0 to 3600, default 60, a landing has to queue its checks itself before they are queued in the background (ADR 0076). |
| `--deletion-retention-seconds` | `CODEHUB_DELETION_RETENTION_SECONDS` | no | api, worker, all | Seconds a deleted organisation or repository can be undeleted before its purge is due, default 604800 (7 days); a purge is never due sooner than 300 seconds after the deletion (ADR 0072). |
| `--log-format` | `CODEHUB_LOG_FORMAT` | no | api, runner-api, worker, migrate, all | How a log line is written on standard output: `json` (one object per line, the default) or `text` (ADR 0056). |
| `--log-filter` | `CODEHUB_LOG` | no | api, runner-api, worker, migrate, all | Which log lines are kept: a level (`info` by default), or `target=level` directives separated by commas; it does not filter the exported spans (ADR 0056). |
| `--backlog-interval` | `CODEHUB_BACKLOG_INTERVAL` | no | worker, all | Seconds, 1 to 120, between reads of the queue depth and age and the directory outbox size, 15 by default (ADR 0056). |
| `--rate-limit-per-second` | `CODEHUB_RATE_LIMIT_PER_SECOND` | no | api, runner-api, all | Requests a second each caller of the user API may make (default 100), counted over what `--rate-limit-scope` names; runner routes are not limited (ADR 0055). |
| `--rate-limit-burst` | `CODEHUB_RATE_LIMIT_BURST` | no | api, runner-api, all | Requests a caller may make at once before the rate applies (default 200). |
| `--rate-limit-scope` | `CODEHUB_RATE_LIMIT_SCOPE` | no | api, runner-api, all | `process` (default): each process keeps its own limit. `replicas`: every process sharing the database keeps one limit between them, and limits by itself while the database does not answer (ADR 0063). |
| `--max-body-size` | `CODEHUB_MAX_BODY_SIZE` | no | api, runner-api, all | The largest request body in bytes, default 1048576; larger is answered 413. |
| `--request-timeout-seconds` | `CODEHUB_REQUEST_TIMEOUT_SECONDS` | no | api, runner-api, all | Seconds a request may take before 503, default 60, 1 to 3600; the claim and the landing are exempt. |
| `--max-in-flight` | `CODEHUB_MAX_IN_FLIGHT` | no | api, runner-api, all | Requests served at once by a process, default 512; one more is answered 503 with `Retry-After`. |
| `--identity-timeout-seconds` | `CODEHUB_IDENTITY_TIMEOUT_SECONDS` | no | api, runner-api, all | Seconds a request to the identity provider may take, default 10, 1 to 3600. |
| `--s3-connect-timeout-seconds` | `CODEHUB_S3_CONNECT_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds connecting to the object store may take, default 3, 1 to 3600. |
| `--s3-timeout-seconds` | `CODEHUB_S3_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds a request to the object store waits for its response to start and then for each next byte, default 10, 1 to 3600; a transfer as a whole has no bound. |
| `--authzen-timeout-seconds` | `CODEHUB_AUTHZEN_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds a request to the decision point, garam or the token endpoint may take, default 10, 1 to 14 (four of them, one entry's delivery, stay inside the relay's lease of 60 s). |
| `--shutdown-deadline-seconds` | `CODEHUB_SHUTDOWN_DEADLINE_SECONDS` | no | api, runner-api, worker, all | Seconds a stopping process lets requests in flight finish, default 25, 1 to 3600; then it drops them. Keep it under the pod's grace period. |
| `--runner-claim-hold` | `CODEHUB_RUNNER_CLAIM_HOLD` | no | runner-api, all | Seconds a runner's claim waits for a job. |
| `--runner-heartbeat-interval` | `CODEHUB_RUNNER_HEARTBEAT_INTERVAL` | no | runner-api, all | Seconds between the heartbeats runners are told to send. |
| `--runner-lease` | `CODEHUB_RUNNER_LEASE` | no | runner-api, all | Seconds a claim or heartbeat holds a job; it must exceed the heartbeat interval or the server refuses to start. |
| `--s3-endpoint` | `CODEHUB_S3_ENDPOINT` | no | api, runner-api, worker, all | The URL of the S3-compatible object store. |
| `--s3-region` | `CODEHUB_S3_REGION` | no | api, runner-api, worker, all | The object store's region. |
| `--s3-bucket` | `CODEHUB_S3_BUCKET` | no | api, runner-api, worker, all | The bucket holding the objects. |
| `--s3-access-key` | `CODEHUB_S3_ACCESS_KEY` | no | api, runner-api, worker, all | The access key. |
| `--s3-secret-key` | `CODEHUB_S3_SECRET_KEY` | yes | api, runner-api, worker, all | The secret key. |
| `--max-object-size` | `CODEHUB_MAX_OBJECT_SIZE` | no | api, runner-api, worker, all | The largest upload, in bytes. |
| `--grant-expiry-seconds` | `CODEHUB_GRANT_EXPIRY_SECONDS` | no | api, runner-api, worker, all | How long an upload or download grant lasts. |
| `--identity` | `CODEHUB_IDENTITY` | no | api, runner-api, all | `oidc` (default) or `introspection`. |
| `--oidc-issuer` | `CODEHUB_OIDC_ISSUER` | no | api, runner-api, all | The accepted issuer; required with `oidc`. |
| `--oidc-audience` | `CODEHUB_OIDC_AUDIENCE` | no | api, runner-api, all | The accepted audience; required with `oidc`. |
| `--jwks-min-refetch-seconds` | `CODEHUB_JWKS_MIN_REFETCH_SECONDS` | no | api, runner-api, all | The shortest time between fetches of the issuer's keys. |
| `--introspection-endpoint` | `CODEHUB_INTROSPECTION_ENDPOINT` | no | api, runner-api, all | The RFC 7662 endpoint; required with `introspection`. |
| `--introspection-client-id` | `CODEHUB_INTROSPECTION_CLIENT_ID` | no | api, runner-api, all | The client id at that endpoint; required with `introspection`. |
| `--introspection-client-secret` | `CODEHUB_INTROSPECTION_CLIENT_SECRET` | yes | api, runner-api, all | The client secret at that endpoint; required with `introspection`. |
| `--introspection-issuer` | `CODEHUB_INTROSPECTION_ISSUER` | no | api, runner-api, all | The issuer named where a response has no `iss`; required with `introspection`. |
| `--introspection-audience` | `CODEHUB_INTROSPECTION_AUDIENCE` | no | api, runner-api, all | The accepted audience; required with `introspection`. |
| `--authorisation` | `CODEHUB_AUTHORISATION` | no | api, runner-api, all | `postgres` (default) or `authzen`. |
| `--authzen-url` | `CODEHUB_AUTHZEN_URL` | no | api, runner-api, all | The AuthZEN decision point; required with `authzen`. |
| `--authzen-token-endpoint` | `CODEHUB_AUTHZEN_TOKEN_ENDPOINT` | no | api, runner-api, worker, all | The token endpoint for the decision point's bearer token; required with `authzen`. |
| `--authzen-client-id` | `CODEHUB_AUTHZEN_CLIENT_ID` | no | api, runner-api, worker, all | The client id there; required with `authzen`, except under `--authzen-profile grn`, where it defaults to `grn:{organisation}/iam/installation/codehub` (ADR 0070). With `private-key-jwt` a template holding `{organisation}`. |
| `--authzen-client-secret` | `CODEHUB_AUTHZEN_CLIENT_SECRET` | yes | api, runner-api, worker, all | The client secret there; required with `client-secret`, unused with `private-key-jwt`. |
| `--authzen-evaluations` | `CODEHUB_AUTHZEN_EVALUATIONS` | no | api, runner-api, all | Send Access Evaluations where the decision point offers them (ADR 0041). |
| `--authzen-profile` | `CODEHUB_AUTHZEN_PROFILE` | no | api, runner-api, worker, all | The names the adapter sends: `plain` (default) or `grn`, garam's. `grn` needs `authzen` and `private-key-jwt` (ADR 0043). |
| `--authzen-client-authentication` | `CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION` | no | api, runner-api, worker, all | `client-secret` (default) or `private-key-jwt`, one client and token per organisation (ADR 0042). |
| `--authzen-key-file` | `CODEHUB_AUTHZEN_KEY_FILE` | no | api, runner-api, worker, all | The path of the PEM PKCS#8 RSA or P-256 private key that signs the assertions; required with `private-key-jwt`. The key is read from the file, never from a setting. |
| `--authzen-token-ca-file` | `CODEHUB_AUTHZEN_TOKEN_CA_FILE` | no | api, runner-api, worker, all | The path of a PEM file of one or several certificates; where set, the token endpoint's certificate must chain to one of them and the system roots are not trusted for it. A missing file, or one with no certificate, stops the server at start. Read at start (ADR 0059). |
| `--authzen-ca-file` | `CODEHUB_AUTHZEN_CA_FILE` | no | api, runner-api, worker, all | The path of a PEM file of one or several certificates; where set, the decision point's and garam's policy service's certificates must chain to one of them and the system roots are not trusted for them. A missing file, or one with no certificate, stops the server at start. Read at start (ADR 0059). |
| `--authzen-signer` | `CODEHUB_AUTHZEN_SIGNER` | no | api, runner-api, worker, all | What signs the assertions (ADR 0068): `file` (default), the key of `CODEHUB_AUTHZEN_KEY_FILE`, or `transit`, the OpenBao Transit key `CODEHUB_AUTHZEN_TRANSIT_KEY`, which needs `private-key-jwt` and refuses a key file or a key id. |
| `--authzen-transit-key` | `CODEHUB_AUTHZEN_TRANSIT_KEY` | no | api, runner-api, worker, all | The Transit key that signs the assertions, such as `codehub-authzen`; required with `transit`. |
| `--transit-addr` | `CODEHUB_TRANSIT_ADDR` | no | api, runner-api, worker, all | OpenBao's base URL; required where a signer is `transit`. |
| `--transit-mount` | `CODEHUB_TRANSIT_MOUNT` | no | api, runner-api, worker, all | The path the Transit engine is mounted at, default `transit`. |
| `--transit-auth-path` | `CODEHUB_TRANSIT_AUTH_PATH` | no | api, runner-api, worker, all | The path OpenBao's Kubernetes auth is mounted at, default `kubernetes`. |
| `--transit-role` | `CODEHUB_TRANSIT_ROLE` | no | api, runner-api, worker, all | The Kubernetes auth role to log in as; required where a signer is `transit`. |
| `--transit-token-file` | `CODEHUB_TRANSIT_TOKEN_FILE` | no | api, runner-api, worker, all | The ServiceAccount token logged in with, read again at each login; default `/var/run/secrets/kubernetes.io/serviceaccount/token`. |
| `--transit-ca-file` | `CODEHUB_TRANSIT_CA_FILE` | no | api, runner-api, worker, all | The PEM file of the CAs OpenBao's certificate must chain to, in place of the system roots. |
| `--authzen-key-id` | `CODEHUB_AUTHZEN_KEY_ID` | no | api, runner-api, worker, all | The `kid` header of the assertions, such as the key's RFC 7638 thumbprint; optional. |
| `--authzen-issuer` | `CODEHUB_AUTHZEN_ISSUER` | no | api, runner-api, worker, all | The issuer identifier of the token endpoint's authorization server, the assertions' `aud`; required with `private-key-jwt`. |
| `--authzen-audience` | `CODEHUB_AUTHZEN_AUDIENCE` | no | api, runner-api, worker, all | Sent as the token request's `audience` parameter where given. |
| `--directory-changes` | `CODEHUB_DIRECTORY_CHANGES` | no | api, worker, all | Where repository and organisation changes go: `none` (default) or `garam`, garam's `ApplyEntityChanges` with the organisation's token. `garam` needs `CODEHUB_AUTHZEN_PROFILE=grn`, or the server refuses to start (ADR 0044). `none` accepts and discards every entry the outbox holds, so enable `garam` before creating any repository garam must know: one created under `none` is never sent later. |
| `--directory-garam-url` | `CODEHUB_DIRECTORY_GARAM_URL` | no | api, worker, all | The base URL of garam's policy service, which the entity changes are sent to; required with `garam`. |
| `--workspace-idle-days` | `CODEHUB_WORKSPACE_IDLE_DAYS` | no | api, worker, all | Days, at most 36500, a workspace may go with nothing recorded into it before it is closed without landing, 30 by default; `0` never closes one. `worker` and `all` close them; `api` answers when a workspace expires, so give `api` and `worker` the same value (ADR 0075). |
| `--directory-delivery-wait` | `CODEHUB_DIRECTORY_DELIVERY_WAIT` | no | api, all | Seconds, at most 3600, creating a repository waits for its change to reach the receiver, 2 by default; the creation is answered either way, and an undelivered change is retried. |
| `--registry-issuer` | `CODEHUB_REGISTRY_ISSUER` | no | api, worker, all | The `iss` of the tokens the registry's token endpoint issues, which the registry's `auth.token.issuer` names. The endpoint is on where all four `registry` settings are given and answers 404 where none is; some but not all stops the server. |
| `--registry-service` | `CODEHUB_REGISTRY_SERVICE` | no | api, worker, all | The `aud` of the tokens, the registry's `auth.token.service`; a request for another service is a 400. |
| `--registry-key-file` | `CODEHUB_REGISTRY_KEY_FILE` | no | api, worker, all | The file holding the PEM PKCS#8 ES256 (P-256) private key the tokens are signed with; the registry trusts a JWKS made from its public half. The path is not a secret, the file's content is. |
| `--registry-key-id` | `CODEHUB_REGISTRY_KEY_ID` | no | api, worker, all | The `kid` of the key, which the registry's JWKS names it by. |
| `--registry-url` | `CODEHUB_REGISTRY_URL` | no | worker, all | The URL of the registry's HTTP API, which the purge deletes manifests through (ADR 0073). The `worker` and `all` take the four token settings above and the six removal settings, `registry-url` and the five `registry-s3`, all together or none; anything else stops them. |
| `--registry-s3-endpoint` | `CODEHUB_REGISTRY_S3_ENDPOINT` | no | worker, all | The S3-compatible store the registry keeps its data in, addressed by path; the purge removes a repository's directories from it. The registry's `rootdirectory` is unset. |
| `--registry-s3-region` | `CODEHUB_REGISTRY_S3_REGION` | no | worker, all | That store's region. |
| `--registry-s3-bucket` | `CODEHUB_REGISTRY_S3_BUCKET` | no | worker, all | The registry's bucket. |
| `--registry-s3-access-key` | `CODEHUB_REGISTRY_S3_ACCESS_KEY` | yes | worker, all | That store's access key. |
| `--registry-s3-secret-key` | `CODEHUB_REGISTRY_S3_SECRET_KEY` | yes | worker, all | That store's secret key. |
| `--abandoned-import-days` | `CODEHUB_ABANDONED_IMPORT_DAYS` | no | worker, all | Days, 1 to 36500, default 7, an import may record no progress before the repository it left hidden is purged (ADR 0071). |

## Runner options

The runner is configured by options, and by the variables where the table gives one. It needs one source of tokens: either `--token-file`, or `--token-endpoint` with `--client-id` and `--client-secret-env`, not both. The client secret itself is read from the environment variable that `--client-secret-env` names, so that variable is a secret of the deployment, though no row below holds it.

| Option | Variable | Secret | Purpose |
|---|---|---|---|
| `--server` | `CODEHUB_RUNNER_SERVER` | no | The server's base URL. |
| `--token-file` | `CODEHUB_RUNNER_TOKEN_FILE` | no | A file holding the bearer token, read again before each request; the file's content is a secret. |
| `--token-endpoint` | `CODEHUB_RUNNER_TOKEN_ENDPOINT` | no | The OAuth token endpoint for the client-credentials grant. |
| `--client-id` | `CODEHUB_RUNNER_CLIENT_ID` | no | The OAuth client id. |
| `--client-secret-env` | `CODEHUB_RUNNER_CLIENT_SECRET_ENV` | no | The name of the variable holding the OAuth client secret. |
| `--work-dir` | `CODEHUB_RUNNER_WORK_DIR` | no | Where each job's directory is made; the system's temporary directory where absent. |
| `--object-cache-size` | `CODEHUB_RUNNER_OBJECT_CACHE_SIZE` | no | The most bytes of files the host executor keeps in `objects/` under the work directory between jobs, default 10737418240 (10 GiB); after each job the least recently used are removed until it fits. |
| `--once` | - | no | Claim once, run the job, and exit. |
| `--executor` | `CODEHUB_RUNNER_EXECUTOR` | no | Where a job's command runs: `host` (default), a process of the runner's machine, or `gaon`, a run-once MicroVM on gaon (ADR 0046). `gaon` needs the seven gaon options below, and the runner refuses to start without any one. |
| `--gaon-url` | `CODEHUB_RUNNER_GAON_URL` | no | The gaon API server's root URL, `https://` and ending in `/apis/compute.gaon.garam.sh/v1alpha1`; the runner sends its token only over https. |
| `--gaon-ca-file` | `CODEHUB_RUNNER_GAON_CA_FILE` | no | The PEM file of the certificate authority that signed the API server's certificate; it is the only authority the runner trusts for gaon. |
| `--gaon-token-file` | `CODEHUB_RUNNER_GAON_TOKEN_FILE` | no | A file holding the gaon service-account token, read again before each request; the file's content is a secret. |
| `--gaon-image` | `CODEHUB_RUNNER_GAON_IMAGE` | no | The image jobs run in, `<repository>@sha256:<digest>`: a digest, never a tag. It holds `codehub-runner` and what the jobs' commands need. |
| `--gaon-result-listen` | `CODEHUB_RUNNER_GAON_RESULT_LISTEN` | no | The address the runner listens on, in plain HTTP, for the results of jobs, such as `0.0.0.0:8090`. |
| `--gaon-result-url` | `CODEHUB_RUNNER_GAON_RESULT_URL` | no | The URL a job's MicroVM reaches that listener at. |
| `--gaon-runner-name` | `CODEHUB_RUNNER_GAON_RUNNER_NAME` | no | The value of the label `runner.codehub.garam.sh/name` on every MicroVM and Secret this runner creates: 1 to 63 alphanumerics, `-`, `_` or `.`, beginning and ending with an alphanumeric, and unique among the runners of one gaon cluster. The runner deletes every object that carries it when it starts. |
| `--gaon-job-user` | `CODEHUB_RUNNER_GAON_JOB_USER` | no | The numeric `uid:gid` a job's MicroVM runs as (`spec.user`), default `10001:10001`, the user of the runner image. The MicroVM's description file is owned by it; gaon makes a file without an owner root-owned, which the image's user could not read, and refuses a user given by name. |

`codehub-runner run-job` is the mode a job's MicroVM runs under gaon: it takes the path of the job file, needs neither the server nor credentials, and is not for a person to run.

## Checking an executor

`codehub-runner check-executor --command <command> [--timeout <seconds>]` runs one job with no files and that command through the executor that `--executor` and its settings configure (`--work-dir` for `host`, the gaon options for `gaon`), and exits with the command's code. An operator runs it to check an executor's setup before registering a runner (ADR 0047). It contacts no codehub server, so it needs neither `--server` nor a token setting. It stops the job as timed out after `--timeout` seconds, 600 by default, prints one line naming how the job ended and then the output tail, and exits 1 for an end that is not a code from 0 to 255 and 125 for an executor error. With `--executor gaon` it removes the objects that carry `--gaon-runner-name` when it starts, as the runner does, so give it a name of its own and never a live runner's: that runner's job in flight would be deleted.

## The runner on gaon

With `--executor gaon` the runner creates, reads, lists and deletes MicroVMs and Secrets of the group `compute.gaon.garam.sh` as the identity its token names. Give that identity a ClusterRole and a ClusterRoleBinding that allow `create`, `get`, `list` and `delete` on `microvms` and `secrets` in `compute.gaon.garam.sh`, each rule with a `labelSelector` on `runner.codehub.garam.sh/name` equal to the runner's `--gaon-runner-name`, so that the identity reaches only the objects of its own runner. The runner lists only with that selector.

Egress and ingress are the cluster's. A job's MicroVM must reach the object store's download URLs and the result URL, and the runner's own MicroVM must declare the port of `--gaon-result-listen` in its `spec.ports`, or the runner cannot receive a result. A job whose MicroVM cannot post its result ends as an executor error naming the MicroVM's final phase.

## What the server needs

- **PostgreSQL** reachable at `CODEHUB_POSTGRES_URL`. `migrate` and `all` migrate the schema forward (ADR 0022), so the user they connect as needs the right to create and alter tables in its database; the other roles need only the rights to use it.
- **An S3-compatible object store** at `CODEHUB_S3_ENDPOINT`, with the bucket `CODEHUB_S3_BUCKET` already made: the server does not create it. Clients and runners move object bytes to and from the store by presigned URL, so the endpoint must be reachable by them as well as by the server (ADR 0015).
  The identity needs `s3:ListBucket` on the bucket as well as object access: without it, S3 answers a missing key with 403, and `/readyz` stays 503.
- **An identity provider**, and in the external mode a decision point, as the next section states.

## Identity provider and decision point

What the two services beside codehub must offer. No codehub artefact (server, chart or image) contains or starts either one, on a single machine included; the operator runs them (ADR 0065).

An identity provider:

- **Issues access tokens bound to the deployment's one audience**, the configured `CODEHUB_OIDC_AUDIENCE` or `CODEHUB_INTROSPECTION_AUDIENCE` in `aud` (ADR 0028, ADR 0065).
- **May name an actor.** The caller is the token's `sub`; `act` is ignored and `cnf` is not required, so a garam bot's workspace token needs no setting of its own (ADR 0087).
- **Is verified in one of two ways**, chosen by `CODEHUB_IDENTITY` for the whole deployment, not per request (ADR 0029, ADR 0065). Choose introspection where a revoked token must be refused at once.
  - `oidc`: OpenID Connect Discovery 1.0 naming exactly the configured issuer, and a JWKS (ADR 0065). The token is a JWT signed with RS256, PS256 or ES256, with a `kid` header and the claims `iss`, `sub`, `aud` and `exp` (`crates/adapter-oidc/src/identity_verification.rs`).
  - `introspection`: RFC 7662, with codehub authenticating by its client id and secret over HTTP Basic. A response is accepted only with `active: true`, the audience and `sub` (ADR 0029, `crates/adapter-introspection/src/identity_verification.rs`).
- **For `ch login`**, offers the Device Authorization Grant (RFC 8628) and names its endpoint in OpenID Connect discovery, whichever way the server verifies (ADR 0021, ADR 0065). `ch` sends a client id, `ch` unless `--client-id` says otherwise, and no client secret. The access token may be a JWT or opaque: `ch` does not read it, and asks the server who logged in (ADR 0085), so the login succeeds only where the server accepts the token. A token obtained another way reaches `ch` through a token source (ADR 0031).

A decision point is needed only with `CODEHUB_AUTHORISATION=authzen`, the external mode; the default, `postgres`, needs none (ADR 0030, ADR 0065). It:

- **Answers OpenID AuthZEN Authorization API 1.0 Access Evaluation over HTTP** (ADR 0030).
- **Accepts a bearer token obtained by OAuth client credentials**, with a client secret or, where configured, a `private_key_jwt` assertion (RFC 7523) and one token per organisation (ADR 0030, ADR 0042).
- **Understands one of the two profiles**, `plain` or `grn`, selected by `CODEHUB_AUTHZEN_PROFILE`; `grn` needs `private_key_jwt` (ADR 0043). The names each sends are in `crates/adapter-authzen/src/lib.rs` and `docs/architecture/access.md`.
- **Matches a path prefix by whole components**, where its policies grant by path: `src` covers `src/a` and not `srcx/a` (ADR 0021, ADR 0065).
- **Answers each evaluation of an Access Evaluations request on its own**, wherever `CODEHUB_AUTHZEN_EVALUATIONS` is on. It is off by default, and codehub then sends one Access Evaluation per resource (ADR 0041, ADR 0065).
- **Is reachable.** An unreachable or failing decision point fails the request as a server error and allows nothing (ADR 0033).

These are tested or reference implementations, not requirements; any service meeting the conditions above serves (ADR 0065).

| Service | Used as | Where |
|---|---|---|
| Dex | identity provider, device grant and JWT | `compose.yaml`, `dev/dex/config.yaml`, `deploy/helm/tests/dex.yaml` |
| Keycloak | identity provider, introspection and token exchange | `compose.yaml`, `dev/keycloak/codehub-realm.json` |
| Cerbos | reference decision point of the `plain` profile; leave `CODEHUB_AUTHZEN_EVALUATIONS` off, since 0.57.0 answers evaluations sharing a resource id with the first one's decision (ADR 0041) | `compose.yaml`, `dev/cerbos/policies/` |
| garam | identity provider and reference decision point of the `grn` profile; the provider of the deployment under garamsh/aurora#749 (ADR 0065) | `compose.yaml`, `e2e/tests/garam.rs` |

## PostgreSQL

List every host of a cluster in `CODEHUB_POSTGRES_URL` with `target_session_attrs=read-write`, or front the cluster with a proxy and list one; after a failover `/readyz` is 503 until a primary answers, and requests wait up to about 20 seconds. Zero loss of an acknowledged landing needs synchronous replication (`synchronous_standby_names`) on the primary. Failover tooling must clear or reconfigure `synchronous_standby_names` on the promoted node before it takes writes: left as it was, with no standby to acknowledge, every commit waits for ever and every landing hangs. The role codehub connects as needs `pg_signal_backend` for the swap settle to stop a statement still running after a connection failure. The sum of pool sizes now includes the replica pool, the same size as the primary's and opened lazily, against the replica's own `max_connections`; each process also holds one connection for the supervisor.

## Health

Every role that serves (`api`, `runner-api`, `worker` and `all`) answers both probes and `GET /metrics` on its listening address. They are unauthenticated and sit outside `/v1`.

| Probe | Path | Answers |
|---|---|---|
| Liveness | `GET /healthz` | 200 while the process serves requests; depends on nothing. |
| Readiness | `GET /readyz` | 200 where PostgreSQL answers within 2 seconds with a schema at least as new as the binary's latest migration, and the object store answers within 2 seconds; otherwise 503, with a problem detail naming the one that did not. PostgreSQL answers only where the server it uses is a writable primary, `pg_is_in_recovery()` false (ADR 0054), and a process that is stopping answers 503 for its drain notice (ADR 0055). `api`, `runner-api` and `worker` do not migrate, so on a database that `migrate` has not brought forward they stay not ready; a newer schema is accepted, so a rolling upgrade can run the old binary beside the new one. A missing bucket is not detected: the probe asks for an object, and a 404 for it is an answer whether the object or the bucket is missing. |
| Metrics | `GET /metrics` | The Prometheus text format: request, landing gate, outbound call, queue and database pool metrics (ADR 0056). Unauthenticated and outside `/v1`; the queue and outbox gauges come from `worker` and `all` only. |

With the host driver the runner serves no port; with the gaon driver it serves only the result listener, which is not a probe. Either way it has no probe.

## Telemetry

Spans are exported only where the environment names an OTLP endpoint: `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`). `OTEL_EXPORTER_OTLP_PROTOCOL` is `http/protobuf` (the default) or `http/json`; gRPC and TLS are not built in. `OTEL_SERVICE_NAME` names the service (`codehub` by default), and the other `OTEL_*` variables the OpenTelemetry SDK reads apply. A log line names its `trace_id` whether or not spans are exported. The runner reads the same `OTEL_*` variables: with an endpoint it exports a span per job, its execution and each call (service name `codehub-runner` by default), and the host driver removes the OTLP header variables from a job's environment. The runner sends a `traceparent` header with each call to the server, and the server continues the trace of an incoming `traceparent` before authenticating the caller. The queue gauges show the runner label sets of queued work, which tenants choose: at most 16 per kind, the rest as `other`.

## How the runner reaches the server

The runner calls the server's HTTP API under `/v1/runner/` at `CODEHUB_RUNNER_SERVER`, outbound only: the server never connects to a runner. With the roles split, route `/v1/runner/` to `runner-api` and every other path under `/v1` to `api`; `api` answers 404 for the runner's paths and `runner-api` for every other `/v1` path. It presents a bearer token from the issuer the server accepts, and the principal it names must be registered as a runner of the organisation or repository with the labels its jobs need (`docs/architecture/runner.md`, ADR 0034).
