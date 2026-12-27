# Rust — Workspace & Style Conventions

> How a Rust workspace is laid out and where each kind of code belongs:
> toolchain, crates, naming, errors, comments, tests, commands.
>
> Checked against rustc and cargo 1.100.1, clippy 0.1.100 and rustfmt
> 1.11.0, edition 2024. A claim below that names no version holds for
> these.

## Toolchain and workspace

- `rust-toolchain.toml` at the repository root pins the toolchain:
  `[toolchain]` with `channel` an exact release (`"1.100.1"`),
  `profile = "minimal"` and `components = ["rustfmt", "clippy"]`.
  `channel` accepts `stable`, `beta`, `nightly`, a release number or a
  dated nightly; only a release number or a dated one stays put.
- The root `Cargo.toml` is a virtual manifest: `[workspace]` with
  `members = ["crates/*"]` and `resolver = "3"` (a virtual workspace
  has no `package.edition` to infer it from, so cargo requires it).
- Shared settings live once in the root: `[workspace.package]` holds
  `edition = "2024"` and `rust-version`, `[workspace.dependencies]`
  holds every third-party dependency with its version, and
  `[workspace.lints]` holds the lint levels below. A member inherits
  them with `edition.workspace = true`, `rust-version.workspace =
  true`, `dep.workspace = true` and `[lints] workspace = true`.
- `Cargo.lock` is committed, and every entry point passes `--locked`,
  which fails where the lockfile would change instead of rewriting it.

## Crate layout

The workspace holds five kinds of package, all under `crates/`. Its
hexagonal units take these names:

- `crates/app` — the application crate. Its domain ring is
  `src/domain/` and the modules under it. Its application ring is the
  rest of the crate: the use cases, under `src/use_case/`, and the
  ports, under `src/port/driving/` and `src/port/driven/`. Each of
  these four directories holds a module per system of ADR 0114 that
  has code there, `<system>/mod.rs`, which declares the system's
  modules beside it: `src/domain/<system>/<subject>.rs`,
  `src/use_case/<system>/<use case>.rs` and
  `src/port/<direction>/<system>/<conversation>.rs`. The systems are
  `checks`, `index`, `organisation`, `store` and `workspaces`, with
  `registry` beside them and `ledger` for what `app` does for the
  `ledger` crate until that crate takes it over. A module that
  serves every system is `<directory>/<subject>.rs`, beside the
  system modules. A module named as its system is held in that
  system's `mod.rs`, after the system's module declarations, since a
  file `<system>/<system>.rs` repeats its parent's name, which
  `clippy::module_inception` warns of.
  `crates/app/tests/systems.rs` reads the paths the sources name and
  fails where a module names a system its own may not call or another
  system's use case, unless the crossing is on its list with the slice
  that removes it; a new module goes where the test passes, and a
  crossing it needs is a question for the PM, not an entry added to
  the list.
  `src/port/<direction>/<system>/<conversation>.rs` declares one trait,
  named for the conversation; a directory exists once it holds a port.
  The port's error type is declared in the same file. A type that more
  than one port of a direction carries in its signature, and that is
  not pure enough for `src/domain/`, gets a file of its own beside the
  ports of its main user,
  `src/port/<direction>/<system>/<type's subject>.rs`, which declares
  no trait: in one port's file it would make the others import a
  sibling port, and under `src/use_case/` it would make a port depend on
  a use case.
- `crates/adapter-<technology>` — one crate per technology, named for
  it (`adapter-postgres`, `adapter-http`). One module per port it
  implements, `src/<conversation>.rs`. `adapter-postgres` divides
  them by system as `app` does, `src/<system>/<conversation>.rs`,
  with a module every system uses at `src/<subject>.rs`, and
  `crates/adapter-postgres/tests/systems.rs` fails where a system's
  SQL names another's table or schema and the crossing is not on its
  list. `crates/adapter-memory` holds
  the in-process implementations of the driven ports that tests
  substitute.
- `crates/<binary>` — one package per shipped binary, named as the
  binary is installed (`ch`). It is both a library and a binary:
  `src/lib.rs` holds the composition site, the function that builds the
  adapters and passes them to the application, and `src/main.rs` only
  calls it. A binary-only package cannot be reached from `tests/`, so a
  test that wires the shipped graph calls that function.
