# Registry

The registry of images and packages: what holds them, how a client is authorised, and how names map to repositories.

## Current decisions

- **codehub is the registry's skeleton** (ADR 0097): one access model, the grants and decision point that govern source, and the source's S3-compatible store. The application has a port that knows no format, and each format is an adapter behind it, storing under its namespace of the bucket (ADR 0088): OCI under `oci/`, npm under `npm/`. An outside registry is joined by proxy under the same access model.
- **zot fronts OCI** (ADR 0097, issue #447 item 6), with no stateful store and no remote cache database, storing under `oci/`, so it deduplicates nothing across repositories; codehub's own OCI adapter takes that over later. Whether zot takes the token service below as it stands, and how its delete and catalogue behave, are checked by an end-to-end test, and the zot adapter adapts the token where it does not.
- **npm is built in** (ADR 0097, issue #447 item 14): an organisation's registry is `/v1/npm/<org>/`, a package is named `@<org>/<name>`, and publishing records the package's repository and is decided as that repository's publish action.
- **codehub is the registry's token service**, under the Distribution token authentication specification (ADR 0053). Its token is the authorisation decision's answer, signed for the registry. It is never accepted by codehub itself, so codehub stays a resource server (`access.md`).
- **The token endpoint** is `GET /v1/registry/token`, in the user API. `interfaces.md` records its contract.
- **Image names are `<org>/<repo>/<name>`.** A push or pull is the action `image_push` or `image_pull` on that repository, decided as any action is (`access.md`). Whatever cannot be decided, such as an unknown name, a deleted repository or the catalogue, is granted nothing, and is answered as a denial.
- **`delete` is granted where `image_push` is allowed,** asked as `image_push` (ADR 0073).
- **A repository's purge removes its images** (`tenancy.md`, ADR 0072) through `purge_repository(org, repo)` on the format-neutral port: the zot adapter deletes the manifests of the repositories under `<org>/<repo>/` by the OCI distribution API's DELETE, and zot's online garbage collection reclaims their blobs (issue #447 item 20).
- **The token endpoint is off unless it is configured.** `CODEHUB_REGISTRY_ISSUER` (the token's `iss`, the registry's `auth.token.issuer`), `CODEHUB_REGISTRY_SERVICE` (its `aud`, `auth.token.service`), `CODEHUB_REGISTRY_KEY_FILE` (the PEM PKCS#8 P-256 key) and `CODEHUB_REGISTRY_KEY_ID` (the `kid` the JWKS names) are all given or none. With none the route answers 404, with some the server stops at start naming the missing one, and a key that is not an ES256 key stops it too. The role subcommands that serve the user API (`api`, `all`) read the settings, and `runner-api` does not.
- **The token** lasts 300 seconds and carries `access` for the scopes asked, at most 16 of them: the actions `pull`, `push` and `delete` the caller is allowed, and none for a scope that is malformed, names an unknown repository or asks for anything else. The decision port is asked at most twice per request, once for `image_pull` and once for `image_push`, over every repository named. A request for another service is a 400. The credential is a bearer token or Basic credentials whose password is a codehub token; the 401 challenges with `Basic realm="codehub"`, and a method other than GET is a 405 with `Allow: GET`, which sends the Docker client's OAuth2 `POST` back to `GET`.

## Built

The registry that runs is CNCF Distribution v3 under ADR 0053 and ADR 0073, which ADR 0097 replaces.

- **The token service**: `GET /v1/registry/token` (`crates/adapter-http/src/registry.rs`, `crates/app/src/use_case/registry_token.rs`), its settings (`crates/codehub/src/registry.rs`) and its ES256 tokens (`crates/adapter-registry-jwt`).
- **Distribution v3 holds the images** on S3-compatible storage, in a bucket or prefix of its own apart from the source objects, run beside codehub from the upstream image (ADR 0053; `deploy/helm/codehub/templates/registry.yaml`). Nothing stores under `oci/`.
- **It runs with `storage.delete.enabled`** (ADR 0073), without which Distribution answers a manifest delete 405 `UNSUPPORTED`. The image's own default configuration enables it, so every deployment states it. Deleting by tag removes the tag only; the manifest goes when it is deleted by digest or collected.
- **The registry is garbage-collected weekly by a chart CronJob** that sets the Deployment read-only, runs `registry garbage-collect --delete-untagged`, and sets it writable again; pushes are refused during the window, and an image pushed by digest only is removed (ADR 0073). A multi-platform image pushed by tag survives with each of its platforms. The CronJob sets `REGISTRY_STORAGE_MAINTENANCE_READONLY={enabled: true}`, the whole map: Distribution v3.1.2 ignores `REGISTRY_STORAGE_MAINTENANCE_READONLY_ENABLED`. Its service account may get, list, watch and patch the registry's Deployment and nothing else. The CronJob is `deploy/helm/codehub/templates/registry-gc.yaml`.
- **A push needs both grants.** Distribution asks for `pull` as well as `push` of every push, so a person holding `image_push` and not `image_pull` gets a token granting `push` and cannot complete one; the check environment's registry stores blobs through itself (`storage.redirect.disable`), because its redirect would name the object store by its compose name.
- **The signing key** is ES256. Distribution trusts it through a JWKS file that the deployment derives from the key; Distribution v3.1.2 starts and answers its 401 challenge with `auth.token.jwks` and `signingalgorithms: [ES256]` set and no `rootcertbundle`, so no certificate is derived (ADR 0053's open question, settled on the running registry in the pull request of #284). A key is rotated by trusting both keys first, then switching the signer (ADR 0053).
- **The check environment** runs the registry as the compose profile `registry` (`make e2e`): Distribution v3.1.2 pinned by digest, storing in the bucket `CODEHUB_TEST_REGISTRY_BUCKET` of the check object store, configured by `dev/registry/config.yml` and `REGISTRY_*` variables, trusting the JWKS the e2e harness `e2e-stack` (`e2e/src/main.rs`) writes with the signing key.

## Decided, not built

- **The format-neutral port** with `purge_repository`, the zot adapter with its end-to-end test, the npm adapter and the proxy of outside registries (ADR 0097, issue #447 items 6, 14 and 20).
- **The renames** of `adapter-oci` to `adapter-oci-layout` and `adapter-registry-jwt` to `adapter-distribution-token`, and the cleanup of the chart's registry and its collection script (bundle O of issue #446).
- **The purge of a repository's images** (ADR 0072), after the port and the zot adapter (issue #447 item 20).
- **A bot at the token endpoint** (ADR 0102): a token with `act` is taken only when bound by mutual TLS, since a registry client sends no DPoP proof; its scope narrows `image_pull` and `image_push`, and the registry token lasts no longer than the bot's token has left.

## Rationale

- codehub as the skeleton with formats as adapters, zot in front of OCI without state, npm built in and outside registries by proxy, over Distribution in its own bucket, a registry with its own users, OCI built in first and a cache database for zot: ADR 0097.
- One access model: the grants and the decision point that govern source govern images (ADR 0053), a bot's call included (ADR 0102).
- Distribution, the registry that runs until zot replaces it, is a maintained, conformance-tested implementation of the OCI Distribution API that keeps no state besides its storage, in a bucket of its own to keep its garbage collection away from codehub's objects (ADR 0053).
- The purge through `purge_repository` and zot's online garbage collection, in place of Distribution's directory removal and read-only window: issue #447 item 20.
- Deletion under `image_push` because overwriting a tag destroys as much; collection in a read-only window because Distribution's documentation requires it; images removed by the purge through the API rather than by keying the registry by id, which would change every image name (ADR 0072, ADR 0073).

## Open questions

- **The actions that publish and read an npm package** (ADR 0097, raised on issue #447). Options: `image_push` and `image_pull` serve every format as the repository's publish and read; new format-neutral actions replace them before operating data; new actions for packages beside the image ones. Recommendation: the first, which adds no name to either AuthZEN profile and asks nothing new of garam's decision point.
- **Image events.** Distribution's notifications could start a check when an image is pushed. Recommendation: not until a repository asks for an image-triggered check.
