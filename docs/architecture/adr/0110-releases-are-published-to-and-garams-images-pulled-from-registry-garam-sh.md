# ADR 0110: Releases are published to registry.garam.sh, and garam's images are pulled from it

> Status: accepted
> Date: 2026-12-22

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0061 pushes the chart to `codehub/charts/codehub` in the registry of the images, a tag-immutable ECR repository, with the images' push role. The `release` workflow pushes `codehub/server`, `codehub/runner` and `codehub/ch` there too (ADR 0086), and the `garam-e2e` workflow pulls garam's server and policy images from ECR through an OIDC role. Issue #482 moves both to `registry.garam.sh`, where garam's own release workflows already publish (`.github/workflows/bot-release.yml` in garamsh/garam), and so does every other image the cluster that runs codehub takes.

What the registry gives codehub (issue #482, lead's comment of 2026-12-22):

- **A read account** in the environment `garam-e2e`, which pulls `garam/server` and `garam/policy`.
- **A push account** in the environment `releases`, which only `v*` tags may use. It reads and creates under `codehub/` and nothing else: the registry refuses to overwrite or delete a tag.
- **A front proxy that refuses a request over 100 MB.** `docker push` sends each layer in one request.

Choices considered and not taken:

- **Keep ECR.** The cluster would take codehub's artefacts from a second registry, and the AWS roles would stay for codehub alone.
- **`docker push` straight to the registry.** A layer over 100 MB is refused, and nothing bounds a layer's size.
- **regclient's installer action for regctl**, as garam's workflows install it: the workflow names the action's commit and a regctl release. A download checked against the binary's SHA-256 written in the workflow fixes the content too, where a reviewer reads it.

## Decision

- **A release publishes to `registry.garam.sh`** under the names and tags it used: `codehub/server`, `codehub/runner`, `codehub/ch` and `codehub/charts/codehub`, each tagged with the version. This supersedes ADR 0061's ECR as the registry of the images and the chart; the rest of ADR 0061 stands, and a tag the registry refuses to overwrite is what ADR 0061's tag-immutable repository was.
- **The jobs that push declare the environment `releases`** and log in with its secrets `OCI_REGISTRY_USERNAME` and `OCI_REGISTRY_PASSWORD`, which reach only the login steps and go on standard input, never on a command line. The registry offers no federated credential, so the account is a long-lived password kept in the environment.
- **An image is staged in a registry on the runner and copied on with regctl** in 50 MiB chunks, below the proxy's limit. The copy keeps the manifest, so the digest read back from `registry.garam.sh` is the staged one, and the job fails where they differ. regctl is downloaded at a pinned release and checked against that release's SHA-256 before it runs. The chart is one request well under the limit and goes by `helm push`.
- **`garam-e2e` pulls garam's images from `registry.garam.sh`** with the read account of its environment, each pinned by tag and digest.
- **ADR 0086's "outside ECR"** reads as outside `registry.garam.sh`: a binary on the GitHub release or on crates.io would still publish `ch` apart from the registry that holds codehub's other artefacts and serves them only to an account, so the reason ADR 0086 rejected both stands. Its decision stands too, its "job and role that push" being the job and account above.

## Consequences

- The ECR repositories and the AWS roles of codehub are removed outside this repository once nothing uses them.
- A deployment pulls with a credential for `registry.garam.sh`: the pull Secret's name in the cluster changes (`docs/guide/deployment.md`).
- The push path is first exercised by the next `v*` tag; no other trigger receives the push account.
- The password is rotated by hand in both environments.

## Signs the decision was wrong

- The registry's proxy refuses a chunk regctl sends, or the 100 MB limit moves below 50 MiB.
- `registry.garam.sh` offers a federated credential for GitHub Actions, which would replace the long-lived password.
