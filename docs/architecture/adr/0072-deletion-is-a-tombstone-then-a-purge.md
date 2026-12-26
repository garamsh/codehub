# ADR 0072: Deleting a repository or an organisation leaves a tombstone that can be undone, and a purge after the retention removes everything, its images included

> Status: accepted; the purge's steps extended by ADR-0113
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

Deleting a repository or an organisation is reserved (`tenancy.md`), and so is what the directory-change port emits for it (`access.md`, ADR 0044). Issue #335 asks for it, with what happens to the images of a deleted repository whose name is reused (ADR 0053, `registry.md`). Forces:

- **What a repository holds** is spread over PostgreSQL rows carrying its id, objects under the key prefix `<repository id>/` (ADR 0023), and images named `<org>/<repo>/<name>` in the registry's bucket (ADR 0053). A repository's id is never reused; its name is.
- **Agents act on repositories at the target scale**, so a deletion done by mistake is to be expected, and a bundle (ADR 0071) restores only what landed before its backup.
- **The removal is long**: a repository's objects and rows grow without bound, so it cannot be one request or one transaction.
- **The image names are what clients push and pull,** so the registry cannot be keyed by the id without changing every image name.

Not taken:
- **Deletion in the request.** A request that removes millions of rows and objects outlives every bound of ADR 0055 and leaves a half-removed repository when it fails.
- **Deletion with no way back but a bundle.** A mistake loses what landed since the last backup.
- **Keying the registry by repository id** so a reused name finds no old images. The name in every image reference would change, and the old images would still be stored with nothing to remove them.
- **Freeing the name at deletion.** A repository created under it before the purge would see the old images under its name.

## Decision

1. **Deleting marks the repository deleted, a tombstone,** in one transaction that also writes the deletion to the directory outbox (ADR 0044), cancels its queued jobs and runs, and records when it was deleted and by whom.
   - A deleted repository answers every route as an unknown one does (404), the registry token endpoint grants nothing for it, and the runner API refuses its claims and results.
   - Its name stays held: creating a repository under it is a 409 problem detail naming when the purge is due.
2. **Undeleting during the retention** clears the tombstone and writes the repository's creation to the outbox again. Jobs and runs cancelled at deletion stay cancelled. The retention is a setting, 7 days by default, and 0 purges at the next pass.
3. **A purge after the retention removes the repository** in the `worker` role, one repository at a time under a lease, each step safe to repeat after a crash:
   1. its images, as ADR 0073 says;
   2. every object under `<repository id>/`, through the object store port, in batches;
   3. every row carrying its id, in batches of bounded size;
   4. its own row, which frees the name.

   A purge starts no earlier than 300 seconds after the deletion, so that no registry token issued before it is still valid (ADR 0053).
4. **Deleting an organisation**, which happens only by an explicit call decided as `DeleteOrganisation` and never on inference (ADR 0067), marks it and each repository it holds deleted in one transaction, each repository's deletion written to the outbox and then the organisation's own, in the order ADR 0067 sets. Undeleting it restores the organisation and the repositories deleted with it, not those deleted before. Its name, members, grants and runner registrations are removed after the last of its repositories is purged. While it is deleted, creating it, also on first use in external mode (ADR 0030), is a 409.
5. **Deletion is an action decided as any other.**
   - `DeleteRepository` is asked of the repository, and covers undeleting it; `DeleteOrganisation` is asked of the organisation, and covers undeleting it.
   - In the PostgreSQL mode only an admin of the organisation is allowed either (ADR 0021); no grant includes them.
   - The plain AuthZEN profile names them `delete_repository` and `delete_organisation`, and the GRN profile `codehub:repo.delete` and `codehub:org.delete`. Whether garam's decision point allows them is garam's to settle, as for `codehub:repo.run`.
6. **The API and `ch`.**
   - `DELETE /v1/orgs/{org}/repos/{repo}` and `DELETE /v1/orgs/{org}` answer 200 with when the purge is due; `POST /v1/orgs/{org}/repos/{repo}/undelete` and `POST /v1/orgs/{org}/undelete` answer 200. An undelete of something not deleted, or already purged, is a 404.
   - `ch repo delete`, `ch repo undelete`, `ch org delete` and `ch org undelete` call them.
7. **Bundles are not removed by a purge.** The backups of a purged repository age out under the retention of ADR 0071, after which nothing of it is kept. A purged repository is restored by importing a bundle, under a new id, without its images.

## Consequences

- A mistaken deletion is undone whole within the retention; after it, a bundle restores what landed before its backup.
- A repository's name is free again only after its images, objects and rows are gone, so a new repository under it sees nothing of the old one.
- garam learns of a deletion through the outbox at least once, and of an undeletion as a creation, by the same id.
- The repository directory port gains deletion, undeletion and the purge's listing; the object store port gains removal of a repository's objects; every query that finds a repository by name skips a deleted one.
- Space is held for the retention after a deletion.

## Signs the decision was wrong

- Operators ask for an immediate purge often enough that the retention is set to 0 everywhere.
- A purge of a large repository falls behind the deletions, so tombstones accumulate past their retention.
- A reused name sees an image or object of the repository that held it before.
- garam's decision point needs a deletion it cannot express in these two actions, such as a deletion that must be approved.