- `crates/<library>` — a library holding technology code that more
  than one adapter needs and no port names, such as an OAuth client
  (`oauth-client`). It names neither `app` nor any adapter. The
  composition site builds each instance and hands it to every adapter
  that needs it, so adapters share it without one calling another.
  Code that only one adapter needs stays in that adapter.
- `crates/login` and `crates/login-adapter-<technology>` — the login
  module, a second hexagonal unit beside `app`. `crates/login` is its
  application crate, laid out as `crates/app` is above, divided by its
  own concerns in place of systems. Its adapters follow the
  `adapter-<technology>` rules with the `login-` prefix
  (`login-adapter-postgres`), and
  `crates/login-adapter-memory` holds the in-process implementations
  of its driven ports that its tests substitute. Its composition site
  is the `login` role in the `codehub` package.
- `crates/test-support` — a library named only under another package's
  `[dev-dependencies]`, `publish = false`, holding the helpers that the
  tests of more than one package share. A helper only one package's
  tests use stays in that package's `tests/common/mod.rs`. No shipped
  package names it. Since nothing ships it, it takes `tokio` and `sqlx`
  under `[dependencies]`, and, as a library, it does not get the test
  exemptions of `clippy.toml`.
- Direction is the dependency list. `app`'s `Cargo.toml` names no
  adapter; an adapter's names `app`, the libraries it uses, and no
  other adapter; a library's names neither; a binary package's names
  `app`, the adapters it wires and the libraries it builds instances
  of, each from the change whose composition site first references it,
  so a binary package whose composition site references nothing from
  `app` does not name it. The login unit keeps the same rules with
  `login` in place of `app`, and the two units name nothing of each
  other: no login package names `app` or an `adapter-*` package, none
  of those names a login package, and `test-support`, which names
  `app`, is not a dev-dependency of a login package. Cargo rejects a cycle between packages
  (`cyclic package dependency`), so an `app` that listed an adapter
  which lists `app` does not resolve.

## Async ports and the runtime

This section states where `async` appears, the form a port trait
takes, how a caller holds a port, and which packages name the runtime.

- **Nothing under `src/domain/` is `async`**, awaits, or names
  `Future`. Use cases, ports and adapters are where `async` appears.
- **A port is a trait declared with `#[async_trait::async_trait]`**,
  with `Send + Sync` as supertraits, and its operations are written as
  `async fn`, in the trait and in each implementation, which carries the
  same attribute (ADR 0050). The attribute rewrites each method to
  return `Pin<Box<dyn Future + Send + '_>>` (async-trait 0.1.89), which
  makes the trait dyn compatible and its futures `Send`: the bound a
  caller needs to spawn one on a multi-threaded runtime (`tokio::spawn`
  requires `F: Future + Send + 'static`, tokio 1.54.1). An
  implementation whose future holds a non-`Send` value across `.await`
  does not compile. `#[async_trait(?Send)]` is not used.
- **A caller holds a port as `Arc<dyn Port>`**, or as `&dyn Port` for
  the length of one call, never as a generic type parameter. The
  composition site builds each implementation once and hands out
  clones of the `Arc`; choosing an implementation from configuration
  builds a different `Arc<dyn Port>`, and no enum forwards a port's
  methods to stand in for it. A trait whose methods are a native
  `async fn` or return `impl Trait` is not dyn compatible in Rust
  1.100.1 (The Rust Reference, Traits, Dyn compatibility), which is why
  the attribute is used rather than the native form.
- **An internal seam that is not a port** may stay a generic type
  parameter while its implementation is fixed where it is built. One
  with two implementations chosen at run time takes the port form.
- **A test double's port method does not `unwrap`, `expect` or
  `panic!` in its body.** `#[async_trait]` moves the body into a
  generated future, and the `*-in-tests` exemptions of the lint
  levels below do not reach it, even when the `impl` carries
  `#[cfg(test)]`. The double calls a `#[cfg(test)]` inherent method of
  its own type that does the `unwrap`, and the port method awaits or
  returns its result.
- **`tokio` is a `[dependencies]` entry only of a binary package and of
  `crates/test-support`**, and any package may name it under
  `[dev-dependencies]`. A test that
  awaits is `#[tokio::test]` (features `macros` and `rt`), which runs
  on a current-thread runtime; the `Send` bound is checked when the
  implementation compiles, not by the runtime.

## Naming

This section states the form each kind of Rust identifier takes.

