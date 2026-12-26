# ADR 0120: The directory beside the five systems is the organisation system, and its schema and module are `organisation`

> Status: accepted
> Date: 2026-12-23

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0114 names the small part that all five systems use the directory, and ADRs 0115, 0116 and 0117 use that name. In a repository of code, a directory reads as a folder. A user understands "organisation" at once. No code of that part is separated yet, so the name costs no code change.

Alternatives not taken:

- **Keep `directory`.** It goes on reading as a folder, beside the folders the store holds.
- **`tenancy`.** It names how the deployment is divided, not what a user manages.
- **`accounts`.** It names principals and leaves out organisations, repositories' settings and grants.

## Decision

- **The part is named organisation.** Its PostgreSQL schema and its module are `organisation`, singular.

### How it is written

- The system is always "the organisation system". "An organisation" and "the organisation" stay one organisation, a tenant.
- A label in a table or a figure is Organisation.

### What does not change

- What it owns, its boundaries, who reads it and how (ADR 0114, ADR 0117). It is still none of the five.
- A directory that is a folder, the directory of an identity provider or of garam, and the directory changes sent to garam, with their port, setting and adapter.
- The names the code carries now, such as the repository directory, directory purge, directory outbox and principal directory ports.

**What this supersedes:** the name "directory" for that part in ADRs 0114, 0115, 0116 and 0117, and the schema name `directory` in ADR 0114. Nothing else in them.

## Consequences

- The schema is created as `organisation` and the module is added under that name.
- ADRs 0114 to 0117 go on saying "directory"; a reader takes it as the organisation system.
- One word names both a system and a tenant, so a sentence has to say which.
