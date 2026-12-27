# Tenancy

How the system is divided into organisations and repositories, and how a repository is exported, backed up and imported.

## Current decisions

### Tenancy

- **An organisation contains repositories** (ADR 0004; the term "repository" is ADR 0020, which replaces "workspace" in ADR 0004 and ADR 0005).
- **One repository is one codebase**, with one commit log (`docs/architecture/source-control.md`).
- **An organisation holds a base layer** that its repositories share.
- **Target scale** is hundreds of concurrent agents.
- **A repository sets no limit on concurrent landings.** Each server process passes the landings of one repository one at a time, in arrival order, and does not bound how many wait (ADR 0039, `source-control.md`).
- **Tenancy scopes every port that reaches stored data**: a request names its repository and, through it, its organisation.
- **Organisation roles and path grants** are decided in ADR 0021 and described in `docs/architecture/access.md`. codehub owns organisations and repositories as tenancy containers; codehub depends on the standards and on no outside service's model (ADR 0028), except garam's names and entity feed in the AuthZEN `grn` profile (ADR 0043, ADR 0044).
- **Organisation names are shared with an outside layer with no mapping table** (ADR 0028). The name is the key on both sides, so an organisation is not renamed on one side alone. A repository is named by its name, except in the `grn` profile, which names it by its id (ADR 0043).
- **In external authorisation mode an organisation is created on first use** when the decision point allows `CreateOrganisation`, and is not created when it denies; no admin grant is written (ADR 0030). In every mode, repository creation is written to an outbox in the repository's transaction and delivered at least once through the directory-change port; creating a repository waits a bounded time for delivery and answers 201 either way (ADR 0044). Organisation creation is reported at most once to the in-process adapter (ADR 0030). A deletion is written to the same outbox and an undeletion as a creation (ADR 0072); an organisation is deleted only by an explicit call the decision port allows as `DeleteOrganisation`, never on inference, and its deletion is reported after each of its repositories' (ADR 0067).
- **A repository has an id that is never reused**, the identity column of its row. The GRN profile names a repository by it (ADR 0043).
- **A repository has a description**, one line of at most 350 characters with no control character, empty until set, kept on its row and set at its creation or later by its admin (issue #592, `access.md`). Listing the organisations a caller sees and the repositories of one it may read is `access.md`'s and `interfaces.md`'s.
- **The organisation system's data and the metadata are in one shared PostgreSQL schema** with a repository identifier on every row below those of the organisation system (ADR 0022).
- Authentication and authorisation of people, agents and runners are outside this document (`docs/architecture/access.md`).

### Export and backup

- **Export, backup and import are per repository** (ADR 0005).
- **The unit is a bundle** of the commit log, the objects it references, and metadata.
- **A bundle is an OCI image layout** (image-spec v1.1.0) holding one repository's bundles, each a manifest with artifact type `application/vnd.garamsh.codehub.bundle.v2`; its config is the metadata and its layers are zstd tars of `blob/<name>`, `tree/<name>`, `commit/<name>` and `tag/<name>` entries in that order, each an object's bytes under its Git name, each layer under 1 GiB before compression (ADR 0071, ADR 0113). A `v1` bundle is refused.
- **The metadata** is the organisation and repository names, the source's id, its object format, every ref it has by name and digest with the folder a release ref names, the base's refs for an increment, the time and the codehub version; a field an older importer may ignore keeps the version, and anything else takes the next (ADR 0071).
- **A bundle holds the commits reachable from its refs and the objects their folders reach**, whatever store holds them, with the ledger's record of changes, statements and moves (ADR 0115), and no derived data, draft, run, job, cache ref, grant, member or runner (ADR 0071). Of a check it holds the conclusion and digests, as a statement. Derived data is rebuildable (`docs/architecture/source-control.md`); which other data is derived is stated by the document that owns it (`docs/architecture/execution.md`).
- **A backup is a snapshot of the refs**, read once, and then of immutable rows and objects only, so landing goes on (ADR 0071).
- **Backup is incremental**: onto the newest bundle while its `main` is on the current `main`'s first-parent chain, adding the commits reachable from the current refs and not from the base's with the objects they reach; full otherwise, or every 30 increments (ADR 0071).
- **Integrity is the layout's digests and the entries' names, checked on import; confidentiality is the destination's encryption at rest.** codehub does not encrypt bundles (ADR 0071).
- **Backups run in the `worker` role**, daily by default, into `<destination>/<repository id>/` on a filesystem or an S3-compatible prefix, the latter kept under the bucket's `bundles/` (ADR 0088); `codehub bundle export|import|backup` are operator subcommands; bundles older than 30 days are pruned, keeping an existing repository's newest (ADR 0071). A backup and a prune stop once their lease is lost, write the index only over the one they read, and leave a blob no bundle names for a day; each backup records its installation (`installation`), and a layout holding another installation's backups is neither written nor pruned.
- **Import reads the same bundle** and creates a new repository with a new id, hidden until it is complete (ADR 0071). A deletion does not reach a hidden repository, and one whose organisation is deleted meanwhile is not revealed.
- **A hidden repository that will not be revealed is purged**: with its organisation, or once its import is abandoned, having recorded no progress for `CODEHUB_ABANDONED_IMPORT_DAYS`, 7 by default. An import records progress when it creates the repository and before each layer, which is how it holds the repository; a purge that has claimed it refuses further progress and its reveal. A single layer that takes longer than the setting therefore ends its import.

### Deletion

- **Deleting a repository or an organisation leaves a tombstone** in one transaction with its outbox entries: it answers as unknown, its jobs and runs are cancelled, and its name stays held (ADR 0072).
- **It is undone within the retention**, 7 days by default, by an undelete, which is written to the outbox as a creation (ADR 0072).
- **After the retention the `worker` purges it**: its images (`registry.md`), its objects under `objects/<repository id>/` and `incoming/<repository id>/` (ADR 0088, ADR 0113), closing the store to late writes first and looking again an hour or `CODEHUB_GRANT_EXPIRY_SECONDS` later, whichever is longer (issue #502), its npm tarballs under `npm/<repository id>/` (ADR 0109), its rows, then its own row, which frees the name; no earlier than 300 seconds after the deletion (ADR 0072, ADR 0073). Each pass first checks that the object store is marked as this installation's, with a stamp the database records and no more repository ids than the database has handed out; otherwise it claims and removes nothing (issue #468, `docs/guide/deployment.md`). The directory outbox keeps the deletion until it is delivered, and principals stay, since a person may belong to other organisations.
- **An organisation is deleted only by an explicit call decided as `DeleteOrganisation`**, never on inference (ADR 0067). **Its deletion covers its repositories**, each reported before the organisation's own; its undeletion restores those deleted with it; its members, grants and runners go after its last repository is purged (ADR 0072).
- **Bundles outlive a purge** until their retention, and restore a purged repository under a new id without its images (ADR 0071, ADR 0072).

### Mapping onto the hexagon

- **Repository directory** — create, look up, delete and undelete organisations and repositories, writing each repository change to the outbox in the same transaction (ADR 0044, ADR 0072). Its storage is the metadata database, which is PostgreSQL (ADR 0013, `source-control.md` §Current decisions).
- **Directory purge** — claim under a lease what is due, a deletion past its retention or an abandoned import, and remove its rows; a claimed deletion can no longer be undeleted, by the previous version during a rollout either, which a check constraint refuses. Each claim has a token of its own, without which nothing is renewed or removed. A renewal writes the expiry by the database's clock, not the worker's, so a worker whose clock stood still cannot write one already past and hold on while another claims it again. Adapter: PostgreSQL.
- **Object store** — removes a repository's objects a bounded number at a time (`source-control.md`).
- **Repository images** — remove everything a registry holds under a repository, naming no format (`registry.md`). A registry knows no claim, so the purge tells it how long the name is still held, counted from its last renewal, and no removal is sent that could outlast that.
- **Bundle store** — write and read the blobs and `index.json` of an OCI image layout at a destination chosen by the operator. Adapters: a filesystem directory and a prefix of an S3-compatible bucket, kept under its `bundles/` namespace (ADR 0071, ADR 0088).
- **Bundle format** — encode and decode the layout's layers, config, manifest and index. Adapter: `crates/adapter-oci-layout`.
- **Export and import** are the use cases over these two ports. Import creates the repository through the repository directory's hidden creation and makes it visible with its outbox entry in one transaction.
- **Bundle destination** — the layout of each repository, `<repository id>/` under the backup destination. Adapters: as the bundle store's.
- **Backup schedule** — when each repository's layout is next due, claimed by one worker at a time under a lease with a token of its own, and where its repository stands: visible, deleted, or purged. A layout's row outlives its repository's, so a purged repository's layout ages out whole. Adapters: PostgreSQL (`repository_backups`, and the one-row `installation` its backups record) and in memory.

## Built

- **Organisations and repositories** are created, deleted to a tombstone that holds the name, and undeleted, through `/v1/orgs/…` (`crates/adapter-http/src/lib.rs`) and `crates/app/src/use_case/organisation/repositories.rs`; the retention is `CODEHUB_DELETION_RETENTION_SECONDS`, 7 days by default (`crates/app/src/domain/organisation/deletion.rs`).
- **The repository directory** in PostgreSQL (`crates/adapter-postgres/src/organisation/repository_directory.rs`) and in memory; a repository's id is the identity column of its row (`crates/adapter-postgres/migrations/0001_initial.sql`), and its description a column of it (`0051_repository_descriptions.sql`). The listings read it a window at a time in name order (`crates/app/src/use_case/organisation/repositories.rs`), and the repository list adds each one's `main` (`crates/app/src/use_case/workspaces/repository_list.rs`).
- **The directory outbox and its relay** (`crates/adapter-postgres/src/organisation/directory_outbox.rs`, `crates/app/src/use_case/organisation/relay.rs`), run by the `worker`, delivering through the no-op adapter, the in-memory one or garam's (`crates/adapter-garam`, with the `codehub` package's `garam` feature, `garam.md`).
- **Export and import of a full bundle**: `codehub bundle export|import` (`crates/codehub/src/bundle.rs`) over `crates/app/src/use_case/organisation/export_bundle.rs` and `crates/app/src/use_case/organisation/import_bundle.rs`, the layout in `crates/adapter-oci-layout`, and the bundle stores in `crates/adapter-filesystem` and `crates/adapter-s3/src/bundle_store.rs`, the latter under `bundles/`.
- **Backup**: the `worker`'s schedule (`crates/app/src/use_case/organisation/backups.rs`, daily by default, `--backup-*`) and `codehub bundle backup`, each under the schedule's lease (`crates/adapter-postgres/src/organisation/backup_schedule.rs`); a backup is an increment onto the newest bundle or full (`backup_bundle.rs`), and a layout is pruned of bundles past their retention, an existing repository's newest bundle that imports kept, nothing pruned where none imports, and a purged one's emptied; a bundle missing its manifest is taken out of the index and one that does not decode kept with every blob of its layout (`prune_bundles.rs`).
- **The store's owner** (`crates/app/src/use_case/organisation/ownership.rs`): the mark at `installation/mark.json` compared with the `installation` row, its stamps (migration `0044_installation_stamps.sql`) and the repositories' id sequence, each check holding an advisory lock, writing by conditional PUT a new stamp, or again the one a check cut short proposed (`crates/adapter-s3/src/store_marker.rs`, `crates/adapter-postgres/src/organisation/installation.rs`); `codehub bucket claim` for a store marked by no one, and `--take-over` for one the database does not agree with.
- **The purge** (`crates/app/src/use_case/organisation/purge.rs`), run by the `worker`: a repository's images, its objects under `objects/` and `incoming/`, its npm tarballs and its rows in batches, then, at a second look an hour or `CODEHUB_GRANT_EXPIRY_SECONDS` later, whichever is longer, the same again for what arrived late and last its own row (`purge_looked_at`, migration `0049_content_holds.sql`), then an organisation's rows after its last repository (`crates/adapter-postgres/src/organisation/directory_purge.rs`); an abandoned import is purged the same way.

## Decided, not built

- **The `v2` bundle** of Git objects with every ref (ADR 0113). The code writes and reads `v1`, with `main` and `last-green` only.
- **The organisation's base layer** (ADR 0004). The first release uses none, so how it composes with a repository and where its objects are stored are not asked until one is built (issue #447 item 15).
- **The organisation system as a part of its own** that the five systems use through a copy, in its own schema, `organisation` (ADR 0114, ADR 0120): deleting a repository hides it there, and each system removes its own data before the name is freed. The code removes every row in one purge.
- **The ledger's record in a bundle** (ADR 0115).
- **A repository's description in its bundle** (issue #626): a bundle does not carry it, so an import starts with the empty description.
- **Closing the store to late writes before a purge** (ADR 0113), which comes with the store's schema (`source-control.md`). Until then the second look alone removes what a write left after the first.

## Rationale

- The tenancy model and its signs of being wrong are in ADR 0004.
- Roles, grants and the ownership of the containers: ADR 0021. The shared schema: ADR 0022.
- Shared organisation names, lazy creation in external mode and the directory-change port: ADR 0028 and ADR 0030; the outbox and at-least-once delivery of repository changes: ADR 0044.
- The term "repository" for what ADR 0004 and ADR 0005 call a workspace is in ADR 0020.
- The bundle as the one unit for export, backup and import is in ADR 0005. The OCI image layout as its format, over a tar or a layout of the project's own, a backup tool's repository, a layer per object and a manifest diff: ADR 0071. Its entries as Git objects and its refs: ADR 0113.
- The tombstone, the retention and the purge, over deletion in the request, no undelete, the registry keyed by id and freeing the name at once: ADR 0072.
- No limit on concurrent landings, and the gate in each process instead of a lock across replicas: ADR 0039, measured in `docs/guide/scale-baseline.md`.
- Lazily created organisation names accepted as the decision point allows them, and an organisation deleted only by an explicit decided call: ADR 0067.
- The organisation system apart from the ledger, because it spans repositories and the ledger is to be divided by them: ADR 0114.

## Open questions

- None.
