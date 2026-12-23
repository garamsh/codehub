# ADR 0071: A repository bundle is an OCI image layout, backed up as a chain of layers from a snapshot of its refs

> Status: accepted; the entries, the media types and the refs a bundle holds superseded by ADR-0113; a bundle without check results superseded by ADR-0115 for a check's conclusion
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0005 makes a bundle of the changeset log, the objects it references and metadata the one unit of export, backup and import, incremental for backup, and leaves its format, the incremental scheme, the metadata, the consistency of a live backup and encryption open (`tenancy.md`). Issue #335 asks for them. Forces:

- **What is stored.** A changeset is identified by the SHA-256 of its encoding and is held in PostgreSQL; an object is identified by the SHA-256 of its bytes and stored uncompressed under `<repository id>/<sha256 hex>` (ADR 0016, ADR 0023). Both are immutable. Trees, file-version nodes and blame are derived (ADR 0011).
- **The log has no sequence number.** `main` moves by compare-and-swap, a landing re-parents onto it and a revert is a new changeset, so `main`'s first-parent chain only grows while the database is not restored to an earlier point (ADR 0012, ADR 0035, ADR 0036).
- **Whole-deployment recovery exists apart from bundles.** aurora copies the object-store buckets nightly (garamsh/aurora#839, closed) and the restore order beside a PostgreSQL backup is `operations.md`'s. A bundle is what moves or restores one repository without the rest.
- **The task asks for a widely used, verified format** over one invented here.

The OCI Image Format Specification v1.1.0, read on 2026-12-05, defines what this needs:
- an image layout of `oci-layout`, `index.json` and `blobs/<alg>/<encoded>`, whose content "MUST match the digest" (`image-layout.md`), with any number of manifests in `index.json`, each named by the annotation `org.opencontainers.image.ref.name`;
- a manifest whose config may take a media type of its own registered under RFC 6838, and whose consumers "MUST NOT attempt to parse the referenced content if this media type is unknown" (`manifest.md`);
- `+zstd` layers, a tar compressed with zstd (`layer.md`).

The same layout is what registries serve, what `oras`, `skopeo` and `crane` copy, and what ocicrypt's consumers (containerd imgcrypt, cri-o, skopeo, per the ocicrypt README read the same day) encrypt layer by layer.

Not taken:
- **A tar archive of log segments and objects.** One file per bundle cannot take an increment without being rewritten, and is a format of this project's own.
- **A directory of files in a layout of this project's own** (`tenancy.md`'s recommendation). It is the OCI layout without the verification, the tools and the registry transport.
- **A backup tool's repository (restic, Kopia, Borg).** Incremental, deduplicated and encrypted, but its repository is that tool's, not a format an importer reads, so export and backup would differ, which ADR 0005 rules out.
- **One OCI layer per object.** A manifest grows with the repository, at about 150 bytes a descriptor, and registries cap a manifest's size.
- **A manifest diff of object hashes as the incremental scheme.** It lists the whole repository to find what changed.

## Decision

1. **A bundle is an OCI image layout** (image-spec v1.1.0) holding the bundles of one repository.
   - Each bundle is one image manifest in `index.json`, named `backup-<UTC time>` or `export-<UTC time>` (`YYYYMMDDTHHMMSSZ`) by `org.opencontainers.image.ref.name`.
   - The manifest's `artifactType` is `application/vnd.garamsh.codehub.bundle.v1`, its config's media type `application/vnd.garamsh.codehub.bundle.config.v1+json`, and each layer's `application/vnd.garamsh.codehub.bundle.layer.v1.tar+zstd`: a tar compressed with zstd, as `layer.md` defines `+zstd`, named for this project so that no tool unpacks it as a filesystem.
2. **A layer is a tar of entries named by address.**
   - `objects/<sha256 hex>` holds an object's bytes, and `changesets/<sha256 hex>` a changeset's encoding (ADR 0016).
   - Objects come first, then changesets, each changeset after its parents, so an importer applies the tar in one pass.
   - A layer's entries stay under 1 GiB before compression, so it is written and retried piece by piece; an object larger than that takes a layer of its own.
