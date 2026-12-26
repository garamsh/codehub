# Deployment

How to run the codehub server and runner images and copy `ch` from its image: what each image holds, what it is configured with, what it needs, and what to probe.

This file is the contract between codehub and whoever declares its deployment. Its two settings tables are compared with `codehub all --help` and `codehub-runner --help` by `crates/codehub/tests/deployment.rs` and `crates/codehub-runner/tests/deployment.rs`, and the Roles column of the server table with each role's own `--help`, so a setting added or removed in code, or moved between roles, fails the tests until this file says so.

## Contents
- Images
- Server roles
- Exporting and importing a repository
- Backing up the repositories
- Collecting unreferenced objects
- The object store's mark
- Kubernetes
- Secret contract
- Server settings
- Runner options
- Removed settings
- Kubernetes executor
- Checking an executor
- The job agent
- What the server needs
- Identity provider and decision point
- PostgreSQL
- Health
- Telemetry
- How the runner reaches the server
  - SPIFFE mTLS

## Images

A tag `vX.Y.Z`, `vX.Y.Z-dev.N` or `vX.Y.Z-rc.N` of this repository publishes the three images below, tagged with the version (the tag without its `v`) and never `latest` (`.github/workflows/release.yml`). N is a positive number with no leading zero. A tag with a suffix makes a GitHub pre-release that is not marked latest; any other tag publishes nothing. Each is built from the repository root with the Dockerfile named below.

| Image | Dockerfile | Entrypoint | Notes |
|---|---|---|---|
| `codehub/server:<version>` | `deploy/server.Dockerfile` | `/usr/local/bin/codehub` | Exposes port 8080. |
| `codehub/runner:<version>` | `deploy/runner.Dockerfile` | `/usr/local/bin/codehub-runner` | Holds `/bin/sh` and coreutils, which the host driver runs a job's command under. |
| `codehub/ch:<version>` | `deploy/ch.Dockerfile` | `/usr/local/bin/ch` | Holds only the statically linked `ch`, for other images to copy (below). |

Another image takes `ch` by the digest the GitHub release names, from the registry of the images:

```dockerfile
COPY --from=<registry>/codehub/ch@sha256:<digest> /usr/local/bin/ch /usr/local/bin/ch
```

`ch` verifies TLS against the certificates of the image it runs in, so that image needs CA certificates, which `codehub/ch` does not hold. All three images are linux/amd64.

The same tag publishes the Helm chart as an OCI artifact, `codehub/charts/codehub:<version>`, in the registry of the images, with the chart's `version` and `appVersion` set to the release version and its digest in the GitHub release. Pull it by that digest: the repository is tag-immutable, so a version is pushed once.

- The server and runner images run as user 10001, not root, and are based on `debian:trixie-slim` with CA certificates. `codehub/ch` is based on `scratch`, with user 10001.
- All three carry `org.opencontainers.image.version` and `org.opencontainers.image.revision` labels.
- No address, URL or secret is set at build time. Every setting comes from the variables below at run.
- The container takes a role first (`api`, `runner-api`, `worker`, `migrate` or `all`), then that role's options, after the entrypoint; with no role it runs `all`.
- A push that fails partway leaves the images pushed before it published, in the order server, runner, `ch`. The repositories are tag-immutable, so a re-run cannot repair it and the repair is the next version.

## Server roles

The server binary runs as one role, named by its first argument (ADR 0052). The roles talk to each other only through PostgreSQL and the object store, so each can be deployed, scaled and restarted on its own.

| Role | Runs |
|---|---|
| `api` | The `/v1` API of users and agents, except `/v1/runner/` and `/v1/job/`. |
| `runner-api` | The `/v1/runner/` API runners call (claim, heartbeat, result, release and held), and the `/v1/job/` API a job's agent calls with its job token. |
| `worker` | The background work: delivering the directory outbox (ADR 0044), queuing the checks a landing left unqueued (ADR 0076), naming the files above 8 MiB that clients register, one at a time (ADR 0126), and backing the repositories up where a destination is set (ADR 0071). |
| `migrate` | Applies the migrations the database has not had, and exits 0. |
| `all` | Migrates, then serves every route and does the background work of `worker`, in one process. |
| `bundle` | `export`, `import` or `backup` of one repository, then exits (below); it is run by an operator, not deployed. |
| `login` | The login module's OpenID Connect provider (ADR 0108) on its own listening address and database connection: discovery, the JWKS, the device authorization and token endpoints, and introspection. It calls no code of the core and reads none of its tables. Until the pages where a person signs in and approves come with step 2 of issue #470, it issues no token: a device authorization stays pending until it expires (issue #470, lead decision of 2026-12-23). |
| `bucket` | `bucket claim`: marks the object store as this installation's, or with `--take-over` takes it over, then exits (below); it is run by an operator, not deployed. |

- With no role, `codehub` runs `all`, so a deployment of one process is unchanged.
- `all` runs the login module too where `--login-issuer` is given, on `--login-listen`, after applying schema `login`'s migrations; the core still verifies its tokens over HTTP, as any issuer's.
- Only `migrate` and `all` change the schema. `migrate` applies schema `login`'s migrations too where `--login-issuer` is given, through the same URL as the core's, whose user then owns both schemas. Run `migrate` once, before `api`, `runner-api` and `worker` of a new version start.
- Each role takes only the options its row in the table below lists, and refuses another with exit code 2. An environment variable of an option a role does not take is ignored.
- `api` and `runner-api` serve the probes below on the listening address, as `worker` does for its own.

## Exporting and importing a repository

`codehub bundle export` writes a repository as a full bundle into an OCI image layout (ADR 0071), and `codehub bundle import` creates a new repository from a bundle in one. Both run once and exit, and reach PostgreSQL and the object store as the roles do, so they take `--postgres-*`, `--s3-*` and `--log-*` settings; neither migrates the database.

```sh
codehub bundle export --organisation acme --repository widgets --to /var/backups/widgets
codehub bundle import --from /var/backups/widgets --organisation acme --repository widgets-restored
```

- `--to` and `--from` take a directory or `s3://bucket/prefix`. An `s3` layout is kept under `bundles/<prefix>` of the bucket, the namespace of bundles beside the object store's `objects/` (ADR 0088). An `s3` layout is reached with `--bundle-s3-endpoint`, `--bundle-s3-region`, `--bundle-s3-access-key` and `--bundle-s3-secret-key` (`CODEHUB_BUNDLE_S3_*`), each defaulting to the object store's setting.
- A layout holds one repository's bundles; exporting another repository into it is refused. `import --bundle <name>` picks one by its name in `index.json`; the newest is the default.
- The organisation must exist and the repository's name must be free. The imported repository has a new id and no grants. An import that fails after creating the repository leaves it hidden, holding its name.
- A bundle is not encrypted; encrypt the destination at rest.
- Memory: an export, an import and a backup hold one layer whole, its entries (under 1 GiB unpacked) together with its compressed blob, so allow 2 GiB beyond the process's own use. An object larger than 1 GiB is a layer of its own and is held whole as well.

## Backing up the repositories

With `--backup-destination` (`CODEHUB_BACKUP_DESTINATION`) set to a directory or `s3://bucket/prefix`, the `worker` and `all` roles back every visible repository up into its own layout, `<destination>/<repository id>/` (ADR 0071). Without it they take no backup.

- A repository is backed up every `--backup-interval-hours`, 24 by default, by one worker at a time under a lease in PostgreSQL; one that fails is tried again within an hour.
- A backup is an increment onto the newest bundle while that bundle's `main` is on the current `main`'s first-parent chain, and full otherwise or after `--backup-increments` increments, 30 by default. A backup with nothing new writes nothing.
- Bundles older than `--backup-retention-days`, 30 by default, are removed, with the blobs no bundle left names once they were written more than a day before: a backup still writing its blobs keeps them. A repository's newest bundle stays while it exists, deleted or not; once it is purged its layout empties as its bundles age out. An export an operator wrote into a layout is never removed.
- A worker that loses its lease, as one stalled past it does, stops before its next write or removal. The index is written only over the one the worker read: a directory destination holds a lock beside it while it compares and writes, and an `s3` destination sends `If-Match` (or `If-None-Match` for a first index) with the tag it read. A store that ignores those headers leaves the moment between the read and the write open to another worker, and so does a directory on a network file system whose locks do not reach every host.
- Each backup records the installation that took it, a value its database keeps from its first migration. A layout holding another installation's backups is neither written nor pruned, and each pass over it fails with that reason.
- An `s3` destination is reached with the object store's settings unless `--bundle-s3-*` name another store, as for an export.
- `codehub bundle backup --organisation acme --repository widgets --backup-destination s3://backups/codehub` backs one repository up now under the same lease; it refuses while a worker is backing it up. It prunes the layout only where `--backup-retention-days` (or its variable) is given, so that a deployment keeping backups longer than 30 days loses none to it.
- To restore, import the layout: `codehub bundle import --from s3://backups/codehub/<repository id> --organisation acme --repository widgets-restored`. An increment holds every layer of its base, so the newest bundle imports alone. A newest bundle missing a layer, or whose manifest or metadata does not decode, is backed up over in full at the next pass. The prune keeps the newest bundle that imports, one whose manifest and metadata decode and whose every layer is there, and prunes nothing from a layout where none does, which it logs. It takes a bundle whose manifest the layout lacks out of the index, since nothing can restore it, and logs it; it keeps one whose manifest or metadata does not decode, as one a later codehub wrote may not, and removes no blob from that layout while it is there, which it also logs.
- An installation rebuilt with a new database, as after the database is lost, is a new installation: give it a new `--backup-destination` and import from the old one. Its repository ids start again, so pointed at the old destination it would find the old layouts under its own ids; it refuses them, and backs those repositories up nowhere until it has a destination of its own. A database restored from its own backup to an earlier point keeps its installation, but give it a new `--backup-destination` too and import from the old one where needed: a repository created after that point is created again under an id the old destination already holds, and the restored installation, which cannot tell the two apart, would add to and prune the other repository's layout.
- `codehub_bundle_backups_total` counts the passes by `outcome`: `full`, `increment`, `unchanged`, `pruned` or `failed`.

## Collecting unreferenced objects

The `worker` and `all` roles delete the objects of a repository that nothing references (ADR 0083), unless `--collection-enabled` is `false`. An abandoned upload, or a file staged in a workspace and changed again before it landed, takes space until then.

