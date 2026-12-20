# ADR 0097: codehub is the registry's skeleton, with one access model and the source's object store, and formats attach as adapters: OCI through zot, npm built in

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0053 put container images in CNCF Distribution, in a bucket of its own, with codehub as its token service; ADR 0073 added deletion under `image_push`, the purge's removal of a name's directory in Distribution's storage, and a weekly collection in a read-only window. Only OCI images are served, and Distribution's storage layout is reached into from codehub.

Issue #446 ("정해진 것", 레지스트리) decides otherwise: codehub is the skeleton, with one access model and the same object store as the source; formats attach as adapters; OCI is fronted by zot at first and npm is built directly; outside registries are joined by proxy; and ADR 0053 and ADR 0073 are superseded. Issue #446 (확장) keeps every format in one S3-compatible store, and issue #447 (item 3) gives each format a top-level namespace of the bucket, `oci/` and `npm/` among them. Issue #447 (item 6) settles how zot runs, and item 14 the npm and OCI names.

Alternatives not taken:

- **Keeping Distribution in its own bucket.** A second format would need a second product with its own storage, and codehub would keep reaching into each one's layout.
- **A registry product with its own users** (ADR 0053's rejection stands). It is a second access model.
- **Building OCI into codehub first.** zot serves the OCI Distribution API now; codehub's own OCI adapter comes later, for deduplication across repositories (issue #447, item 6).
- **A remote cache database for zot** (DynamoDB- or Redis-like). It is a new stateful store, which issue #447 (item 6) excludes.

## Decision

**The skeleton**
- The registry's skeleton is codehub: one access model, the grants and decision point that govern source (ADR 0021, ADR 0030), and one S3-compatible store, the source's.
- The application has a port that knows no format; each format is an adapter behind it (issue #446, bundle O).
- Each format stores under its namespace of the one bucket: OCI under `oci/`, npm under `npm/` (issue #447, item 3).
- An outside registry is joined by proxy, under the same access model.

**OCI through zot**
- zot fronts OCI at first. It runs with no stateful store of its own and no remote cache database, without state, storing under `oci/` of the bucket (issue #447, item 6).
- Deduplication across repositories is left to codehub's own OCI adapter later.
- Whether zot's bearer authentication takes codehub's token service as it stands (ADR 0053's token: `GET /v1/registry/token`, the claims and the ES256 signature), and how its delete and catalogue behave, are checked by an end-to-end test; where zot does not take the token as it is, the zot adapter adapts it (issue #447, item 6).
- Image names stay `<org>/<repo>/<name>`.

**npm built in**
- Each organisation has an npm registry at `/v1/npm/<org>/`, and a package's name is `@<org>/<name>` (issue #447, item 14).
- Publishing records the repository the package belongs to, and is decided as that repository's publish action. Which action that is, and which one reads a package, are not decided here: an open question in `registry.md`, raised on issue #447.

**What this supersedes**
- ADR 0053's CNCF Distribution as the registry, its bucket apart from the source's, its JWKS derived for Distribution and its rotation by restarting Distribution, and "codehub stores nothing for images". Its token service (points 2, 3, 4 and 8, and point 9 but for Distribution's JWKS and its rotation), image names (point 5) and the actions `image_pull` and `image_push` (points 6 and 7) stand.
- ADR 0073's removal of a name's directory under Distribution's storage root and the weekly collection in a read-only window, both of which are Distribution's. Its grant of `delete` under `image_push` and the purge's deletion of every manifest through the registry API stand.

## Consequences

- A new format is an adapter and a namespace, under the access model that already governs source.
- Images and packages share the source's store, so a backup of the bucket holds them, and a format's whole content is removed or listed by its namespace.
- Without a cache database, zot keeps no deduplication across repositories, so a layer pushed to two repositories is stored twice until codehub's own OCI adapter.
- How zot collects what is deleted in a shared bucket replaces the read-only window, and is settled with the end-to-end test.
- The registry crates are renamed for what they are (`adapter-oci` to `adapter-oci-layout`, `adapter-registry-jwt` to `adapter-distribution-token`), and the chart's registry and collection script are tidied (issue #446, bundle O).

## Signs the decision was wrong

- zot cannot run without state on the bucket at the owner's scale, and needs the cache database after all.
- The format-neutral port bends for each format, so every adapter needs a change in it.
- Proxied outside registries need credentials or rules per organisation that one access model cannot express.
