# ADR 0104: A separate tool carries GitHub Actions workflows over to `.codehub/checks.toml` and comments out what it cannot carry

> Status: accepted
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

The organisation's repositories run their CI as GitHub Actions workflows under `.github/workflows/`. Moving a repository to codehub (ADR 0098 imports its history) leaves those files inert: codehub runs only the checks of `.codehub/checks.toml` (ADR 0035, ADR 0049, ADR 0089). Writing each file by hand for every repository is the step that would hold a move back, so issue #446 lists a converter as bundle Q.

The two formats do not cover the same ground. A workflow is triggered by events and runs jobs of steps on hosted machines, with marketplace actions, expressions, secrets, service containers and matrices. A check is a command run under `/bin/sh -c` after a landing on `main`, routed by labels, keyed by its inputs, with `needs`, `outputs` and `caches` (ADR 0049) and no secrets, no conditions and no image of its own (`execution.md`). Much of a typical workflow carries over: shell steps, job order, timeouts, path filters, runner labels, caches and artefacts passed between jobs. Some of it cannot. A converter that guessed at the rest would land checks that fail, and a failed blocking check reverts the changeset it ran on (ADR 0035).

Alternatives not taken:

- **A verb of `ch`, such as `ch import actions`.** `ch` is kept to a small fixed set of verbs that each hand a request to the server (ADR 0010, ADR 0025, and the open question in `interfaces.md` recommends keeping it fixed). Conversion talks to no server, is run once per repository, and needs a YAML parser that `ch` otherwise has no use for.
- **Conversion on the server, at import or at landing.** It would make GitHub's workflow syntax part of codehub's contract, kept and versioned beside checks for as long as any repository holds a workflow, and it would run checks nobody has read.
- **Writing every job and leaving the failures to the first run.** An unconvertible step fails at run time, and a blocking failure reverts the landing that added the file.
- **Leaving out what cannot be carried, silently or in a report only.** The file then looks complete; a reader cannot tell a job that was never there from one that was dropped.

## Decision

- **A separate binary, `actions-to-checks`, converts.** It reads the workflows under a folder's `.github/workflows/` (`*.yml` and `*.yaml`; the current folder by default) and prints one `.codehub/checks.toml` for the root, starting with `version = 1`, on standard output. What it could not carry is reported on standard error, or with the file in one JSON document under `--json`. It exits 0 when it printed a file, whatever it left out; 1 when a workflow cannot be read or parsed; 2 on a usage error. It writes no file and calls no server; landing the result is an ordinary landing.
- **A workflow is converted when it runs on `push` or `pull_request`.** A workflow triggered only otherwise (`schedule`, `workflow_dispatch`, tags, releases, other events) is reported and not converted, since a check runs after a landing only. `branches` filters are dropped: codehub has `main` only (ADR 0012).
- **Each job becomes one check**, named `<workflow file stem>-<job id>`, lowercased with every other character than a letter, a digit or `-` replaced by `-`, as a check name requires. A name that would exceed 63 bytes or collide with another is cut and given a short hash of the full name.
- **What carries over, and how:**
  - `run` steps, in order, joined into one command that stops at the first failing step (`set -e`); a step's `working-directory` becomes a `cd` in a subshell, and a job's `defaults.run.working-directory` a `cd` before them.
  - `env` at the workflow, job and step level, where every value is literal, becomes `export` lines at the head of the command or of the step.
  - `needs` becomes `needs`; `timeout-minutes` becomes `timeout`; `continue-on-error: true` becomes `blocking = false`.
  - The workflow's `on.push.paths` and `on.pull_request.paths` become the check's `inputs`, where each pattern is one a check pattern can express (`*` and `**` as a whole part); otherwise `inputs` are left out, so the check reads the whole repository, and the pattern is reported.
  - `runs-on` becomes `labels`, each normalised as a name is. Runners must offer those labels (`runner.md`); the report lists every label the file requires.
  - A `strategy.matrix` of literal values expands to one check per combination, its name suffixed with the values; `include` and `exclude` are applied, and `fail-fast` is dropped.
  - `actions/checkout` is dropped, since a check's command starts in a directory that already holds the changeset's files (`execution.md`). `actions/cache` becomes `caches` with its `path`. `actions/upload-artifact` becomes `outputs` with its `path`. `actions/download-artifact` is dropped where the job that uploads it is in `needs`, since outputs reach the checks that need them (ADR 0049).
- **Everything else is not converted**: any other `uses:` step, `setup-*` actions included; an expression (`${{ … }}`) anywhere but a matrix value the expansion replaces; `secrets` and `vars`; `if:`; `services` and `container`; a `shell` other than `sh` or `bash`; `permissions`, `concurrency` and `outputs` of a job; reusable workflows. **A job holding any of them, and every job that needs it, is written commented out**, every line under a `#`, with the reasons above it in a comment. Landing the file therefore runs exactly the jobs that were fully carried, and a reader sees the others where they would be.
- **The tool is built from the converter's own crate and a binary package.** The mapping is about one technology's format, so it lives in `crates/adapter-github-actions`, which turns workflow text into the application's check definitions (`crates/app/src/domain/check.rs`) and the reasons for each job left out; writing `.codehub/checks.toml` from check definitions is added to `crates/adapter-toml`, which reads it today, and the written file must read back to the same definitions. `crates/actions-to-checks` is the binary package and composition site. The YAML parser is a dependency of the adapter alone. No port is added: nothing in the application calls the converter.
- **The tool ships with the release** as a static binary beside `ch` in the `codehub/ch` image (ADR 0086), at `/usr/local/bin/actions-to-checks`.

## Consequences

- A repository's move to codehub starts from a reviewed `.codehub/checks.toml` whose live checks were all carried exactly, and a list of the jobs a person must finish by hand.
- A `setup-*` step, the most common unconverted step, leaves its whole job commented out. A toolchain comes from the runner a check is routed to; a person adds the label of a runner that has it and uncomments the job.
- Checks run after landing, where workflows on `pull_request` ran before merging. The converted checks keep `main` green by reverting (ADR 0035) rather than by blocking a merge; the report says so once.
- The mapping rules are tested in the adapter on workflow text, and the round trip of every converted file through `crates/adapter-toml`'s reader is tested there too.
- A later decision can add mappings (for instance `setup-*` actions to labels) without changing the file's format; each one moves a reason from the report into the file.

## Signs the decision was wrong

- Most jobs of the organisation's own repositories come out commented out, so the tool saves little over writing the file by hand.
- Converted checks that ran green on GitHub fail on codehub for a reason the tool could have seen, which would mean a mapping is wrong rather than missing.
- People ask for the tool inside `ch` or the server, for instance to convert at import, often enough that a separate binary is in the way.