- The collection is on by default. Before each sweep it checks that the object store is marked as this installation's (below), and sweeps nothing where it is not, so that two installations given one bucket, as a staging copy pointed at production's, do not delete the objects only the other references (issue #468).

- A repository is swept every `--collection-interval-hours`, 24 by default, by one worker at a time under a lease in PostgreSQL; one whose sweep fails is tried again within an hour.
- A sweep marks each object written more than `--collection-grace-days` ago, 7 by default and at least 2, that nothing references, and deletes a marked object at the first sweep a grace later that still finds it unreferenced.
- What is referenced is what any changeset the log holds names, on a ref or not, what an open workspace stages, the trees of the cache refs and the outputs of the jobs and runs, followed to their files and chunks. Cache refs and outputs are kept however old for now; their removal after the output retention is not built.
- An upload or a request that references a marked object removes the mark first, so the object stays. One that meets an object a sweep has claimed for deletion is answered as missing it, as an object never uploaded is.
- A sweep that cannot read a tree or a chunk list a reference reaches deletes nothing and fails.
- A sweep that stopped between claiming objects and deleting them leaves them claimed, and the next sweep of the repository deletes them. Turning `--collection-enabled` off leaves such objects claimed, and answered as missing, until it is on again; each was unreferenced for at least two graces when it was claimed. To turn the collection off with no claim left: turn it off, then count the claimed marks of each repository (`select repository, count(*) from collection_marks where claimed group by repository`); where any is left, turn it on again until the next sweep of that repository has passed, and count again. The metric cannot tell this, since it has no repository label and a process that dies after claiming counts nothing.
- A database restored to a point older than the grace may name objects a sweep has deleted since. Keep `--collection-grace-days` longer than the database's backups are kept, so that every point a restore can reach is younger than the grace.
- A sweep renews its lease as it reads and checks it anew before each batch of deletions, so a sweep that stalled past its lease deletes nothing more once another worker holds the repository.
- Only `objects/<repository id>/<sha256 hex>` keys are listed and deleted; backups and bundles under `bundles/` are never touched.
- `codehub_collection_sweeps_total` counts the passes by `outcome`: `swept`, `skipped` (a deleted repository, left for its purge), `stopped`, `refused` (the store is not marked as this installation's) or `failed`; `codehub_collection_objects_total` counts the objects `marked`, `deleted`, or `kept` because they were referenced again.

## The object store's mark

The object store holds a mark at `installation/mark.json`: the id of the installation that owns it, the one in the database's `installation` row, the highest repository id that installation had handed out when it last looked, and a stamp, a random value that each check replaces and the database records (issue #468). Before a sweep deletes anything, and at each pass of the purge whether or not anything is due, the `worker` checks the mark: it reads it, records a new stamp in the database as the one it is about to write, writes the mark again with it over the mark it read, and records it as the mark's. A check refuses where:

- the mark names another installation, as where a staging copy with a database of its own is given production's bucket;
- the mark holds a stamp the database does not record, as where the database was restored to an earlier point, or a copy of the database, which keeps the installation's id, is given the same bucket and checked it since;
- the database's highest repository id is below the mark's, as where the database was restored to an earlier point, so a new repository would be numbered as one whose objects the store still holds;
- the mark cannot be read or does not decode;
- there is no mark and the store holds objects, as in a bucket from before the mark, or one the mark was deleted from.

A refused sweep or purge deletes and claims nothing, is logged, counted in `codehub_object_store_refusals_total` by `reason` (`another_installation`, `stamp`, `database_behind`, `unreadable_mark`, `unmarked` or `unavailable`), and tried again later. A refusal for a stamp or a highest id stays until an operator takes the store over: new repositories do not lift it. Alert on `reason="stamp"`: where production is left refused while a copy of its database checks the same bucket, the copy's checks pass, and once the grace has passed its collection may delete objects production wrote since, which the copy's database does not know. The `api`, `worker` and `all` roles mark the store as they start where it holds nothing at all, whatever `--collection-enabled` says, so a new installation's first objects land in a marked store; where the store does not answer, they start anyway and ask again every 30 seconds. Checks of one installation wait for one another: each holds a lock on one connection of its pool while it writes on another, so `--postgres-pool-size` is 2 or more, and a process given 1 refuses to start. The database records a stamp as about to be written only where it still holds the one the check read, and the mark is written with a conditional PUT, so two workers checking at once leave one mark; the store must support `If-None-Match` and `If-Match` on PUT, as S3 does. A check cut short between its writes, its write of the mark failing or timing out, leaves the stamp it was about to write in the database, and the next check writes that same stamp again rather than a new one; so a write that reaches the store late holds the stamp the database records, and the next check passes.

- **An existing bucket** holds objects and no mark, so after the upgrade the collection and the purge refuse it until an operator runs `codehub bucket claim` with the database's and the object store's settings (`--postgres-url` and the `--s3-*` options of the `bundle` role). It marks a store with no mark as this installation's whatever it holds, and otherwise checks the mark as a sweep would, and refuses as a sweep would. Claim a bucket only where it holds this installation's objects alone.
- **Restoring the database to an earlier point**: stop the `worker` and every other installation using the bucket, restore the database, and run `codehub bucket claim --take-over`, which numbers the next repositories past the mark's highest id and writes the mark again with a new stamp. Only then check the tombstones, with the `worker` still stopped: a repository undeleted after that point is deleted again in the restored database, and the purge would remove it once its retention passes, so undelete it (`ch repo undelete <org>/<repo>`, or `ch org undelete <org>`); a repository deleted after that point shows again, and may miss the objects its purge removed. Undeleting first would leave a repository created before the take-over to take an id whose objects the store still holds. Then start the `worker`. Until the take-over the store is refused as `stamp` or `database_behind`.
- **A copy of the database**, as for staging, keeps the installation's id: give it a bucket of its own, and change its bucket before it starts, since just after the copy is made it records the same stamp as production and its first check would pass. Given the same bucket by mistake, whichever of the two checks first may delete, and the other is refused as `stamp` and stops. Stop the copy, then run `codehub bucket claim --take-over` against production's database. `--take-over` takes nothing from another installation, nor a mark that cannot be read.
- **A new database for an old bucket** is a new installation, which the mark refuses as `another_installation`. Give it a bucket of its own and import its repositories from their bundles.

## Kubernetes

`deploy/helm/codehub` deploys the `api`, `runner-api` and `worker` roles as Deployments, runs `codehub migrate` as a pre-install and pre-upgrade Job on a direct PostgreSQL URL (`postgres.migrateUrlSecret`), and installs neither PostgreSQL nor the object store. Every credential is an existing Secret named by `name` and `key`. Behind a transaction-mode pooler set `postgres.statementCache` to 1 or more and run the pooler with `max_prepared_statements` above 0 and `ignore_startup_parameters` holding `options` (ADR 0054). `terminationGracePeriodSeconds` must exceed `CODEHUB_SHUTDOWN_DEADLINE_SECONDS`, or the chart fails to render. `/metrics` is scraped by pod annotation. A restore must take the database to a point no later than the copy of the objects, the base backup's consistency point or a target time at or before the object copy: replaying all archived WAL past the object copy leaves landings that refer to missing objects (ADR 0057). `make helm-check` checks the chart; `make kind-faults` runs the fault runs, which `make ci` does not; they need docker, kind, kubectl, helm, crane and the AWS CLI, and public DNS for the registry's token realm (ADR 0057).

### Routing

The chart renders an `Ingress` (`ingress.enabled`), a Gateway API `HTTPRoute` (`httpRoute.enabled`), both, or neither where the cluster routes by its own means. Each is off by default, and enabling both renders both.

- **Choose `ingress`** where the cluster's entry is an ingress controller, and `httpRoute` where it is a Gateway (ADR 0058). Enable both only while moving from one to the other, on different hosts.
- **Both split the same way:** `/v1/runner/` and `/v1/job/` go to `runner-api`, the rest of `/v1/` and the exact path `/.well-known/jwks.json` (the public keys garam verifies codehub's assertions with, ADR 0068) to `api`, and, where `jobToken.issuer` turns check jobs' identity tokens on, the exact paths `/.well-known/job-jwks.json` and `/.well-known/openid-configuration` to `api` too (ADR 0122); nothing else is routed, so `/healthz`, `/readyz` and `/metrics` stay inside the cluster (ADR 0060). The `HTTPRoute` takes `parentRefs` verbatim and `hostnames` from `httpRoute`.
- **The registry** has its own host, so its route has its own switch: `registry.httpRoute.{enabled,hostnames}` renders an `HTTPRoute` that sends `/v2/` to the registry, on the same `httpRoute.parentRefs`. The registry has no `Ingress`.
- **The 64 MiB body limit** (ADR 0055) is the cluster's to set on whichever route is used, and the chart sets it on neither: for ingress-nginx an annotation (`nginx.ingress.kubernetes.io/proxy-body-size: 64m`, set in `ingress.annotations`); for Envoy Gateway a `ClientTrafficPolicy` or `BackendTrafficPolicy` on the Gateway or the route. Where it is lower, a runner's result or an upload list is refused before the server sees it.

### The registry

Where `registry.enabled` the chart runs zot (ADR 0097) in the bucket of `s3`, under `oci/`, with the credentials given there; it keeps nothing of its own. It takes OCI and Docker schema2 manifests and manifest lists.

- **An upgrade from the registry before zot starts empty.** The old registry's images are not moved: push again the images still needed. The old values `registry.storage`, `registry.httpSecret` and `registry.replicas` make the chart refuse to render, so that none is passed over in silence; remove them.

- **One pod.** zot rewrites a name's index whole on each push and deletion, so the Deployment runs one pod and replaces it whole (`Recreate`): pushes and pulls wait while it restarts.
- **Collection runs online** every `registry.gc.interval` and takes what no manifest holds of what is older than `registry.gc.delay`, an hour each by default. Nothing is made read-only.
- **A manifest with no tag is collected**, unless an index lists it. An image pulled by its digest alone must keep a tag, or it goes at a collection.
- **Deleting an image** takes `image_push`: `crane delete <registry>/<org>/<repo>/<name>@<digest>` removes the manifest. The next collection reclaims the bytes.
- **A purged repository's blobs** stay readable by digest under its names until the next collection, about two hours at the default `gc` values; its manifests, by tag or by digest, are gone at once.
- **A key rotation is one switch.** The chart's roles sign the registry's tokens with `registry.keySecret` alone, since the pinned zot cannot take a Transit key (`--registry-signer`, issue #579). zot trusts one key, so replace `registry.keySecret`'s PEM and JWKS together and restart the registry and the roles that sign (`api`, `worker`); a token signed with the old key fails until its client asks for another.

### The npm registries

Where `npm.publicUrl` is given, the chart sets `CODEHUB_PUBLIC_URL`, `CODEHUB_NPM_PUBLISH_LIMIT` (from `npm.publishLimit`, 64 MiB by default) and `CODEHUB_NPM_PUBLISH_CONCURRENCY` (from `npm.publishConcurrency`, 2 by default), which the roles that serve the user API read, and each organisation's npm registry answers at `<publicUrl>/v1/npm/<org>/` (ADR 0109, `docs/architecture/registry.md`). Its tarballs go under `npm/` of the bucket of `s3`, and its rows in the deployment's database; it needs nothing else. With `npm.publicUrl` empty, the default, `/v1/npm/` answers 404.

- **Each `api` process reads `npm.publishConcurrency` publications at once, one for each principal.** One more is answered 503, and a principal's second 429, both with `Retry-After: 5` and before the body is read, and npm retries them. A caller with `image_push` on no repository of the organisation is answered 403 before the body is read, the same whatever the package's name. Finding that out asks the decision point about the organisation's repositories, 32 at a time, until one allows; with `authzen` and no evaluations request it is one evaluation for each repository.
- **A publication's memory is at most twice `npm.publishLimit`.** The body is read into one buffer, only the fields the registry uses are taken from it, and besides it are held either the tarball decoded from it, three quarters of its size, or, from a body written to take memory, one long string unescaped while it is skipped. The version's manifest is at most 1 MiB and is the one part parsed as JSON values. So the defaults hold at most 2 × 2 × 64 MiB = 256 MiB for publications, half of `api`'s 512 Mi limit. Raise `npm.publishLimit` or `npm.publishConcurrency` only with `api.resources.limits.memory`, keeping `publishConcurrency × 2 × publishLimit` at about half of it.
- **A publication is read and stored within the request timeout** (`CODEHUB_REQUEST_TIMEOUT_SECONDS`, 60 by default), so a large one over a slow link can fail with 503; 64 MiB needs about 9 Mbit/s.
- **`npm.publicUrl` is the URL clients use**, with its scheme and no path: a package's `repository` field must name `<publicUrl>/<org>/<repo>`, and the packument hands out tarball URLs under it. Change it and the packages already published keep the old host in their `repository` field, so their next version is refused until that field is changed.
- **The route's body limit is the cluster's too.** The server takes a publication up to `npm.publishLimit`; an ingress in front of it needs a limit at least as large on `/v1/npm/`.
- **A client logs in with a codehub access token**: `npm config set //<host>/v1/npm/<org>/:_authToken <token>` and `@<org>:registry=<publicUrl>/v1/npm/<org>/`. `image_pull` installs and `image_push` publishes, on the package's repository.

## Secret contract

Every Secret the chart reads, by value path. A Secret is never a value: it exists in the release's namespace before the install, and the chart reads it by `name` and key. The default key is the value's own `key` (`pemKey` and `jwksKey` for the registry's); a Secret of another key is named by setting it.

| Value path | Default key | Holds | Format | Roles that read it | Required |
|---|---|---|---|---|---|
| `postgres.urlSecret` | `url` | The URL of the writable primary the roles connect to, a transaction-mode pooler's where one is used (ADR 0054). | PostgreSQL URL | `api`, `runner-api`, `worker`; `migrate` where `postgres.migrateUrlSecret` names none | yes |
| `postgres.migrateUrlSecret` | `url` | A direct URL of the primary, which holds the advisory lock the migrations take. | PostgreSQL URL | `migrate` | no; `postgres.urlSecret` where it names none |
| `postgres.readUrlSecret` | `url` | The URL of a read replica. | PostgreSQL URL | `api`, `runner-api` | no; reads go to the primary where it names none |
| `s3.secretKeySecret` | `secret-key` | The object store's secret key. | string | `api`, `runner-api`, `worker`; the registry | yes |
| `registry.keySecret` (`pemKey`) | `signing.pem` | The key the registry's tokens are signed with. | PEM PKCS#8, ES256 (P-256) | `api`, `worker` | where `registry.enabled` |
| `registry.keySecret` (`jwksKey`) | `jwks.json` | The JWKS of that key's public half, whose `kid` is `registry.keyId`. | JSON (RFC 7517) | registry | where `registry.enabled`; the same Secret as `pemKey` |
| `authzen.keySecret` | `key.pem` | The private key that signs the `private-key-jwt` assertions (ADR 0042); mounted at `/etc/codehub/authzen/key.pem`, named by `CODEHUB_AUTHZEN_KEY_FILE`. | PEM PKCS#8, RSA or P-256 | `api`, `runner-api`, `worker` | where `CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION` is `private-key-jwt`; nothing is mounted where it names none |
| `jobToken.keySecret` | `key.pem` | The private key that signs check jobs' identity tokens (ADR 0122), a key of its own; mounted at `/etc/codehub/job-token/key.pem` with mode 0400 and the pod's `fsGroup`, so that only the server's user reads it, and named by `CODEHUB_JOB_TOKEN_KEY_FILE`. | PEM PKCS#8, RSA or P-256 | `api`, `runner-api` | where `jobToken.issuer` is given and `jobToken.signer` is `file`; refused where the signer is `transit` or no issuer is given |
| `transit.caSecret` | `ca.crt` | The certificate authorities OpenBao's certificate must chain to (ADR 0068); mounted at `/etc/codehub/transit-ca/ca.crt`, named by `CODEHUB_TRANSIT_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` where `authzen.signer` is `transit`; `api` and `runner-api` where only `jobToken.signer` is | no; read only where a signer is `transit`, and OpenBao is trusted through the system roots where it names none |
| `authzen.tokenCaSecret` | `ca.crt` | The certificate authorities the token endpoint's certificate must chain to, in place of the system roots (ADR 0059); mounted at `/etc/codehub/authzen-token-ca/ca.crt`, named by `CODEHUB_AUTHZEN_TOKEN_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` | no; the token endpoint is trusted through the system roots where it names none |
| `authzen.caSecret` | `ca.crt` | The certificate authorities the decision point's and garam's policy service's certificates must chain to, in place of the system roots (ADR 0059); mounted at `/etc/codehub/authzen-ca/ca.crt`, named by `CODEHUB_AUTHZEN_CA_FILE`. | PEM, one or several certificates | `api`, `runner-api`, `worker` | no; the policy service is trusted through the system roots where it names none |
| `secretEnv[]` | the entry's `key` | Any secret setting of the server, such as `CODEHUB_INTROSPECTION_CLIENT_SECRET`, as the variable the entry names. | string | api, runner-api, worker | no |
| `imagePullSecrets[]` | by `name` | The credentials for pulling the images. | `kubernetes.io/dockerconfigjson` | every pod and the `migrate` Job | no |

- **Names on the cluster that runs codehub for garam** (garamsh/discussions#6, discussioncomment-19779859, agreed 2026-11-21): namespace `codehub`, release `codehub`.
  - `codehub-db-runtime`, `codehub-db-migrate` and `codehub-db-read`, key `url`, for the three PostgreSQL values: the pooler, `-rw` directly, and `-ro`.
  - `codehub-s3`, key `secret-key`, for `s3.secretKeySecret`, which the registry stores with too; its identity is scoped to the bucket `codehub`.
  - `codehub-registry-signing`, keys `key.pem` and `jwks.json`, so `registry.keySecret.pemKey` is `key.pem`.
  - `codehub-authzen-key`, key `key.pem`: RSA PKCS#8, which garam accepts (garamsh/discussions#6, discussioncomment-19779853 says RSA only, at most two keys per service, `kid` the RFC 7638 thumbprint; from garam#2085 the keys are the deployment's, under the `codehub` app). Its public JWK goes to garam; set `CODEHUB_AUTHZEN_KEY_ID` to the thumbprint. With `authzen.signer: transit` this Secret is not used: the key is aurora's Transit key `codehub-authzen` (mount `transit`, Kubernetes auth role `codehub-transit` bound to the ServiceAccount `codehub-api`), and garam reads its public keys from `/.well-known/jwks.json` (ADR 0068).
  - `garam-policy-ca`, key `ca.crt`, for `authzen.caSecret`: the CA of garam's policy service, which serves the decision point and the directory changes. `garam-server-root`, key `ca.crt`, for `authzen.tokenCaSecret`: the root CA of garam's token endpoint. Both are in namespace `codehub`, and each holds one or several certificates (discussioncomment-19779859, 2026-11-21).
  - `registry-garam-pull`, in `imagePullSecrets`: a `kubernetes.io/dockerconfigjson` for `registry.garam.sh`, which holds the images (ADR 0110).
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
| `--postgres-pool-size` | `CODEHUB_POSTGRES_POOL_SIZE` | no | api, runner-api, worker, migrate, all | Connections each server process holds, 2 or more; the sum over processes stays below PostgreSQL's `max_connections` (ADR 0037). |
| `--postgres-acquire-timeout` | `CODEHUB_POSTGRES_ACQUIRE_TIMEOUT` | no | api, runner-api, worker, migrate, all | Seconds taking a connection from the pool waits before the request fails; 1 to 3600, default 5. |
| `--postgres-statement-timeout` | `CODEHUB_POSTGRES_STATEMENT_TIMEOUT` | no | api, runner-api, worker, migrate, all | Seconds one statement may run before PostgreSQL cancels it; 0 sets no limit, default 30. Sent as a startup option; behind PgBouncer set `ignore_startup_parameters=options` and set it on the role. Needs no privilege. |
| `--postgres-statement-cache` | `CODEHUB_POSTGRES_STATEMENT_CACHE` | no | api, runner-api, worker, migrate, all | Prepared statements kept per connection, default 100. Behind a transaction-mode pooler it must be 1 or more and the pooler must track prepared statements (PgBouncer 1.21 or later, `max_prepared_statements` above it). 0 sends every statement unnamed, for a direct connection or a session-mode pooler; it fails behind a transaction pooler (ADR 0054). |
| `--postgres-read-url` | `CODEHUB_POSTGRES_READ_URL` | yes | api, runner-api, all | A read replica; serves only immutable address-keyed reads, a miss is read from the primary. Unset serves every read from the primary. |
| `--postgres-migrate-url` | `CODEHUB_POSTGRES_MIGRATE_URL` | yes | migrate, all | The URL migrations use, a direct connection to the primary where the main URL is a pooler (migrations take a session advisory lock). Unset uses `--postgres-url`. |
| `--landing-attempts` | `CODEHUB_LANDING_ATTEMPTS` | no | api, runner-api, worker, all | How often a landing is tried while `main` moves under it (ADR 0036). |
| `--owed-checks-grace-seconds` | `CODEHUB_OWED_CHECKS_GRACE_SECONDS` | no | worker, all | Seconds, 0 to 3600, default 60, a landing has to queue its checks itself before they are queued in the background (ADR 0076). |
| `--deletion-retention-seconds` | `CODEHUB_DELETION_RETENTION_SECONDS` | no | api, worker, all | Seconds a deleted organisation or repository can be undeleted before its purge is due, default 604800 (7 days); a purge is never due sooner than 300 seconds after the deletion (ADR 0072). |
| `--log-format` | `CODEHUB_LOG_FORMAT` | no | api, runner-api, worker, migrate, all, login | How a log line is written on standard output: `json` (one object per line, the default) or `text` (ADR 0056). |
| `--log-filter` | `CODEHUB_LOG` | no | api, runner-api, worker, migrate, all, login | Which log lines are kept: a level (`info` by default), or `target=level` directives separated by commas; it does not filter the exported spans (ADR 0056). |
| `--backlog-interval` | `CODEHUB_BACKLOG_INTERVAL` | no | worker, all | Seconds, 1 to 120, between reads of the queue depth and age, each runner pool's queued and held jobs (ADR 0080) and the directory outbox size, 15 by default (ADR 0056). |
| `--rate-limit-per-second` | `CODEHUB_RATE_LIMIT_PER_SECOND` | no | api, runner-api, all | Requests a second each caller of the user API may make (default 100), counted over what `--rate-limit-scope` names; runner routes are not limited (ADR 0055). |
| `--rate-limit-burst` | `CODEHUB_RATE_LIMIT_BURST` | no | api, runner-api, all | Requests a caller may make at once before the rate applies (default 200). |
| `--rate-limit-scope` | `CODEHUB_RATE_LIMIT_SCOPE` | no | api, runner-api, all | `process` (default): each process keeps its own limit. `replicas`: every process sharing the database keeps one limit between them, and limits by itself while the database does not answer (ADR 0063). |
| `--accept-rate-per-second` | `CODEHUB_ACCEPT_RATE_PER_SECOND` | no | api, runner-api, all | Acceptances of uploads a second each principal may ask for in one repository, and each job for itself (default 20; ADR 0113). Each process keeps its own count, so with several servers a caller may ask for that many from each. |
| `--accept-rate-burst` | `CODEHUB_ACCEPT_RATE_BURST` | no | api, runner-api, all | Acceptances a principal may ask for at once in one repository, or a job for itself, before the rate applies (default 100). |
| `--max-body-size` | `CODEHUB_MAX_BODY_SIZE` | no | api, runner-api, all | The largest request body in bytes, default 1048576; larger is answered 413. |
| `--request-timeout-seconds` | `CODEHUB_REQUEST_TIMEOUT_SECONDS` | no | api, runner-api, all | Seconds a request may take before 503, default 60, 1 to 3600; the claim and the landing are exempt. |
| `--max-in-flight` | `CODEHUB_MAX_IN_FLIGHT` | no | api, runner-api, all | Requests served at once by a process, default 512; one more is answered 503 with `Retry-After`. |
| `--file-registration-concurrency` | `CODEHUB_FILE_REGISTRATION_CONCURRENCY` | no | api, runner-api, all | Registrations of files above 8 MiB whose bodies a process reads at once, default 2; one more is answered 503 with `Retry-After` before its body is read. Each body may be as large as the chunks of a file of `--max-file-size` take, about 16 MiB for 64 GiB (ADR 0126). |
| `--identity-timeout-seconds` | `CODEHUB_IDENTITY_TIMEOUT_SECONDS` | no | api, runner-api, all | Seconds a request to the identity provider may take, default 10, 1 to 3600. |
| `--s3-connect-timeout-seconds` | `CODEHUB_S3_CONNECT_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds connecting to the object store may take, default 3, 1 to 3600. |
| `--s3-timeout-seconds` | `CODEHUB_S3_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds a request to the object store waits for its response to start and then for each next byte, default 10, 1 to 3600; a transfer as a whole has no bound. |
| `--authzen-timeout-seconds` | `CODEHUB_AUTHZEN_TIMEOUT_SECONDS` | no | api, runner-api, worker, all | Seconds a request to the decision point, garam or the token endpoint may take, default 10, 1 to 14 (four of them, one entry's delivery, stay inside the relay's lease of 60 s). |
| `--shutdown-deadline-seconds` | `CODEHUB_SHUTDOWN_DEADLINE_SECONDS` | no | api, runner-api, worker, all | Seconds a stopping process lets requests in flight finish, default 25, 1 to 3600; then it drops them. Keep it under the pod's grace period. |
| `--runner-claim-hold` | `CODEHUB_RUNNER_CLAIM_HOLD` | no | runner-api, all | Seconds a runner's claim waits for a job. |
| `--runner-heartbeat-interval` | `CODEHUB_RUNNER_HEARTBEAT_INTERVAL` | no | runner-api, all | Seconds between the heartbeats runners are told to send. |
| `--runner-lease` | `CODEHUB_RUNNER_LEASE` | no | runner-api, all | Seconds a claim or heartbeat holds a job; it must exceed the heartbeat interval or the server refuses to start. |
| `--runner-mtls-listen` | `CODEHUB_RUNNER_MTLS_LISTEN` | no | runner-api, all | The address of the runner API's SPIFFE mTLS listener, as `0.0.0.0:8443`; none by default. It answers only `/v1/runner/`, to a runner presenting an X.509-SVID of the trust domain that was registered by its SPIFFE ID ([runner](#spiffe-mtls)). It needs the trust domain and the three SVID files below. |
| `--runner-mtls-only` | `CODEHUB_RUNNER_MTLS_ONLY` | no | runner-api, all | Refuses a runner's bearer token on the HTTP listener with 401, so that runners call over the mTLS listener alone; off by default. The job API still takes job tokens there. Needs `--runner-mtls-listen`. |
| `--spiffe-trust-domain` | `CODEHUB_SPIFFE_TRUST_DOMAIN` | no | runner-api, all | The SPIFFE trust domain whose runners the mTLS listener takes, as `example.org`. |
| `--spiffe-certificate` | `CODEHUB_SPIFFE_CERTIFICATE` | no | runner-api, worker, all | The file holding this process's X.509-SVID, PEM, leaf first. Read again every 10 seconds; a change applies to new connections, and files that cannot be used leave the SVID read before in use. |
| `--spiffe-key` | `CODEHUB_SPIFFE_KEY` | no | runner-api, worker, all | The file holding the SVID's private key, PEM; read again with the certificate. |
| `--spiffe-bundle` | `CODEHUB_SPIFFE_BUNDLE` | no | runner-api, worker, all | The file holding the trust domain's CA certificates, PEM, which a runner's SVID, and zot's where `--registry-spiffe-id` is given, must chain to; read again with the certificate. |
| `--runner-spiffe-orgs` | `CODEHUB_RUNNER_SPIFFE_ORGS` | no | api, all | The SPIFFE IDs each organisation may register a runner by, as `<SPIFFE ID or prefix ending in '/'>=<organisation>` entries separated by commas: `spiffe://example.org/ns/ci/=acme` grants acme every ID below `ns/ci/`, not `ns/ci-other/`, and an entry without the trailing `/` grants exactly that ID. A prefix holds the trust domain, and an ID may be granted to several organisations by an entry for each. Empty by default, which refuses every registration by a SPIFFE ID ([runner](#spiffe-mtls)). |
| `--s3-endpoint` | `CODEHUB_S3_ENDPOINT` | no | api, runner-api, worker, all | The URL of the S3-compatible object store. |
| `--s3-public-endpoint` | `CODEHUB_S3_PUBLIC_ENDPOINT` | no | api, all | The URL of the object store as clients of the user API reach it, such as `ch` outside the cluster; `https`, or `http` for a loopback host only. Where given, the upload and download grants the user API answers are signed for it from the start, since SigV4 signs the host; the job API's grants and the server's own requests stay at `--s3-endpoint`. Unset, every grant is signed for `--s3-endpoint`. The bucket, region, keys and path style are the same at both. |
| `--s3-region` | `CODEHUB_S3_REGION` | no | api, runner-api, worker, all | The object store's region. |
| `--s3-bucket` | `CODEHUB_S3_BUCKET` | no | api, runner-api, worker, all | The bucket holding the objects. |
| `--s3-access-key` | `CODEHUB_S3_ACCESS_KEY` | no | api, runner-api, worker, all | The access key. |
| `--s3-secret-key` | `CODEHUB_S3_SECRET_KEY` | yes | api, runner-api, worker, all | The secret key. |
| `--max-object-size` | `CODEHUB_MAX_OBJECT_SIZE` | no | api, runner-api, worker, all | The largest upload, in bytes. |
| `--max-file-size` | `CODEHUB_MAX_FILE_SIZE` | no | api, runner-api, worker, all | The largest file, chunked or not, in bytes; 64 GiB by default. |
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
| `--authzen-evaluations` | `CODEHUB_AUTHZEN_EVALUATIONS` | no | api, runner-api, all | Send Access Evaluations where the decision point offers them (ADR 0041). |
| `--authzen-profile` | `CODEHUB_AUTHZEN_PROFILE` | no | api, runner-api, worker, all | The names the adapter sends: `plain` (default) or `grn`, garam's. `grn` needs `authzen` (ADR 0043). |
| `--authzen-client-authentication` | `CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION` | no | api, runner-api, worker, all | `private-key-jwt` (default and the only value), one client and token per organisation (ADR 0042); see [Removed settings](#removed-settings). |
| `--authzen-key-file` | `CODEHUB_AUTHZEN_KEY_FILE` | no | api, runner-api, worker, all | The path of the PEM PKCS#8 RSA or P-256 private key that signs the assertions; required with `--authzen-signer file`. The key is read from the file, never from a setting. |
| `--authzen-token-ca-file` | `CODEHUB_AUTHZEN_TOKEN_CA_FILE` | no | api, runner-api, worker, all | The path of a PEM file of one or several certificates; where set, the token endpoint's certificate must chain to one of them and the system roots are not trusted for it. A missing file, or one with no certificate, stops the server at start. Read at start (ADR 0059). |
| `--authzen-ca-file` | `CODEHUB_AUTHZEN_CA_FILE` | no | api, runner-api, worker, all | The path of a PEM file of one or several certificates; where set, the decision point's and garam's policy service's certificates must chain to one of them and the system roots are not trusted for them. A missing file, or one with no certificate, stops the server at start. Read at start (ADR 0059). |
| `--authzen-signer` | `CODEHUB_AUTHZEN_SIGNER` | no | api, runner-api, worker, all | What signs the assertions (ADR 0068): `file` (default), the key of `CODEHUB_AUTHZEN_KEY_FILE`, or `transit`, the OpenBao Transit key `CODEHUB_AUTHZEN_TRANSIT_KEY`, which needs `private-key-jwt` and refuses a key file or a key id. |
| `--authzen-transit-key` | `CODEHUB_AUTHZEN_TRANSIT_KEY` | no | api, runner-api, worker, all | The Transit key that signs the assertions, such as `codehub-authzen`; required with `transit`. |
| `--transit-addr` | `CODEHUB_TRANSIT_ADDR` | no | api, runner-api, worker, all | OpenBao's base URL; required where a signer is `transit`. The signers share these settings, so each names a Transit key of its own: where two of `CODEHUB_AUTHZEN_TRANSIT_KEY`, `CODEHUB_REGISTRY_TRANSIT_KEY` and `CODEHUB_JOB_TOKEN_TRANSIT_KEY` whose signers are `transit` name the same key, the server stops at start naming both. |
| `--transit-mount` | `CODEHUB_TRANSIT_MOUNT` | no | api, runner-api, worker, all | The path the Transit engine is mounted at, default `transit`. |
| `--transit-auth-path` | `CODEHUB_TRANSIT_AUTH_PATH` | no | api, runner-api, worker, all | The path OpenBao's Kubernetes auth is mounted at, default `kubernetes`. |
| `--transit-role` | `CODEHUB_TRANSIT_ROLE` | no | api, runner-api, worker, all | The Kubernetes auth role to log in as; required where a signer is `transit`. |
| `--transit-token-file` | `CODEHUB_TRANSIT_TOKEN_FILE` | no | api, runner-api, worker, all | The ServiceAccount token logged in with, read again at each login; default `/var/run/secrets/kubernetes.io/serviceaccount/token`. |
| `--transit-ca-file` | `CODEHUB_TRANSIT_CA_FILE` | no | api, runner-api, worker, all | The PEM file of the CAs OpenBao's certificate must chain to, in place of the system roots. |
| `--secrets-sealer` | `CODEHUB_SECRETS_SEALER` | no | api, runner-api, all | What seals the repositories' job secrets at rest (ADR 0111): `none` (default), which turns job secrets off, `file`, the key of `CODEHUB_SECRETS_KEY_FILE`, or `transit`, the OpenBao Transit key `CODEHUB_SECRETS_TRANSIT_KEY` under the Transit settings above. Every role that serves sets the same sealer, since `api` seals and `runner-api` opens. |
| `--secrets-key-file` | `CODEHUB_SECRETS_KEY_FILE` | no | api, runner-api, all | The file holding the standard base64 form of a 256-bit key (`openssl rand -base64 32`); required with `--secrets-sealer file`, refused with any other. |
| `--secrets-transit-key` | `CODEHUB_SECRETS_TRANSIT_KEY` | no | api, runner-api, all | The Transit key, of type `aes256-gcm96`, that seals job secrets with `--secrets-sealer transit`; default `codehub-secrets`. The Kubernetes auth role needs `update` on `<mount>/encrypt/<key>` and `<mount>/decrypt/<key>`. |
| `--job-token-issuer` | `CODEHUB_JOB_TOKEN_ISSUER` | no | api, runner-api, all | The `iss` of check jobs' identity tokens (ADR 0094, ADR 0122): the server's URL as an outside party reaches it, `http` or `https` with a host and nothing after it. Given, `runner-api` issues them at `GET /v1/job/{id}/identity-token` and `api` serves `/.well-known/job-jwks.json` and `/.well-known/openid-configuration`; absent, all three answer 404, and an audience or a key file is refused. The server stops at start where it is the issuer of the tokens it accepts (`CODEHUB_OIDC_ISSUER` or `CODEHUB_INTROSPECTION_ISSUER`). Give `api` and `runner-api` the same job token settings. |
| `--job-token-audience` | `CODEHUB_JOB_TOKEN_AUDIENCE` | no | api, runner-api, all | The `aud` of every identity token, such as the audience the cloud that exchanges them expects; required with `CODEHUB_JOB_TOKEN_ISSUER`. A token's `sub` is `repo:<org>/<repo>@<repository_id>:ref:main:check:<check>`, the repository's identifier as creating it answered and `ch repo show <org>/<repo>` prints. A cloud's trust condition compares the whole `sub` exactly and leaves no part of it to a `*`: a folder's name may hold `:`, so a pattern would match a check of another folder named to fit it. A check's command reads its token from the file the job agent names to it, which the agent writes again before the token expires, so the command reads the file each time it exchanges the token (`docs/architecture/access.md`). |
| `--job-token-lifetime-seconds` | `CODEHUB_JOB_TOKEN_LIFETIME_SECONDS` | no | api, runner-api, all | How long an identity token is valid from its issue, 60 to 3600 seconds; default 300. |
| `--job-token-signer` | `CODEHUB_JOB_TOKEN_SIGNER` | no | api, runner-api, all | What signs identity tokens: `file` (default), the key of `CODEHUB_JOB_TOKEN_KEY_FILE`, or `transit`, the OpenBao Transit key `CODEHUB_JOB_TOKEN_TRANSIT_KEY` under the Transit settings above. A key of its own: the server stops at start where the key file holds the key of `CODEHUB_AUTHZEN_KEY_FILE` or `CODEHUB_REGISTRY_KEY_FILE`, or the Transit key is another signer's (`--transit-addr`). |
| `--job-token-key-file` | `CODEHUB_JOB_TOKEN_KEY_FILE` | no | api, runner-api, all | The PEM PKCS#8 private key, RSA or P-256, that signs identity tokens; required with `--job-token-signer file`, refused with `transit`. Its `kid` is its RFC 7638 thumbprint. |
| `--job-token-transit-key` | `CODEHUB_JOB_TOKEN_TRANSIT_KEY` | no | api, runner-api, all | The Transit key, of type `rsa-2048` or `ecdsa-p256`, that signs identity tokens with `--job-token-signer transit`; default `codehub-job`. The newest two versions are published, and a new version signs only once it has been published for the keys' cache life (ADR 0068). The Kubernetes auth role needs `update` on `<mount>/sign/<key>` and `read` on `<mount>/keys/<key>`. |
| `--authzen-key-id` | `CODEHUB_AUTHZEN_KEY_ID` | no | api, runner-api, worker, all | The `kid` header of the assertions, such as the key's RFC 7638 thumbprint; optional. |
| `--authzen-issuer` | `CODEHUB_AUTHZEN_ISSUER` | no | api, runner-api, worker, all | The issuer identifier of the token endpoint's authorization server, the assertions' `aud`; required with `private-key-jwt`. |
| `--authzen-audience` | `CODEHUB_AUTHZEN_AUDIENCE` | no | api, runner-api, worker, all | Sent as the token request's `audience` parameter where given. |
| `--directory-changes` | `CODEHUB_DIRECTORY_CHANGES` | no | api, worker, all | Where repository and organisation changes go: `none` (default) or `garam`, garam's `ApplyEntityChanges` with the organisation's token. `garam` needs `CODEHUB_AUTHZEN_PROFILE=grn`, or the server refuses to start (ADR 0044). `none` accepts and discards every entry the outbox holds, so enable `garam` before creating any repository garam must know: one created under `none` is never sent later. |
| `--directory-garam-url` | `CODEHUB_DIRECTORY_GARAM_URL` | no | api, worker, all | The base URL of garam's policy service, which the entity changes are sent to; required with `garam`. |
| `--workspace-idle-days` | `CODEHUB_WORKSPACE_IDLE_DAYS` | no | api, worker, all | Days, at most 36500, a workspace may go with nothing recorded into it before it is closed without landing, 30 by default; `0` never closes one. `worker` and `all` close them; `api` answers when a workspace expires, so give `api` and `worker` the same value (ADR 0075). |
| `--directory-delivery-wait` | `CODEHUB_DIRECTORY_DELIVERY_WAIT` | no | api, all | Seconds, at most 3600, creating a repository waits for its change to reach the receiver, 2 by default; the creation is answered either way, and an undelivered change is retried. |
| `--registry-issuer` | `CODEHUB_REGISTRY_ISSUER` | no | api, worker, all | The `iss` of the tokens the registry's token endpoint issues, which zot's `http.auth.bearer.issuer` names. The endpoint is on where the issuer, the service, the key file or key id, or `--registry-signer transit` is given, and answers 404 where none is; a setting its signer needs missing, or one of the other signer given, stops the server. |
| `--registry-service` | `CODEHUB_REGISTRY_SERVICE` | no | api, worker, all | The `aud` of the tokens, zot's `http.auth.bearer.service`; a request for another service is a 400. |
| `--registry-signer` | `CODEHUB_REGISTRY_SIGNER` | no | api, worker, all | What signs the tokens (ADR 0068): `file` (default), the key of `CODEHUB_REGISTRY_KEY_FILE`, or `transit`, the OpenBao Transit key `CODEHUB_REGISTRY_TRANSIT_KEY`, reached through the Transit settings (`CODEHUB_TRANSIT_ADDR` and those after it) the AuthZEN signer shares. The key must be P-256, since a token is ES256: a key file that is not stops the server at start, and a Transit key that is not fails the first token. `api` and `all` publish the keys the tokens are verified with at `/registry/jwks.json`, which no public route names. The zot that `compose.yaml` and the chart pin, v2.1.24, cannot verify `transit`'s tokens: it takes a JWKS of exactly one key and reads it only at its start, where `/registry/jwks.json` holds a Transit key's latest two versions. With that zot use `file`; a zot that takes several keys and chooses by `kid` is issue #579. |
| `--registry-key-file` | `CODEHUB_REGISTRY_KEY_FILE` | no | api, worker, all | The file holding the PEM PKCS#8 ES256 (P-256) private key the tokens are signed with; required with `--registry-signer file`, refused with `transit`. The path is not a secret, the file's content is. |
| `--registry-key-id` | `CODEHUB_REGISTRY_KEY_ID` | no | api, worker, all | The `kid` of the key file, which the registry's JWKS names it by; required with `--registry-signer file`, refused with `transit`, whose keys are named by their RFC 7638 thumbprint. |
| `--registry-transit-key` | `CODEHUB_REGISTRY_TRANSIT_KEY` | no | api, worker, all | The Transit key, of type `ecdsa-p256`, that signs the tokens with `--registry-signer transit`; default `codehub-registry`. |
| `--registry-url` | `CODEHUB_REGISTRY_URL` | no | worker, all | The URL of zot's HTTP API, which the purge deletes a repository's manifests through (ADR 0097); the purge reads which manifests there are from zot's layouts under `oci/` of the bucket of `CODEHUB_S3_BUCKET`, so zot stores in that bucket. It and the token settings above are given together or not at all; one without the other stops the server. A `worker` given none of them while `api` issues registry tokens frees a purged repository's name with its images left, so give both the same token settings; a `worker` without them logs a warning at start. |
| `--registry-spiffe-id` | `CODEHUB_REGISTRY_SPIFFE_ID` | no | worker, all | zot's exact SPIFFE ID, where the purge calls zot over SPIFFE mTLS (ADR 0093): it presents the SVID that `--spiffe-certificate`, `--spiffe-key` and `--spiffe-bundle` name, which it needs, and takes only a zot presenting this ID and chained to the bundle, at an `https://` `--registry-url`. The token grants the deletion, where zot's access control grants a client certificate nothing ([SPIFFE mTLS](#spiffe-mtls)). Absent, zot is called with the default TLS, or over plain HTTP. |
| `--public-url` | `CODEHUB_PUBLIC_URL` | no | api, all | The URL clients reach the server at, such as `https://codehub.example.com`. The npm registries at `/v1/npm/<org>/` are on where it is given and answer 404 where it is not; a package's `repository` field must name a repository on its host, and each version's tarball is served at a URL built from it (ADR 0109). A DPoP proof must name it followed by the request's path, and where it is not given every token sent under `DPoP`, a garam bot's included, is refused (ADR 0102). |
| `--npm-publish-limit` | `CODEHUB_NPM_PUBLISH_LIMIT` | no | api, all | The most bytes one `npm publish` may send, 67108864 (64 MiB) by default; a larger publication is a 413. It replaces the API's limit on a request body for that route alone. |
| `--npm-publish-concurrency` | `CODEHUB_NPM_PUBLISH_CONCURRENCY` | no | api, all | The publications a process reads at once, at least 1, 2 by default; one more is answered 503 with `Retry-After` before its body is read. |
| `--abandoned-import-days` | `CODEHUB_ABANDONED_IMPORT_DAYS` | no | worker, all | Days, 1 to 36500, default 7, an import may record no progress before the repository it left hidden is purged (ADR 0071). |
| `--backup-destination` | `CODEHUB_BACKUP_DESTINATION` | no | worker, all | Where the repositories are backed up: a directory or `s3://bucket/prefix`, kept under `bundles/<prefix>`; no backup where unset (ADR 0071). |
| `--backup-interval-hours` | `CODEHUB_BACKUP_INTERVAL_HOURS` | no | worker, all | Hours, 1 to 8760, default 24, from one backup of a repository to its next. |
| `--backup-increments` | `CODEHUB_BACKUP_INCREMENTS` | no | worker, all | Increments, 0 to 1000, default 30, after a full backup before the next is full again. |
| `--backup-retention-days` | `CODEHUB_BACKUP_RETENTION_DAYS` | no | worker, all | Days, 1 to 36500, default 30, a backup is kept; a repository's newest is kept until it is purged. `bundle backup` prunes only where it is given. |
| `--bundle-s3-endpoint` | `CODEHUB_BUNDLE_S3_ENDPOINT` | no | worker, all | The endpoint of an `s3` backup destination's store; the object store's where unset. |
| `--bundle-s3-region` | `CODEHUB_BUNDLE_S3_REGION` | no | worker, all | Its region; the object store's where unset. |
| `--bundle-s3-access-key` | `CODEHUB_BUNDLE_S3_ACCESS_KEY` | no | worker, all | Its access key; the object store's where unset. |
| `--bundle-s3-secret-key` | `CODEHUB_BUNDLE_S3_SECRET_KEY` | yes | worker, all | Its secret key; the object store's where unset. |
| `--collection-enabled` | `CODEHUB_COLLECTION_ENABLED` | no | worker, all | Sweeps the repositories' objects and deletes those nothing references (ADR 0083), where the object store is marked as this installation's; `true` by default, `false` turns it off. |
| `--collection-interval-hours` | `CODEHUB_COLLECTION_INTERVAL_HOURS` | no | worker, all | Hours, 1 to 8760, default 24, from one sweep of a repository's objects to its next (ADR 0083). |
| `--collection-grace-days` | `CODEHUB_COLLECTION_GRACE_DAYS` | no | worker, all | Days, 2 to 36500, default 7, an unreferenced object is kept before it is marked, and a mark before its object is deleted. |
| `--login-listen` | `CODEHUB_LOGIN_LISTEN` | no | login, all | The address the login module listens on, apart from the core's; default `127.0.0.1:8090`. |
| `--login-issuer` | `CODEHUB_LOGIN_ISSUER` | no | migrate, login, all | The login module's issuer identifier, an https URL with no query, fragment or trailing slash: every token's `iss`, and the base of its discovery document. Given, `all` runs the login module and `migrate` applies schema `login`'s migrations (ADR 0108). |
| `--login-audience` | `CODEHUB_LOGIN_AUDIENCE` | no | login, all | codehub's audience, the one `aud` of every access token the login module issues: the audience the core verifies tokens for (ADR 0028). |
| `--login-postgres-url` | `CODEHUB_LOGIN_POSTGRES_URL` | yes | login, all | The database holding schema `login`, as a user with privileges on that schema alone (§PostgreSQL). |
| `--login-postgres-pool-size` | `CODEHUB_LOGIN_POSTGRES_POOL_SIZE` | no | login, all | Connections the login module holds, default 10; counted with the core's against `max_connections`. |
| `--login-key-file` | `CODEHUB_LOGIN_KEY_FILE` | no | login, all | The PEM file of the login module's own signing key, RSA or P-256; its public half is served at `/.well-known/jwks.json` on the login module's address. |
| `--login-key-id` | `CODEHUB_LOGIN_KEY_ID` | no | login, all | The key's `kid`; unset names it by its RFC 7638 thumbprint. |
| `--login-introspection-client-id` | `CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID` | no | login, all | The client the core introspects with (RFC 7662), its `--introspection-client-id`. |
| `--login-introspection-client-secret` | `CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET` | yes | login, all | That client's secret, sent with HTTP Basic. Use unreserved characters (letters, digits, `-._~`), which read the same whether or not the client form-encodes them (RFC 6749, section 2.3.1). |
| `--login-access-token-lifetime` | `CODEHUB_LOGIN_ACCESS_TOKEN_LIFETIME` | no | login, all | Seconds an access token is valid, 60 to 86400, default 3600. |
| `--login-request-timeout-seconds` | `CODEHUB_LOGIN_REQUEST_TIMEOUT_SECONDS` | no | login, all | Seconds a request to the login module may take before it is answered 503, 1 to 3600, default 60; the probes are not subject to it. |
| `--login-max-in-flight` | `CODEHUB_LOGIN_MAX_IN_FLIGHT` | no | login, all | The most requests the login module serves at once, default 512; one more is answered 503 with `Retry-After`. The probes are not counted. |

## Runner options

A runner is registered into a pool of its organisation, which says the repositories, the job kinds and the least isolation its jobs have: an organisation admin makes the pool with `ch pool create` and registers the runner's principal id into it with `ch runner register`, as `docs/architecture/interfaces.md` lists. The host executor states the isolation `none`, and the kubernetes executor `container` under every RuntimeClass, since none is verified above it (`docs/architecture/execution.md` §Isolation levels). During an upgrade from a release without pools, a replica still on that release gives no job to a runner of a named pool or of a pool whose rules were changed; the replicas already upgraded do.

Start the server before its runners: until the server answers, a runner's claims fail and are made again every 5 seconds, a runner with `--once` exits on its failed claim, and a sweep removes no job's environment, since it removes only those of jobs the server says no runner holds.

The runner is configured by options, and by the variables where the table gives one. It needs one way to name itself to the server: `--token-file`, or, in place of a token, an X.509-SVID with `--spiffe-certificate`, `--spiffe-key`, `--spiffe-bundle` and `--server-spiffe-id`, which calls the server's SPIFFE mTLS listener (see [SPIFFE mTLS](#spiffe-mtls)). It takes only one of the two, and keeps no client secret (see [Removed settings](#removed-settings)).

| Option | Variable | Secret | Purpose |
|---|---|---|---|
| `--server` | `CODEHUB_RUNNER_SERVER` | no | The server's base URL. |
| `--token-file` | `CODEHUB_RUNNER_TOKEN_FILE` | no | A file holding the bearer token, read again before each request; the file's content is a secret. |
| `--spiffe-certificate` | `CODEHUB_RUNNER_SPIFFE_CERTIFICATE` | no | The file holding the runner's X.509-SVID, PEM, leaf first, which it presents to the server's mTLS listener in place of a token. `--server` is then that listener's `https://` URL, which answers no job agent, so `--job-server-url` is required and names the server's HTTP listener. The files are read again every 10 seconds; a change applies to new connections. |
| `--spiffe-key` | `CODEHUB_RUNNER_SPIFFE_KEY` | no | The file holding the SVID's private key, PEM; the file's content is a secret. |
| `--spiffe-bundle` | `CODEHUB_RUNNER_SPIFFE_BUNDLE` | no | The file holding the trust domain's CA certificates, PEM, which the server's SVID must chain to. |
| `--server-spiffe-id` | `CODEHUB_RUNNER_SERVER_SPIFFE_ID` | no | The SPIFFE ID the server's SVID must name, whole, as `spiffe://example.org/codehub/runner-api`; a server presenting any other is refused, whatever its address. |
| `--work-dir` | `CODEHUB_RUNNER_WORK_DIR` | no | Where each job's environment directory is made, and the host driver's object cache, `objects/`, that its jobs' agents share; the system's temporary directory where absent. Each environment directory is readable by the runner's user only, and the runner holds a lock (`flock`) on it while it lives; at start a runner removes those there that no living runner holds, so runners may share a work directory, the default included, on a file system that supports `flock`. |
| `--object-cache-size` | `CODEHUB_RUNNER_OBJECT_CACHE_SIZE` | no | The most bytes of files the host driver's object cache keeps between jobs, 10737418240 (10 GiB) by default, which the job agent is given (see The job agent below). |
| `--job-agent-command` | `CODEHUB_RUNNER_JOB_AGENT_COMMAND` | no | The job agent's program that the driver starts in each job's environment: in the job's directory on host, as the container's command under kubernetes; `job-agent` on the `PATH` by default. |
| `--job-agent-image` | `CODEHUB_RUNNER_JOB_AGENT_IMAGE` | no | The image holding the job agent, which the kubernetes executor makes each job's Pod from, by digest; required by it, unused by `host`. The runner's own image holds `job-agent` and runs it as user 10001. |
| `--job-server-url` | `CODEHUB_RUNNER_JOB_SERVER_URL` | no | The server's base URL as a job's environment reaches it, given to the job agent; `--server` where absent. |
| `--job-token-file` | `CODEHUB_RUNNER_JOB_TOKEN_FILE` | no | Where a job's environment holds its job token, `/run/codehub/job-token` by default; the host driver puts it under the job's directory at that path. Empty, the token goes in a variable of the environment instead, which the kubernetes executor refuses, since the variable would be written into the Pod's spec. |
| `--name` | `CODEHUB_RUNNER_NAME` | no | The instance name sent with each claim, unique among the runners of one pool: 1 to 253 printable ASCII characters with no space; the host name where absent, and none is sent where the host name does not have that form. |
| `--once` | - | no | Claim once, run the job, and exit. |
| `--max-jobs` | `CODEHUB_RUNNER_MAX_JOBS` | no | The most jobs run at once, 1 by default; the runner keeps one claim outstanding while it holds fewer. |
| `--drain-timeout` | `CODEHUB_RUNNER_DRAIN_TIMEOUT` | no | Seconds running jobs have to end after `SIGTERM`, 600 by default; the runner then stops those left, releases them to the queue and exits. Give the process manager longer than this before it kills the runner. |
| `--start-timeout` | `CODEHUB_RUNNER_START_TIMEOUT` | no | Seconds a job's environment has to start, 600 by default; one that has not started by then is removed and its job released to the queue for another runner. The host executor starts at once. |
| `--executor` | `CODEHUB_RUNNER_EXECUTOR` | no | Where a job's command runs: `host` (default), a process of the runner's machine; or `kubernetes`, an agent-sandbox `Sandbox` in the pool's job namespace, which states the isolation `container` (see Kubernetes executor below). |
| `--kubernetes-namespace` | `CODEHUB_RUNNER_KUBERNETES_NAMESPACE` | no | The pool's job namespace, where the kubernetes executor makes each job's Sandbox and Secret; required by it. |
| `--kubernetes-pool` | `CODEHUB_RUNNER_KUBERNETES_POOL` | no | The pool's name as a label value, set on everything the kubernetes executor makes, so that the sweep of one pool's runners removes only that pool's leftovers; required by it. |
| `--kubernetes-runtime-class` | `CODEHUB_RUNNER_KUBERNETES_RUNTIME_CLASS` | no | The RuntimeClass each job's Pod runs under; the cluster's default where absent. |
| `--kubernetes-user` | `CODEHUB_RUNNER_KUBERNETES_USER` | no | The user and group a job's program runs as, and which owns its files, 10001 by default; never 0. |
| `--kubernetes-cpu` | `CODEHUB_RUNNER_KUBERNETES_CPU` | no | The CPU each job's Pod asks for and is limited to, a Kubernetes quantity, `1` by default: requests equal limits, so the Pod is in the Guaranteed class. |
| `--kubernetes-memory` | `CODEHUB_RUNNER_KUBERNETES_MEMORY` | no | The memory each job's Pod asks for and is limited to, `2Gi` by default; a job past it ends with `OOMKilled`. |
| `--kubernetes-ephemeral-storage` | `CODEHUB_RUNNER_KUBERNETES_EPHEMERAL_STORAGE` | no | The ephemeral storage each job's Pod asks for and is limited to, its working directory and object cache included, `10Gi` by default. |
| `--kubernetes-api-server` | `CODEHUB_RUNNER_KUBERNETES_API_SERVER` | no | The Kubernetes API server's base URL; inside a cluster, the address its Pods are given in `KUBERNETES_SERVICE_HOST` and `KUBERNETES_SERVICE_PORT` where absent. |
| `--kubernetes-token-file` | `CODEHUB_RUNNER_KUBERNETES_TOKEN_FILE` | no | A file holding the bearer token for the API server, read again before each call; the Pod's service-account token by default, `/var/run/secrets/kubernetes.io/serviceaccount/token`. The file's content is a secret. |
| `--kubernetes-ca-file` | `CODEHUB_RUNNER_KUBERNETES_CA_FILE` | no | The PEM bundle the API server's certificate is checked against, alone; the Pod's, `/var/run/secrets/kubernetes.io/serviceaccount/ca.crt`, by default. |

## Removed settings

codehub keeps no shared secret (ADR 0068, ADR 0124). A process given one of these settings, as an option or as a variable, stops at start naming it and what takes its place; no other name stands for it.

| Removed | Of | In its place |
|---|---|---|
| `authzen-client-secret`, variable `AUTHZEN_CLIENT_SECRET` | `codehub` | The AuthZEN client's signed assertion, its key in `authzen-key-file` or Transit (`authzen-signer`). |
| the value `client-secret` of `authzen-client-authentication` | `codehub` | `private-key-jwt`, the default and only value. |
| `token-endpoint`, `client-id`, `client-secret-env`, variables `RUNNER_TOKEN_ENDPOINT`, `RUNNER_CLIENT_ID`, `RUNNER_CLIENT_SECRET_ENV` | `codehub-runner` | `token-file`, or the runner's X.509-SVID ([SPIFFE mTLS](#spiffe-mtls)). |
| `runner.tokenEndpoint`, `runner.clientId`, `runner.clientSecretSecret` | the chart | `runner.spiffe` with `runnerApi.mtls`: the chart's runner names itself by its SVID alone. |

Each option is written here without its leading `--`, and each variable without its `CODEHUB_` prefix, since this file's settings tables name only the settings the binaries take.

- Remove from the runner's environment, with `client-secret-env`, the variable it named. The host driver kept that variable from every job; it now keeps only the runner's `CODEHUB_*` variables and its trace export's headers, so a client secret left under another name is given to every job a host runner runs.
- Upgrade a release of an older chart with `helm upgrade --reset-then-reuse-values`, not `--reuse-values`: the release's values hold that chart's defaults, `runner.tokenEndpoint: ""` and the others above, which `--reuse-values` carries over and the chart refuses.

## Kubernetes executor

With `--executor kubernetes` the runner makes, for each job, an agent-sandbox `Sandbox` (`agents.x-k8s.io/v1beta1`, agent-sandbox v1.0.14) in the pool's job namespace, so the cluster needs agent-sandbox's controller and its resources. The Sandbox's Pod has one container from the job agent image, started with the job agent's command, given the job's variables and `CODEHUB_CACHE_DIR` on a volume of its own, and working in an empty directory. Its files, the job token among them, are a `Secret` of the Sandbox's name that the Sandbox owns, so that the cluster deletes it with the Sandbox where no runner does, mounted read-only at their directories. The Pod runs as the non-root user configured, with no service-account token, every capability dropped and the `RuntimeDefault` seccomp profile, asks for the configured resources as its limits, and is ended by the cluster a minute past the job's timeout (`activeDeadlineSeconds`), whether or not a runner still watches it. The runner waits for the Pod's program to run, up to the start timeout: a Pod that finds no place, or whose image cannot be pulled for now, keeps waiting, and its job is released at the timeout, while one whose image name is not valid or whose container cannot be made ends the job as failed with the kubelet's reason. It watches the Pod to its end, takes the container's exit code, its termination reason (such as `OOMKilled`) and its termination message as the end of its output, since it reads no logs, and deletes the Sandbox and the Secret. A list or watch of the Pod that fails for a reason that passes, such as a cut stream, an answer of 429 or 5xx while the API server restarts, or 410 for a version too old to watch from, is made again after a pause that doubles from half a second up to 30 seconds, up to the start timeout while the Pod starts and up to the job's deadline, which stops it, while it runs; a refusal, such as 403, fails the job at once. A Pod of another UID than the first one seen means agent-sandbox made the Pod again after it was deleted, which would run the job a second time: the runner then deletes the Sandbox and ends the job. Everything it makes carries the labels `codehub.garam.sh/pool` and `codehub.garam.sh/environment`, by which a runner of the pool sweeps what another left. Give each pool a job namespace of its own: the pool's label is its name alone, so the runners of a same-named pool of another organisation or another installation in the same namespace would sweep each other's environments.

The runner's service account needs, in the job namespace only: `create`, `list` and `delete` on `sandboxes` of `agents.x-k8s.io`; `list` and `watch` on `pods`; `create`, `list` and `delete` on `secrets`.

The chart's example runner renders all of it with `runner.executor: kubernetes` (`templates/runner-jobs.yaml`): the runner's `ServiceAccount` with that `Role` and its binding in the job namespace `runner.kubernetes.namespace.name`, and the namespace itself where `create` is true, at the `restricted` Pod Security level, with a `ResourceQuota` (`runner.kubernetes.quota`) and a `NetworkPolicy` that admits no ingress and lets the job's Pods reach only the cluster's DNS, the runner-api Pods of the release and the egress rules `runner.kubernetes.objectStore` (required) and `runner.kubernetes.destinations` list. The chart refuses a rule with no destination, an `ipBlock` of every address (a CIDR ending in `/0`), a peer with an `ipBlock` and a selector together, a peer that is neither an `ipBlock` nor a `podSelector` with its `namespaceSelector`, and a selector with no label or expression (`matchLabels: {}`), since each would let a job reach the runner, the API server or another job. It does not add ranges up: every address written as several, such as `0.0.0.0/1` and `128.0.0.0/1`, renders, and keeping the listed ranges clear of the runner, the API server and the nodes is the operator's. It refuses a job namespace that is the release's own, where the runner's Role would read every Secret of the server. With `create: false` the operator makes the namespace and labels it `pod-security.kubernetes.io/enforce: restricted` itself, since the chart renders the label only on a namespace it makes. Where `runner.server` or `runner.jobServerUrl` is a URL outside the cluster, the jobs reach the server there, so list its address in `runner.kubernetes.destinations`; the policy admits only the runner-api Pods of the release. The job agent image is the runner image unless `runner.kubernetes.jobAgentImage` names another, and jobs reach the server at the runner-api Service's cluster address unless `runner.jobServerUrl` or `runner.server` gives one.

## Checking an executor

`codehub-runner check-executor --command <command> [--timeout <seconds>]` runs one job with no files and that command through the driver that `--executor` and its settings configure (`--work-dir` and `--job-agent-command` for `host`), and exits with the command's code. An operator runs it to check an executor's setup before registering a runner (ADR 0047). It contacts no codehub server, so it needs neither `--server` nor a token setting: it places the job's description at `/run/codehub/job.json` in the environment and starts the job agent on it. It stops the job as timed out after `--timeout` seconds, 600 by default, prints one line naming how the job ended and then the end of the agent's output, and exits 1 for an end that is not a code from 0 to 255 and 125 where the driver could not make the environment or start the agent. Its environment is named `check-executor-` and the second, from the Unix epoch, ten minutes after its timeout; a check that ends without removing it leaves it to the sweep of a runner of the pool, which removes it once that second has passed.

## The job agent

`job-agent` is its own binary, which every driver, host included, starts in a job's environment (ADR 0096); it is not for a person to run. The runner's host driver starts the program `--job-agent-command` names, so a host runner needs it installed beside `codehub-runner`. It reads the server's base URL from `CODEHUB_SERVER`, the job's number from `CODEHUB_JOB`, the job token from the file `CODEHUB_JOB_TOKEN_FILE` names or else from `CODEHUB_JOB_TOKEN`, and keeps the job's files in the object cache at `CODEHUB_CACHE_DIR`, at most the bytes `CODEHUB_CACHE_MAX_BYTES` gives between jobs, 10 GiB where it is unset: after each job it removes the partial files a killed agent left an hour before, then the least recently used objects until the cache fits; it refuses to run, naming what is missing, without the job or the token. It calls only the job API and the object store's granted URLs, and makes a failed call again for up to 30 seconds. It never contacts the runner. It exits with the command's code, 128 plus the signal's number where a signal ended it, 125 where the command did not run, 143 where it was stopped with `SIGTERM`, which ends the command and reports nothing, and 1 where it could not describe the job or report its end. A job token refused at the describe ends it before the command runs. The command is given the job's `CODEHUB_*` variables and none of the agent's own.

With `CODEHUB_SERVER` unset, `CODEHUB_JOB` names a file holding the job in the form the job API describes one, which `check-executor` places; the agent prints the end of the command's output on standard output and reports nothing.

**Upgrading to the release that accepts uploads (ADR 0113).** A job agent of an earlier release reports files it never had accepted, which this server refuses, so its jobs fail. Drain the runners before the server is upgraded, by stopping them with `SIGTERM` (`--drain-timeout`), and start them again only at this release, with its job agent, the image `runner.kubernetes.jobAgentImage` names included, as the server is upgraded.

## What the server needs

- **PostgreSQL 18 or later** reachable at `CODEHUB_POSTGRES_URL`. `migrate` and `all` migrate the schema forward (ADR 0022), so the user they connect as needs the right to create and alter tables in its database; the other roles need only the rights to use it.
- **An S3-compatible object store** at `CODEHUB_S3_ENDPOINT`, with the bucket `CODEHUB_S3_BUCKET` already made: the server does not create it. Clients and runners move object bytes to and from the store by presigned URL, so the endpoint must be reachable by them as well as by the server (ADR 0015). Where clients reach the store at another address than the server and the jobs do, such as `ch` outside a cluster whose endpoint is a name inside it, set `CODEHUB_S3_PUBLIC_ENDPOINT` (the chart's `s3.publicEndpoint`) to that address: the user API's grants are then signed for it, and the job API's stay at the endpoint.
  Give each deployment, that is each database, a bucket of its own. Objects are keyed by repository id, which two databases number alike, so the purge of one deployment would remove the other's objects from a shared bucket. The store's mark (above) makes the collection and the purge of a second deployment refuse a bucket another one marked, and of a copy of a database refuse it once the other has checked it.
  Its image registry stores under `oci/` of the same bucket, so each deployment has its own registry too. Images are named `<org>/<repo>/<name>`, so where two deployments shared a registry the purge of `acme/app` in one would remove the images of `acme/app` in the other.
  The identity needs `s3:ListBucket` on the bucket as well as object access, `s3:DeleteObject` for the purge included: without it, S3 answers a missing key with 403, and `/readyz` stays 503.
- **An identity provider**, and in the external mode a decision point, as the next section states.
- **Clocks kept in step** (NTP) on every host that runs `worker` or `all`, within 30 seconds of one another. A purge takes its claim to lapse 30 seconds before the lease it was granted, for the difference between its clock and that of the worker that claims next, so a wider difference lets two workers act on one repository's name at once. A renewal writes the lease's end by PostgreSQL's clock, so keep the database host in step too.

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
- **Accepts a bearer token obtained by OAuth client credentials** with a `private_key_jwt` assertion (RFC 7523), one client and token per organisation (ADR 0030, ADR 0042); codehub sends no client secret (ADR 0124).
- **Understands one of the two profiles**, `plain` or `grn`, selected by `CODEHUB_AUTHZEN_PROFILE` (ADR 0043). The names each sends are in `crates/adapter-authzen/src/lib.rs` and `docs/architecture/access.md`.
- **Matches a path prefix by whole components**, where its policies grant by path: `src` covers `src/a` and not `srcx/a` (ADR 0021, ADR 0065).
- **Answers each evaluation of an Access Evaluations request on its own**, wherever `CODEHUB_AUTHZEN_EVALUATIONS` is on. It is off by default, and codehub then sends one Access Evaluation per resource (ADR 0041, ADR 0065).
- **Is reachable.** An unreachable or failing decision point fails the request as a server error and allows nothing (ADR 0033).

These are tested or reference implementations, not requirements; any service meeting the conditions above serves (ADR 0065).

| Service | Used as | Where |
|---|---|---|
| Dex | identity provider, device grant and JWT | `compose.yaml`, `dev/dex/config.yaml`, `deploy/helm/tests/dex.yaml` |
| Keycloak | identity provider, introspection and token exchange | `compose.yaml`, `dev/keycloak/codehub-realm.json` |
| Cerbos | reference decision point of the `plain` profile; leave `CODEHUB_AUTHZEN_EVALUATIONS` off, since 0.57.0 answers evaluations sharing a resource id with the first one's decision (ADR 0041) | `compose.yaml`, `dev/cerbos/policies/` |
| garam | identity provider and reference decision point of the `grn` profile; the provider of the deployment under garamsh/aurora#749 (ADR 0065) | `compose.garam.yaml`, `e2e/tests/garam.rs` |

## PostgreSQL

The server must be PostgreSQL 18 or later (ADR 0022). `migrate` and `all` read `server_version_num` before applying any migration and, on an older server, end with an error naming the version found and the one needed, the schema left unchanged.

List every host of a cluster in `CODEHUB_POSTGRES_URL` with `target_session_attrs=read-write`, or front the cluster with a proxy and list one; after a failover `/readyz` is 503 until a primary answers, and requests wait up to about 20 seconds. Zero loss of an acknowledged landing needs synchronous replication (`synchronous_standby_names`) on the primary. Failover tooling must clear or reconfigure `synchronous_standby_names` on the promoted node before it takes writes: left as it was, with no standby to acknowledge, every commit waits for ever and every landing hangs. The role codehub connects as needs `pg_signal_backend` for the swap settle to stop a statement still running after a connection failure. The sum of pool sizes now includes the replica pool, the same size as the primary's and opened lazily, against the replica's own `max_connections`; each process also holds one connection for the supervisor.

The login module's tables go in a schema `login` of the same database, used by its `login` role (ADR 0108). Where it runs, give it a database user of its own and set the privileges so that neither side reads the other's tables: the user the core's roles connect as has no privilege on schema `login`, and the login role's user has privileges on schema `login` alone and none on the core's tables. The user migrations run as owns the tables of both schemas, and an owner reads its own tables, so the serving roles, `all` included, connect with `--postgres-url` as a user other than the one in `--postgres-migrate-url` (issue #470, lead decision of 2026-12-22).

## Health

Every role that serves (`api`, `runner-api`, `worker` and `all`) answers both probes and `GET /metrics` on its listening address. They are unauthenticated and sit outside `/v1`.

| Probe | Path | Answers |
|---|---|---|
| Liveness | `GET /healthz` | 200 while the process serves requests; depends on nothing. |
| Readiness | `GET /readyz` | 200 where PostgreSQL answers within 2 seconds with a schema at least as new as the binary's latest migration, and the object store answers within 2 seconds; otherwise 503, with a problem detail naming the one that did not. PostgreSQL answers only where the server it uses is a writable primary, `pg_is_in_recovery()` false (ADR 0054), and a process that is stopping answers 503 for its drain notice (ADR 0055). `api`, `runner-api` and `worker` do not migrate, so on a database that `migrate` has not brought forward they stay not ready; a newer schema is accepted, so a rolling upgrade can run the old binary beside the new one. A missing bucket is not detected: the probe asks for an object, and a 404 for it is an answer whether the object or the bucket is missing. |
| Metrics | `GET /metrics` | The Prometheus text format: request, landing gate, outbound call, queue and database pool metrics (ADR 0056). Unauthenticated and outside `/v1`; the queue and outbox gauges come from `worker` and `all` only. |

The `login` role answers the same three paths on its own address. Its readiness is 200 where its database answers within 2 seconds with schema `login` at least as new as the binary's latest login migration, and 503 naming what did not otherwise; it does not migrate. In `all` the login module's address answers them too, its readiness asking about schema `login`, while `all`'s own address does not.

The runner serves no port and has no probe.

## Telemetry

Spans are exported only where the environment names an OTLP endpoint: `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`). `OTEL_EXPORTER_OTLP_PROTOCOL` is `http/protobuf` (the default) or `http/json`; gRPC and TLS are not built in. `OTEL_SERVICE_NAME` names the service (`codehub` by default), and the other `OTEL_*` variables the OpenTelemetry SDK reads apply. A log line names its `trace_id` whether or not spans are exported. The runner reads the same `OTEL_*` variables: with an endpoint it exports a span per job, its execution and each call (service name `codehub-runner` by default), and the host driver removes the OTLP header variables from a job's environment. The runner sends a `traceparent` header with each call to the server, and the server continues the trace of an incoming `traceparent` before authenticating the caller. The queue gauges show the runner label sets of queued work, which tenants choose: at most 16 per kind, the rest as `other`.

## How the runner reaches the server

The runner calls the server's HTTP API under `/v1/runner/` at `CODEHUB_RUNNER_SERVER`, outbound only: the server never connects to a runner. With the roles split, route `/v1/runner/` and `/v1/job/` to `runner-api` and every other path under `/v1` to `api`; `api` answers 404 for the runner's and the job's paths and `runner-api` for every other `/v1` path. It presents a bearer token from the issuer the server accepts, and the principal it names must be registered as a runner of the organisation or repository with the labels its jobs need (`docs/architecture/runner.md`, ADR 0034).

### SPIFFE mTLS

In the owner's operation a runner presents an X.509-SVID in place of a token (ADR 0093). The deployment provides the SVIDs, for instance through SPIRE or cert-manager's CSI driver; codehub issues none.

1. On `runner-api`, set `--runner-mtls-listen`, `--spiffe-trust-domain` and the three `--spiffe-*` files. The listener answers only `/v1/runner/`, terminates TLS itself and takes a client certificate that chains to the bundle, is of the trust domain and holds exactly one URI SAN, its SPIFFE ID. Route it to `runner-api` as TCP, with no TLS terminated on the way, because a header forwarded by a gateway is an identity the server cannot check.
2. On `api`, grant each organisation the SPIFFE IDs its runners present with `--runner-spiffe-orgs`, as `spiffe://example.org/ns/ci/acme/=acme`. A SPIFFE ID names a workload of the trust domain, which an organisation's administrator need not run, so without a grant any administrator could register another organisation's workload and have its connections claim their own jobs. An organisation is refused with 403 for an ID it is not granted, whether or not the ID is registered elsewhere, and no principal is made for it. Registering by the principal's id is refused the same way where any SPIFFE ID linked to it is not granted the organisation. List only organisations that exist, and take an organisation's entries out when it is deleted: once its name is free, whoever creates an organisation by that name first is granted its IDs.
3. Register the runner by its SPIFFE ID: `ch runner register <org> --pool <pool> --spiffe-id spiffe://example.org/ns/ci/acme/runner --label linux`. The server creates the principal and links the ID to it. An ID that was never registered is refused with 401 and creates no principal. The grant is checked when the runner is registered, not on each claim, so removing an entry from `--runner-spiffe-orgs` does not stop a runner already registered by it: remove that registration too (`ch runner remove`).
4. Start the runner with `--server https://<runner-api>:8443`, `--server-spiffe-id` set to the server's exact SPIFFE ID, its own SVID files and `--job-server-url` naming the server's HTTP listener for the job agent.
5. Once every runner calls this way, set `--runner-mtls-only`, so that the HTTP listener refuses runners' bearer tokens.

The runner and `runner-api` read their files again every 10 seconds, so a rotated SVID applies to new connections without a restart, and connections already open keep theirs. Neither end resumes a TLS session, so every new connection is checked against the certificates and bundle as they stand: a runner whose SVID has expired, or whose authority was rotated out of the bundle, is refused on its next connection. In the chart, `runnerApi.mtls` adds the listener, its Service port `mtls` and the mounted Secret and bundle ConfigMap, `runnerApi.mtls.orgs` lists the grants that `api` takes as `--runner-spiffe-orgs`, and `runner.spiffe` gives the runner its SVID in place of the client credentials (`deploy/helm/codehub/ci/runner-spiffe.yaml`). The chart's HTTPRoute leaves the `mtls` port out. For runners outside the cluster, `runnerApi.mtls.tlsRoute` renders a Gateway API TLSRoute to it, whose parent must be a listener of protocol `TLS` in mode `Passthrough`; such a runner calls `https://` and one of the route's hostnames, and its SNI chooses the route. Such a runner's `--job-server-url` names the HTTPRoute's address, not one of the TLSRoute's hostnames, since those lead to the mTLS listener, which answers no job agent.

The purge calls zot over SPIFFE mTLS where `worker` (or `all`) is given `--registry-spiffe-id`, zot's exact SPIFFE ID, beside the three `--spiffe-*` files and an `https://` `--registry-url`. zot serves its own SVID with `http.tls.cert` and `http.tls.key` and takes the trust domain's bundle as `http.tls.cacert`; it reads no SPIFFE ID from a client certificate, so codehub checks zot's exact ID.

With `cacert`, zot (v2.1.24, the release `compose.yaml` pins) also signs a client in by its certificate alone, as the CommonName of its subject, and where no access control is set lets that client do anything: any SVID of the trust domain that holds a CommonName, a runner's included, could read, push and delete every organisation's images without a token. Whenever zot has `cacert`, give it `"accessControl": {"repositories": {"**": {"defaultPolicy": []}}}` under `http`, beside `http.auth.bearer`, so that a certificate's identity is granted nothing. With it an SVID alone is answered 403, and the registry token alone grants an action, with or without an SVID: the purge reads the catalogue and deletes with its tokens, as without mTLS (`e2e/tests/registry_mtls.rs`, against the `registry-mtls` service of `compose.yaml`).

The `worker` reads its SVID again every 10 seconds, as the listener does. zot reads its own certificate and key again as they change, but `cacert` only at its start, so restart zot after the bundle changes. The chart's zot serves plain HTTP inside the cluster, for its HTTPRoute, so the chart sets none of this: it is for a zot that serves TLS.
