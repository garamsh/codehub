# ADR 0073: Images are deleted through the registry API by holders of `image_push` and by a repository's purge, and the registry is garbage-collected on a schedule in a read-only window

> Status: accepted; the removal of a name's directory under Distribution's storage root and the scheduled collection in a read-only window superseded by ADR-0097
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0053 grants the registry scope `delete` nothing and leaves deleting images, garbage-collecting the registry's bucket and the images of a deleted repository open. ADR 0072 makes removing a repository's images the first step of its purge. Every tag overwrite leaves an untagged manifest and its blobs in the bucket, which nothing removes.

Distribution's documentation (distribution.github.io/distribution/about/garbage-collection/, read on 2026-12-05) states:
- manifests and layers "can be `deleted` with the registry API", which "removes references to the target and makes them eligible for garbage collection";
- for `registry garbage-collect`, "You should ensure that the registry is in read-only mode or not running at all";
- "The `--delete-untagged` option can be used to delete manifests that are not currently referenced by a tag."

The OCI Distribution Specification v1.1.0 (`spec.md`) defines `DELETE /v2/<name>/manifests/<reference>` and `GET /v2/<name>/tags/list`.

Not taken:
- **A new `image_delete` grant.** A holder of `image_push` can already overwrite every tag (ADR 0053), which destroys as much as a deletion does, so a separate grant would guard nothing more.
- **Garbage collection while the registry takes writes.** The documentation above rules it out: a blob uploaded during the mark can be swept.
- **Removing a repository's images only by deleting its storage path.** It is the storage driver's layout and not an API, and leaves the manifests' blobs to the next collection either way.
- **A registry with online collection (Zot, Harbor).** ADR 0053 chose Distribution; collection alone does not outweigh what it chose it for.

## Decision

1. **The scope `delete` is granted where `image_push` is allowed**, asked of the decision port as `image_push`, so a token request asks no third action. The registry runs with deletion enabled (`storage.delete.enabled`); the pull request that enables it confirms on the pinned Distribution v3.1.2 that a manifest delete is refused without it and accepted with it.
2. **A repository's purge removes its images** (ADR 0072):
   1. codehub issues itself a token for the purge, as the token service, with `pull` and `delete` on each image name under `<org>/<repo>/`, found through Distribution's `/v2/_catalog`, never handed to a caller;
   2. it deletes every manifest of each name by digest, found through its tags list;
   3. it removes the name's directory under the registry's storage root in the registry's bucket, so no tag or layer link of the old repository survives into a reused name.
   The blobs are reclaimed by the next collection.
3. **The registry is garbage-collected on a schedule**, weekly by default, by a CronJob in the chart:
   1. it sets the registry's Deployment read-only (`storage.maintenance.readonly.enabled`) and waits for the rollout, through a service account allowed to patch that Deployment only;
   2. it runs `registry garbage-collect --delete-untagged` with the registry's configuration;
   3. it sets the Deployment writable again, whether the collection succeeded or not.
   Pulls go on during the window; a push is refused and is retried by its client or its run. The pull request that adds the CronJob confirms on v3.1.2 that a multi-platform image pushed by tag survives `--delete-untagged`, and drops the flag where it does not.
4. **An image to keep carries a tag.** An image pushed by digest only is removed by the next collection.

## Consequences

- Holders of `image_push` delete images with standard clients (`crane delete`, `regctl`), and untagged images stop accumulating.
- Pushes fail for the length of each collection, once a week by default.
- codehub reaches into the registry's bucket in one place, the purge's removal of a name's directory, which ties it to Distribution's storage layout.
- The CronJob holds a service account that can patch the registry's Deployment.

## Signs the decision was wrong

- Collections grow long enough that the read-only window disturbs pushes that runs depend on.
- An upgrade of Distribution changes its storage layout, and the purge's removal of a name's directory misses or overreaches.
- Organisations ask to let some members push and forbid them to delete.
- An image a run pulls by digest disappears after a collection.
