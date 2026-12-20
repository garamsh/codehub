# Registry

The container image registry: what holds the images, how a client is authorised, and how image names map to repositories.

## Current decisions

- **CNCF Distribution v3 holds the images** on S3-compatible storage. It uses a bucket or prefix of its own, separate from the source objects, and runs beside codehub from the upstream image (ADR 0053).
- **codehub is the registry's token service**, under the Distribution token authentication specification (ADR 0053). Its token is the authorisation decision's answer, signed for the registry. It is never accepted by codehub itself, so codehub stays a resource server (`access.md`).
- **The token endpoint** is `GET /v1/registry/token`, in the user API. `interfaces.md` records its contract.
- **Image names are `<org>/<repo>/<name>`.** A push or pull is the action `image_push` or `image_pull` on that repository, decided as any action is (`access.md`). Whatever cannot be decided, such as an unknown name, a deleted repository or the catalogue, is granted nothing, and is answered as a denial.
- **`delete` is granted where `image_push` is allowed,** asked as `image_push`; the registry runs with `storage.delete.enabled` (ADR 0073), without which Distribution answers a manifest delete 405 `UNSUPPORTED`. The image's own default configuration enables it, so every deployment states it. Deleting by tag removes the tag only; the manifest goes when it is deleted by digest or collected.
- **A repository's purge removes its images** (`tenancy.md`): codehub issues itself a token for the names under `<org>/<repo>/` found through `/v2/_catalog`, deletes every manifest by digest, and removes each name's directory under the registry's storage root, so a reused name finds nothing (ADR 0072, ADR 0073).
- **The registry keeps its images in a bucket of its own** (ADR 0053); the `oci/` namespace of codehub's bucket is held for it, unused until a registry adapter stores there (ADR 0088).
- **The registry is garbage-collected weekly by a chart CronJob** that sets the Deployment read-only, runs `registry garbage-collect --delete-untagged`, and sets it writable again; pushes are refused during the window, and an image pushed by digest only is removed (ADR 0073). A multi-platform image pushed by tag survives with each of its platforms. The CronJob sets `REGISTRY_STORAGE_MAINTENANCE_READONLY={enabled: true}`, the whole map: Distribution v3.1.2 ignores `REGISTRY_STORAGE_MAINTENANCE_READONLY_ENABLED`. Its service account may get, list, watch and patch the registry's Deployment and nothing else.
- **A push needs both grants.** Distribution asks for `pull` as well as `push` of every push, so a person holding `image_push` and not `image_pull` gets a token granting `push` and cannot complete one; the check environment's registry stores blobs through itself (`storage.redirect.disable`), because its redirect would name the object store by its compose name.
- **The signing key** is ES256. Distribution trusts it through a JWKS file that the deployment derives from the key; Distribution v3.1.2 starts and answers its 401 challenge with `auth.token.jwks` and `signingalgorithms: [ES256]` set and no `rootcertbundle`, so no certificate is derived (ADR 0053's open question, settled on the running registry in the pull request of #284). A key is rotated by trusting both keys first, then switching the signer (ADR 0053).
- **The token endpoint is off unless it is configured.** `CODEHUB_REGISTRY_ISSUER` (the token's `iss`, the registry's `auth.token.issuer`), `CODEHUB_REGISTRY_SERVICE` (its `aud`, `auth.token.service`), `CODEHUB_REGISTRY_KEY_FILE` (the PEM PKCS#8 P-256 key) and `CODEHUB_REGISTRY_KEY_ID` (the `kid` the JWKS names) are all given or none. With none the route answers 404, with some the server stops at start naming the missing one, and a key that is not an ES256 key stops it too. The role subcommands that serve the user API (`api`, `all`) read the settings, and `runner-api` does not.
- **The token** lasts 300 seconds and carries `access` for the scopes asked, at most 16 of them: the actions `pull`, `push` and `delete` the caller is allowed, and none for a scope that is malformed, names an unknown repository or asks for anything else. The decision port is asked at most twice per request, once for `image_pull` and once for `image_push`, over every repository named. A request for another service is a 400. The credential is a bearer token or Basic credentials whose password is a codehub token; the 401 challenges with `Basic realm="codehub"`, and a method other than GET is a 405 with `Allow: GET`, which sends the Docker client's OAuth2 `POST` back to `GET`.
- **The check environment** runs the registry as the compose profile `registry` (`make e2e`): Distribution v3.1.2 pinned by digest, storing in the bucket `CODEHUB_TEST_REGISTRY_BUCKET` of the check object store, configured by `dev/registry/config.yml` and `REGISTRY_*` variables, trusting the JWKS the e2e harness `e2e-stack` (`e2e/src/main.rs`) writes with the signing key.

## Rationale

- One access model: the grants and the decision point that govern source govern images (ADR 0053).
- Distribution is a maintained, conformance-tested implementation of the OCI Distribution API. It keeps no state besides its storage, so it scales by replicas (ADR 0053).
- A separate bucket keeps the registry's garbage collection away from codehub's objects (ADR 0053).
- Deletion under `image_push` because overwriting a tag destroys as much; collection in a read-only window because Distribution's documentation requires it; images removed by the purge through the API rather than by keying the registry by id, which would change every image name (ADR 0072, ADR 0073).

## Open questions

- **Image events.** Distribution's notifications could start a check when an image is pushed. Recommendation: not until a repository asks for an image-triggered check.
