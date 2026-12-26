//! garam's parts of codehub, as one optional adapter crate that the `codehub` binary builds with
//! its `garam` feature (ADR 0106, `docs/architecture/garam.md`): the authorisation decision port in
//! garam's `grn` profile of AuthZEN (ADR 0043), and the directory-change port over garam's
//! `ApplyEntityChanges` (ADR 0044). Another system joins on the same terms: an AuthZEN profile
//! over [`authzen_client`], and a directory-change adapter of its own.
//!
//! # The `grn` profile
//!
//! Each decision is one Access Evaluation request, and decisions on many resources one Access
//! Evaluations request where enabled and offered; the requests, the bearer tokens and the
//! failures are [`authzen_client`]'s. The names on the wire are garam's (garam ADR-0149):
//!
//! | Application | AuthZEN |
//! |---|---|
//! | the principal | subject `{"type": "grn", "id": <subject>}`, no properties |
//! | the action | `codehub:org.use` (`CreateOrganisation`), `codehub:repo.create`, `codehub:repo.read`, `codehub:repo.write`, `codehub:repo.run`, `codehub:repo.image_pull`, `codehub:repo.image_push`, `codehub:repo.release`, `codehub:repo.propose`, `codehub:repo.delete`, `codehub:org.delete`, `codehub:runner.administer` |
//! | an organisation `o` | resource `{"type": "grn", "id": "grn:root/iam/org/<o>"}` |
//! | a repository or a path in one | resource `{"type": "grn", "id": "grn:<organisation>/codehub/repo/<id>"}`, by the repository's id in decimal, no properties |
//! | a path, with `read` and `write` only | `"context": {"path": <path>}`, in an evaluations request on the entry of its resource |
//!
//! `AdministerMembers` has no action in this profile and fails as `Backend`, since external mode
//! never asks it. A path that is not valid UTF-8 is denied without asking. The token client is
//! one per organisation (`private_key_jwt`, ADR 0042): an organisation whose client the token
//! endpoint refuses as `unauthorized_client` is denied (ADR 0043), and every other failure is
//! [`app::port::driven::organisation::authorisation_decision::AuthorisationError::Backend`].
//!
//! # Repository changes
//!
//! Each repository change is one `ApplyEntityChanges` request to garam's policy service (ADR 0044,
//! ADR 0043). The request is `POST <base>/garam/policy/v1/entity-changes`, JSON, authenticated
//! with `Authorization: Bearer <token>` where the token is the change's organisation's, held by
//! the token client. A change is the entity `grn:<organisation>/codehub/repo/<id>` with the
//! change's sequence, as garam's ADR-0149 states:
//!
//! | Change | `ApplyEntityChanges` |
//! |---|---|
//! | created | `upsert` with `org` and one parent, both the entity `grn:root/iam/org/<organisation>`, and no members, consents or operations |
//! | deleted | `delete` |
//!
//! The answer is `{"written": n, "dropped": n, "refusals": [{"index": i, "error": e}]}`. A change
//! is accepted where it was written or dropped, which garam does for a sequence it has applied or
//! passed already, and nothing was refused. Every other answer, and a failure to obtain a token
//! or to reach garam, is not accepted. Organisation changes are ignored: garam holds the
//! organisations.

mod authorisation_decision;
mod directory_changes;

pub use authorisation_decision::GrnAuthorisationDecision;
pub use directory_changes::GaramDirectoryChanges;
