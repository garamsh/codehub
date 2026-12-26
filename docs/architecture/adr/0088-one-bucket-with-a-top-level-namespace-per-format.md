# ADR 0088: One bucket holds every stored format, each under a top-level namespace

> Status: accepted; the list of namespaces extended by ADR-0113 with `incoming/`
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0023 keyed objects as `<repository id>/<sha256 hex>` at the root of the bucket, and the S3 bundle store wrote a layout at the root of whatever prefix the operator named (ADR 0071). Sources, bundles, images and packages are to share one S3-compatible store (issue #446, "정해진 것", 확장), and the registry formats are to be adapters over the same store (issue #446, 레지스트리). Keys at the root leave a repository id and a format's directory in one space, so a second format could not be added, listed or removed by prefix without reading the other's keys. The layout is fixed before the first operating data, so no stored object moves (issue #447, item 3).

Alternatives not taken:

- **A bucket per format.** Each is one more bucket to create, grant and back up, and the decision is one store.
- **A namespace chosen in configuration.** Two deployments would key the same object differently, and a restore or a tool reading the bucket would have to be told which.
- **Namespacing only the formats added later.** Objects would stay at the root, where a repository id and a format's name share the first segment.

## Decision

- The bucket's first key segment is a namespace naming the format, fixed in the code: `objects/` for source objects, `oci/` for OCI images, `npm/` for npm packages and `bundles/` for repository bundles. A new format takes a new namespace.
- An object's key is `objects/<repository id>/<sha256 hex>`, superseding ADR 0023's `<repository id>/<sha256 hex>`; the rest of ADR 0023 stands.
- An S3 bundle layout named `s3://bucket/prefix` is kept under `bundles/<prefix>/` of that bucket, whichever bucket it is.
- `oci/` and `npm/` are held for the registry adapters, which key under them when they store in the bucket.

## Consequences

- A format is listed, backed up, collected or removed by its namespace alone, and a repository's objects by `objects/<repository id>/`.
- An operator naming a bundle prefix finds the layout one segment deeper, under `bundles/`.
- Objects stored before this change are not found under the new keys; there are none in operation, and no migration is provided.
- The registry still keeps its own bucket until its adapter stores under `oci/`.

## Signs the decision was wrong

- A store the project targets limits listing or lifecycle rules by prefix in a way that a shared bucket makes costly.
- Operators need one format in a store of its own, and the fixed namespace becomes a prefix inside a bucket that holds nothing else.
- A format arrives whose keys cannot be told apart from another's by the first segment alone.
