# ADR 0106: garam's parts are one optional adapter, built by the `garam` feature, over a shared AuthZEN client

> Status: accepted
> Date: 2026-12-21

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub speaks to garam in two places. The `grn` profile of the AuthZEN adapter (ADR 0043) is a branch of `crates/adapter-authzen`, chosen at run time by `CODEHUB_AUTHZEN_PROFILE`, beside the plain profile that Cerbos answers. The directory changes to garam's `ApplyEntityChanges` (ADR 0044) are a crate of their own, `crates/adapter-garam-directory`. The `codehub` binary names both unconditionally, so every build carries garam's names and garam's entity feed whether or not it is ever pointed at garam.

Issue #437 item 3 asked that garam's parts be one optional part, so that another system joins on the same terms, and issue #446 (sauce, 2026-12-20) decided it as bundle F: one `adapter-garam` holding the `grn` profile and the directory changes, behind a cargo feature `garam`, with a responsibility document `garam.md`. The comment on issue #446 of 2026-12-21 placed `codehub:repo.release` in `adapter-authzen` until this change and in `adapter-garam` after it.

Both profiles send the same requests and differ only in the names they put in them: the Access Evaluation and Access Evaluations requests, the metadata read that decides between them (ADR 0038, ADR 0041), the per-organisation bearer tokens and the one retry on 401 (ADR 0042), the denial on `unauthorized_client` (ADR 0043) and the server error on every other failure (ADR 0033). The Rust stack convention (`docs/convention/stack-rust.md`) forbids one adapter naming another and puts technology code that more than one adapter needs in a library that names neither `app` nor any adapter, as `oauth-client` is.

Alternatives not taken:

- **A `garam` feature on `adapter-authzen` and on `adapter-garam-directory`.** garam's parts would stay in two crates, and a reader would still find garam's names in the adapter Cerbos answers. The decision asked for one adapter.
- **`adapter-garam` depending on `adapter-authzen`** for the requests. An adapter's only counterpart is its port (`structure.md`); one adapter calling another is the defect the convention names.
- **Copying the request code into `adapter-garam`.** Two copies of the token renewal, the batching and the failure rules would drift, and a fix to one would leave the other wrong.
- **Selecting garam by configuration alone, with no feature.** That is today's state; it leaves garam's code in every build and gives another system no seam to stand in the same place.
- **The feature off by default.** The owner's operation runs with garam (issue #446), and the images and the garam e2e build the default; off by default would need every build that serves garam to remember the flag.

## Decision

- **garam's parts are the crate `crates/adapter-garam`**: the authorisation decision port in the `grn` profile (`GrnAuthorisationDecision`, ADR 0043) and the directory-change port over `ApplyEntityChanges` (`GaramDirectoryChanges`, ADR 0044). `crates/adapter-garam-directory` is renamed into it. Every name garam's contract gives, `codehub:repo.release` (ADR 0074) and `codehub:repo.propose` (ADR 0105) among them, is in this crate and in no other.
- **`crates/adapter-authzen` holds the plain profile alone**, the one Cerbos answers.
- **The requests are the library `crates/authzen-client`**: an AuthZEN 1.0 client that sends a subject, an action and resources as JSON with an `oauth-client` token client's bearer tokens, groups a call by organisation, chooses between evaluation and evaluations, renews a rejected token once, and denies every resource of an organisation whose client the token endpoint refuses as `unauthorized_client`. It names no profile, no `app` type and no adapter; each adapter renders the application's subject, action and resources into it. Its behaviour is the adapters' before this change, moved and not changed.
- **The `codehub` package has a cargo feature `garam`**, on by default, which alone names `adapter-garam`. Built without it (`--no-default-features`), codehub refuses to start with `CODEHUB_AUTHZEN_PROFILE=grn` or `CODEHUB_DIRECTORY_CHANGES=garam`, naming the feature, and serves every other setting as before. The settings and their checks (ADR 0043, ADR 0044) do not change.
- **Another system joins the same way**: an adapter of its own over `authzen-client` and its own directory-change adapter, behind a feature of its own on the `codehub` package.
- **`make ci` builds codehub without the feature too**, warnings denied, and runs codehub's own unit tests there (`make without-garam`).
- `docs/architecture/garam.md` is the responsibility document for what codehub holds of garam.

## Consequences

- A build for a deployment with no garam carries none of garam's names or its entity feed.
- A change to garam's contract is a change to one crate and one document.
- The plain profile and the `grn` profile cannot drift in how they ask, since both ask through one client; a profile cannot send a request shape the other does not.
- `adapter-authzen` names neither `reqwest` nor `serde` any more, and its tests no longer need a signing key; they are the plain profile's, and the `grn` and `private_key_jwt` fixture tests are `adapter-garam`'s.
- The no-default-features build is a second compile of the `codehub` package in CI.

## Signs the decision was wrong

- A second system needs a feature that changes what the plain profile sends, so a feature per system is the wrong seam.
- `authzen-client` grows a profile switch, a profile's names or an `app` type, and stops being a library both adapters share.
- No build ever turns the feature off.