- **Crates and packages:** kebab-case package names (`adapter-http`);
  the crate is `adapter_http` in code. No `-rs` or `-rust` affix.
- **Modules and files:** `snake_case`.
- **Types, traits, enum variants:** `UpperCamelCase`.
- **Functions, methods, locals:** `snake_case`. A getter takes the
  field's name without `get_` (`name()`); `as_` is a free
  borrowed-to-borrowed conversion, `to_` an expensive one, `into_` one
  that takes ownership.
- **Constants and statics:** `SCREAMING_SNAKE_CASE`.
- **Acronyms:** one word in camel case (`HttpClient`, `Uuid`), lowercase
  in snake case (`http_client`).

## Errors, types and trust boundaries

This section states the Rust forms: which type carries a failure, which
lints hold the line, and where a boundary parses.

- **Expected failure is `Result<T, E>`, and `E` is an enum** declared
  beside the port it belongs to, one variant per failure a caller
  branches on, implementing `std::error::Error`. `Result<T, ()>` and
  `Box<dyn Error>` do not appear in a port's signature. An adapter
  converts its driver's error into that enum (`From` or `map_err`)
  inside the function that calls the driver; the driver's error type
  does not leave the adapter crate.
- **Propagate with `?`.** `unwrap`, `expect`, indexing that can go out
  of range, `panic!`, `todo!` and `unimplemented!` are denied by the
  lint levels below; a slice is read with `get`.
- **Lint levels** in the root `Cargo.toml`: `[workspace.lints.rust]`
  sets `unsafe_code = "forbid"` and `missing_docs = "warn"`;
  `[workspace.lints.clippy]` sets `unwrap_used`, `expect_used`,
  `panic`, `todo`, `unimplemented`, `indexing_slicing` and
  `wildcard_enum_match_arm` to `"deny"`. Test code is exempt through
  `clippy.toml` at the root: `allow-unwrap-in-tests`,
  `allow-expect-in-tests`, `allow-panic-in-tests` and
  `allow-indexing-slicing-in-tests`, each `true`. Clippy applies them
  "in test functions or `#[cfg(test)]`": a `#[test]` function, or an
  item under a `#[cfg(test)]` attribute. Compiling an integration-test
  file with `--test` does not count, so in
  `crates/<package>/tests/<name>.rs` each helper function, and each
  `pub mod common;` declaration, carries `#[cfg(test)]`; without it, an
  `unwrap` in the helper fails the lint entry point.
- **A suppression is `#[expect(lint, reason = "...")]`**, never
  `#[allow]`: an `expect` whose lint no longer fires raises
  `unfulfilled_lint_expectations`, so the suppression cannot outlive
  its cause.
- **Domain primitives are tuple-struct newtypes** (`struct UserId(Uuid);`)
  with a private field and a constructor that returns `Result`.
- **A boundary parses with `TryFrom<Raw> for Type` or `FromStr`**, and
  the adapter's function returns the parsed type. State is an `enum`
  with data in its variants; a `match` over it names every variant,
  which `wildcard_enum_match_arm` enforces.

## Comments and docs

This section states the Rust comment syntax.

- `//` for inline comments; `///` above an item and `//!` at the top of
  a crate or module file for doc comments. The first paragraph, up to
  the first blank line, is the summary that rustdoc reuses in search and
  module overviews.
- A public item's doc comment carries `# Errors` where it returns
  `Result`, `# Panics` where it can panic, and `# Safety` on an `unsafe
  fn`. `missing_docs` flags the public item with no doc comment at all,
  and `clippy::missing_errors_doc` and `clippy::missing_panics_doc` flag
  the absent sections; set both to `"warn"` under
  `[workspace.lints.clippy]`.
- A code block in a doc comment is compiled and run by `cargo test --doc`
  as a doc test, so it is an example that stays true or it fails.

## Testing

This section states the Rust test placement, runner and test-name form.

**Runner:** cargo-nextest (`cargo nextest run`) over the built-in `#[test]` harness, with `cargo test --doc` for doc tests, which nextest does not run. Assertions
are `assert!`, `assert_eq!` and `assert_ne!`. A test may return
`Result<(), E>` and use `?` instead of `unwrap`.

**Organization:**

- **Unit tests:** `#[cfg(test)] mod tests` at the bottom of the file
  they test, reaching private items with `use super::*`.