3. **The config is the metadata**, JSON:
   - `organisation` and `repository`, the names; `repositoryId`, the source's id, which an importer does not reuse (a repository's id is never reused);
   - `refs`, each name the bundle holds (`main`, `last-green`) to its changeset's hex address;
   - `base`, the `refs` of the bundle this one is an increment of, or null for a full bundle;
   - `createdAt` (RFC 3339) and `codehubVersion`.
4. **A bundle holds the changesets reachable from its refs through every parent, and the objects their deltas name.** It holds no derived data, draft, run, job, check result, cache ref, grant, member or runner: the first is rebuilt on import, caches and results are rebuilt by running again, drafts and runs are a principal's work in progress, and access belongs to the organisation and its decision point. The objects a repository's changesets name are in the bundle whatever store holds them, so a repository restores without data from outside it, whichever way the base layer is later composed.
5. **A backup is a snapshot of the refs.** It reads the refs once, then only immutable rows and objects, so it takes no lock and landing goes on. An object a changeset names that is missing fails the backup.
6. **A backup is an increment where it can be.**
   - Its base is the newest bundle in the layout. Where that bundle's `main` is on the current `main`'s first-parent chain, the new manifest lists the base's layers and adds layers of the changesets reachable from the current refs and not from the base's, with every object they name, an object an earlier layer holds included. An importer skips an object already written.
   - Otherwise, or where the base is 30 increments from a full bundle (a setting), the backup is full.
   - A backup with nothing new writes no manifest.
7. **Integrity is the layout's, and confidentiality the destination's.**
   - Every blob is checked against its digest, and every entry against its name, on import and when a backup reads its base. A mismatch refuses the import.
   - codehub does not encrypt bundles: the destination holds them encrypted at rest, as the object store holds the objects (an S3 bucket's server-side encryption, an encrypted volume). A layout copied off-site may be encrypted with ocicrypt's tools; nothing in the format stands in the way.
8. **Versioning.** A field an older importer may ignore is added within v1; an importer ignores fields it does not know. A change an older importer would misread takes `v2` in both media types, and an importer refuses a media type it does not know.
9. **Where bundles are written: one layout per repository**, at `<destination>/<repository id>/` for backups, under a destination the operator configures: a filesystem directory, or a prefix of an S3-compatible bucket holding the same files as keys. An export is written to a layout the operator names. Blobs are written before `index.json`, which is replaced whole, so a reader sees a bundle complete or not at all.
10. **Who runs what.**
    - Backups run in the `worker` role (ADR 0052) on a schedule, daily by default, one at a time per repository under a lease in the metadata store, where a backup destination is configured.
    - `codehub bundle export`, `codehub bundle import` and `codehub bundle backup` are operator subcommands of the server binary, reaching PostgreSQL and the object store as the roles do; they are not routes of the API.
    - An import creates a new repository under the name given, which must be free, with a new id. It is hidden until the import has written every object and changeset, derived the eager data and set the refs, and is then visible in one step; an import that fails leaves it to be purged as a deleted repository is (ADR 0072).
11. **Retention.** A bundle older than the retention (30 days by default) is removed from `index.json`, and then every blob no remaining manifest names. The newest bundle of an existing repository is kept whatever its age; the layout of a purged repository ages out like any other.

## Consequences

- A repository is moved between deployments by export and import, and restored by importing a backup, with one reader.
- An increment grows with what landed since the base, plus objects named again by a revert or a change back.
- The layout is readable without codehub: `tar --zstd` lists a layer, and the digests verify with any OCI tool.
- A restore loses grants, open drafts, runs, check results and caches; grants are entered again and checks run again.
- A database restored to an earlier point makes the next backup full, since the base's `main` is no longer on the chain.
- Images are not in a bundle; they are the registry bucket's (ADR 0053).
- Builds: the bundle library and its two destinations, the three subcommands, the scheduled backup with retention, and an import that derives eager data as landing does.

## Signs the decision was wrong

- A restore from a bundle misses a changeset that landed before the backup's snapshot.
- Increments grow with the repository's size rather than with what changed.
- Operators keep grants or drafts outside codehub to restore them beside a bundle.
- Importing a large repository is dominated by deriving trees, and a bundle carrying them would be faster to restore than to rebuild.
- A destination requires codehub to encrypt, and ocicrypt's tools do not serve it.
