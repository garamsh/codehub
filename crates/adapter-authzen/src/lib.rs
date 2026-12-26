//! The OpenID AuthZEN Authorization API 1.0 implementation of the authorisation decision port in
//! the plain profile: each decision is one Access Evaluation request to a policy decision point,
//! and decisions on many resources are one Access Evaluations request where the adapter is
//! enabled for it and the decision point offers it (ADR 0038, ADR 0041). The requests, the bearer
//! tokens and the failures are [`authzen_client`]'s; this crate names the application's terms on
//! the wire. garam's `grn` profile is the `adapter-garam` crate's (ADR 0106).
//!
//! The answer is `{"decision": <bool>, ...}`: `true` is `Allow` and `false` is `Deny`. The plain
//! profile maps the application's terms as follows (ADR 0030):
//!
//! | Application | AuthZEN |
//! |---|---|
//! | the principal | subject `{"type": "principal", "id": <subject>, "properties": {"issuer": <issuer>}}` |
//! | the action | `{"name": <name>}`, one of `create_organisation`, `create_repository`, `administer_members`, `administer_runners`, `read`, `write`, `run`, `image_pull`, `image_push`, `release`, `propose`, `delete_organisation`, `delete_repository` |
//! | an organisation `o` | resource `{"type": "organisation", "id": o}` |
//! | a repository | resource `{"type": "repository", "id": "<organisation>/<name>", "properties": {"organisation": <organisation>, "repository": <name>}}` |
//! | a path in a repository | the repository resource with `"path": <path>` added to its properties |
//!
//! A `repository` resource without `path` is asked for an upload and means "anywhere in the
//! repository". The numeric repository id is not sent in this profile: the decision point knows
//! repositories by name. A path that is not valid UTF-8 is denied without asking.
//!
//! Every failure is [`app::port::driven::organisation::authorisation_decision::AuthorisationError::Backend`],
//! with the client's description, except that an organisation whose client the token endpoint
//! refuses as `unauthorized_client` is denied. Decisions are never cached.

mod authorisation_decision;

pub use authorisation_decision::AuthzenAuthorisationDecision;