- **Integration tests:** `crates/<package>/tests/<name>.rs`. Each file is
  its own crate and sees only the package's public API. Shared helpers
  go in `tests/common/mod.rs`, so that they are not compiled as a test
  of their own, and each test file declares the module `pub mod
  common;`. Every test file compiles `common` into its own crate, and
  a helper one file does not call raises `dead_code` there under a
  private `mod common;`, which fails the lint entry point; a `pub`
  module's items count as exported and raise none. `missing_docs` then
  reaches the module and each helper, so `tests/common/mod.rs` opens
  with `//!` and each helper carries `///`. A package whose tests
  substitute a port wires `crates/adapter-memory` in as a
  dev-dependency.
- **E2E tests:** the `e2e` package at the repository root, with
  `e2e/tests/<name>.rs`, added to `members` beside `crates/*`. A
  program the e2e targets run their tests under is a binary of that
  package, `e2e/src/main.rs`. A load harness, which no package ships
  and which drives the built binaries as the e2e package does, is the
  package `loadtest` beside it at the root, added to `members` the same
  way, and so is `replay`, the tool that replays a Git branch into
  codehub to compare the two (issue #515). Every
  entry point still selects `--workspace`: a narrower selection (`-p`,
  `--exclude`) resolves other features, so cargo compiles the shared
  crates again. The nextest profiles in `.config/nextest.toml` choose
  the tests instead: `default-filter = "not package(e2e)"` under
  `[profile.default]`, and a profile `e2e` whose `default-filter` is
  `"package(e2e)"`. A filter on the command line narrows a profile's
  `default-filter` and never widens it (nexte.st, "Selecting tests", read 2026-12-20).
- **In-process client:** the package's own library function, called from
  `tests/`. For a binary that a test must launch, cargo builds the
  package's binaries for its integration tests and sets
  `CARGO_BIN_EXE_<name>` to each path.
- Test names are `snake_case` sentences that read like a spec
  (`rejects_expired_token`); nextest prints them with their binary and
  module path.
- `cargo test <filter>` exits 0 when the filter matches nothing; `cargo
  nextest run --no-tests=fail <filter>` fails instead.

## Verification commands

The workspace root is the working directory. Every cargo invocation
takes `--locked`.

| Task | Command |
|------|---------|
| Build | `cargo build --workspace --all-targets --locked` |
| Test | `cargo nextest run --workspace --locked --no-tests=fail`, then `cargo test --doc --workspace --locked` |
| Test (one) | `cargo nextest run -p <package> --locked --no-tests=fail <filter>` |
| Test (e2e) | `cargo nextest run --workspace --profile e2e --locked --no-tests=fail` |
| Lint | `cargo clippy --workspace --all-targets --locked`, run with `CARGO_BUILD_WARNINGS=deny` |
| Format check | `cargo fmt --all --check` |
| Format apply | `cargo fmt --all` |

`CARGO_BUILD_WARNINGS=deny` (the `build.warnings` setting, cargo 1.97 and
later) makes any warning fail the run, rustc's included, and unlike
`-D warnings` it does not invalidate the build cache. Set it on the lint
entry point alone.

nextest prints how many tests it starts across how many binaries, and a
summary of passed, failed and skipped. With `--no-tests=fail`, given
explicitly so that no release's default decides it, a run in which no
test is selected fails. That covers a package with no tests and a filter
that matches none, so the entry point needs no count of its own. The
summary names the tests it ran, and any filter is shown in the command
the entry point echoes, so a filtered run never reads as the full one.
The minimum nextest version is set in `.config/nextest.toml`
(`nextest-version`), so an older binary refuses to run instead of
behaving differently. CI installs nextest through a maintained action
pinned per `ci.md`.

`cargo test --doc` exits 0 where a workspace has no doc tests. Its
count is beside nextest's, not in place of it, so a run with no doc
tests is not a run with no tests.

`--workspace` selects the packages `members` lists, and the glob
`crates/*` takes the directories on disk. Neither nextest nor
`cargo test --all-targets` runs doc tests, and `--doc` cannot be
combined with `--all-targets`, so Test runs them with its own
`cargo test --doc` invocation. `cargo fmt --all` reaches the files each target's
`mod` declarations reach, so a `.rs` file nothing declares is neither
checked nor rewritten.

A task runner wraps these under the entry-point names; the cargo
commands stay the same.
