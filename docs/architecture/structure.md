# Structure

The hexagonal structure of the system: what the unit is, what may reference what, and when a new port is earned.

## Current decisions

- **The system is a hexagon.** The inside is the application, the subject matter and the decisions made over it, and it names no technology. The outside is adapters, one per technology.
- **The implementation language is Rust** (ADR 0002). The package and file names a unit takes in Rust are spelled in `docs/convention/stack-rust.md`.

### Boundaries and dependency direction

- **The port is the unit.** One port per conversation with the outside, named for that conversation and never for the technology serving it.
- **Dependencies point inward.** An adapter references the application; the application references no adapter. A technology's name inside the application — a framework type, a driver, a wire format, a table — is a defect, even where the language permits it.
- **Every crossing goes through a port.** A driving adapter reaches the application only through a port; the application reaches the outside only through a port an adapter implements. Something outside reached from the inside without a port is a defect even where the call compiles.
- **A port is declared in the application's terms.** Its operations and the types crossing it are the application's, and converting them to and from the technology's is the adapter's work. A type belonging to the technology in a port's signature puts the outside inside.
- **An adapter's only counterpart is its port.** One adapter calling another carries application work outside, where no port names it and no substitute stands in for it.
- **A new port is earned** by a conversation whose technology can be replaced without the application changing, and which the application can name without naming that technology. Cockburn's statement expects two or more adapters on a port — the real technology, and one for a test harness (*Hexagonal architecture*, 2005) — so a port with a single adapter that nothing substitutes is indirection.
- **Whether the inside is itself partitioned is contested.** Cockburn's statement leaves it undivided. Later readings built on it — Jeffrey Palermo's Onion Architecture (2008), and Robert C. Martin's *Clean Architecture* (2017), which names hexagonal among its sources — divide it into concentric rings with the subject matter innermost and every reference pointing inward. A project takes one, records which, and under the second a reference pointing outward from an inner ring is a defect. This project takes the ringed reading (ADR 0014); its rings follow.

### Rings inside the application

- **The application has two rings.** The inner domain ring holds the object model, deltas, merge and derivation. The application ring around it holds the use cases and the ports.
- **The domain ring is pure.** It performs no I/O and reaches no port; what it needs from outside is passed to it as a value by a use case, and what it produces is returned to one.
- **Every reference points inward.** The application ring references the domain ring; a reference pointing outward from the domain ring — to a use case, a port, or anything outside the application — is a defect, even where the language permits it.
- **Each ring is divided one level down by system** (ADR 0114, ADR 0120, `systems.md`): the store, workspaces, checks, the index and the organisation system, beside registry, and the ledger's part that `app` still holds until the `ledger` crate takes it over (#508). A system's modules name another's domain and ports only where it may call that system, every system may name the organisation system and the plain values a content address and a path are, and no module calls another system's use case. A test fails where a module does otherwise and the crossing is not listed with the slice that removes it. A module goes in the system that owns what it does; a module every system uses, with no owner, stays undivided.
- **Ports wait; the domain ring does not.** A port's operations may suspend while the outside answers, and a use case waits on them; a domain function runs to completion on the values passed to it (ADR 0018).

### Shape rules every project carries

- **The application has one composition site.** It is the one place that constructs concrete implementations, and it decides which implementation each declared abstraction receives.
- **Every other unit receives what it depends on and constructs none of it**, whatever the shape makes the unit — a domain, a layer, or an adapter.
- **The composition site stays thin.** It constructs and passes; it decides nothing else.

## Built

- **The application** is `crates/app`: the domain ring under `src/domain/`, the ports under `src/port/driving/` and `src/port/driven/`, and the use cases under `src/use_case/`, each holding one directory per system (`checks`, `index`, `ledger`, `organisation`, `registry`, `store`, `workspaces`); `src/use_case/assembly.rs` and `src/use_case/environment.rs` serve every system and stay at its root.
- **The test of the systems' boundaries** (ADR 0114): `crates/app/tests/systems.rs` reads every path `app`'s sources name, and `crates/adapter-postgres/tests/systems.rs` the tables the SQL of each system's adapters names, from `src/<system>/`. Each holds the crossings that exist now, each with the slice that removes it, fails on one not listed and on a listed one that is gone, and carries a violation of each kind it catches.
- **Ports are shared trait objects through `async-trait`** (ADR 0050), as in `crates/app/src/port/driven/store/object_store.rs`.
- **The adapters are the crates `crates/adapter-*`**: AuthZEN in the plain profile, a filesystem, garam (the `grn` profile and its directory changes, optional behind the `codehub` package's `garam` feature, ADR 0106), Git's packs and `git-upload-pack` (no port yet), GitHub Actions workflows, HTTP, introspection, in-memory, the job identity token's JWT, an OCI image layout, OIDC, PostgreSQL, the registry's token, S3, TOML and zot.
- **The ledger is a crate of its own**, `crates/ledger` (ADR 0114): its domain ring under `src/domain/` and its port under `src/port/driven/`, naming no crate of another system. Its adapters are modules of `adapter-postgres` and `adapter-memory`. It has no use case yet, since nothing calls it.
- **The runner's core is the crate `runner`** (`crates/runner`): its loop and its two ports, the job source and the executor driver, which name no server and no backend. The drivers are crates of their own beside it, `crates/driver-host` and `crates/driver-kubernetes` (issue #447 item 17), and the HTTP job source is in `codehub-runner`.
- **The login module's hexagon** (ADR 0108): its inside is `crates/login`, with the provider's domain, ports and use cases under the concern `provider`, the people's under the concern `people` and the passkeys' under the concern `passkey`, and its adapters are `crates/login-adapter-postgres` and `crates/login-adapter-memory`. None of them names `app` or a core adapter, and no crate of the core names them.
- **The composition sites** are `crates/codehub/src/lib.rs` for the server, with the login module's in `crates/codehub/src/login_role.rs` (its adapters `crates/login-adapter-http` and `crates/login-adapter-jwt` beside those above, sharing `jwt-signer` with the core), `crates/codehub-runner/src/lib.rs` for the runner and `crates/actions-to-checks/src/lib.rs` for the workflow converter (ADR 0104).

## Decided, not built

- **The ledger's use cases in `crates/ledger`** (ADR 0114), and the crossings the tests of the systems list, removed by the slices they name.

## Rationale

- Hexagonal structure was chosen in ADR 0001; the signs that it was wrong are recorded there.
- Rust as implementation language is recorded in ADR 0002.
- The partition of the application into a domain ring and an application ring is recorded in ADR 0014, with the reason and the signs that it was wrong.
- Asynchronous ports and the synchronous domain ring are recorded in ADR 0018. ADR 0050 supersedes its static dispatch: ports are held as shared trait objects through `async-trait`, because the first two of ADR 0018's signs held. Both ADRs record the alternatives not taken and the signs that they were wrong.
- The ledger as a crate, so that the compiler shows what a landing needs, and the other systems as modules under a test until they move out: ADR 0114.
- The login module as a hexagon of its own, over its use cases inside `crates/app`, so the core contains none of its code and the two meet only over OIDC: ADR 0108.

## Open questions

- None.
