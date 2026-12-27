//! Problem details (RFC 9457) and the mapping from the ports' errors to them (ADR 0024).

use std::error::Error;

use app::port::driven::checks::check_planning::CheckPlanningError;
use app::port::driven::checks::job_queue::JobQueueError;
use app::port::driven::checks::runner_registry::RunnerRegistryError;
use app::port::driven::index::derived_data::DerivedDataError;
use app::port::driven::ledger::changeset_log::ChangesetLogError;
use app::port::driven::organisation::authorisation_decision::{Action, AuthorisationError};
use app::port::driven::organisation::identity_verification::IdentityError;
use app::port::driven::organisation::membership::{Access, MembershipError};
use app::port::driven::organisation::principal_directory::PrincipalDirectoryError;
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driven::store::object_store::ObjectStoreError;
use app::port::driven::workspaces::draft_store::DraftStoreError;
use app::port::driving::checks::jobs::JobsError;
use app::port::driving::checks::runners::RunnersError;
use app::port::driving::checks::runs::RunsError;
use app::port::driving::checks::secrets::SecretsError;
use app::port::driving::checks::{ChecksError, PlanError};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::authentication::AuthenticationError;
use app::port::driving::organisation::members::MembersError;
use app::port::driving::organisation::repositories::RepositoriesError;
use app::port::driving::registry::registry_token::RegistryTokenError;
use app::port::driving::store::upload::UploadsError;
use app::port::driving::workspaces::repository_list::RepositoryListError;
use app::port::driving::workspaces::source_control::BlameError;
use app::port::driving::workspaces::source_control::ChangesetsError;
use app::port::driving::workspaces::source_control::HistoryError;
use app::port::driving::workspaces::source_control::LandError;
use app::port::driving::workspaces::source_control::ListFilesError;
use app::port::driving::workspaces::source_control::ProposalError;
use app::port::driving::workspaces::source_control::ReadFileError;
use app::port::driving::workspaces::source_control::ReleaseError;
use app::port::driving::workspaces::source_control::SourceControlError;
use app::port::driving::workspaces::source_control::WorkspaceError;
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::npm::Refused;

/// The challenge of a 401 that asks for a bearer token.
const BEARER: &str = "Bearer";

/// A failed request, answered as a problem document.
#[derive(Debug)]
pub struct Problem {
    status: StatusCode,
    detail: String,
    paths: Vec<String>,
    challenge: &'static str,
    retry_after: Option<u64>,
    npm: bool,
    /// What a landing was answered with, where it was not made.
    landing: Option<Box<NotLanded>>,
    /// The failure behind a server error, which the log carries and the body does not.
    cause: Option<String>,
}

/// The answer of a landing that was not made, or not known to be.
#[derive(Debug, PartialEq, Eq)]
struct NotLanded {
    /// One of ADR 0115's answers.
    answer: &'static str,
    /// The attempt a landing whose outcome is not known is asked again with.
    attempt: Option<String>,
}

impl Problem {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            paths: Vec::new(),
            challenge: BEARER,
            retry_after: None,
            npm: false,
            landing: None,
            cause: None,
        }
    }

    fn naming(
        status: StatusCode,
        detail: impl Into<String>,
        paths: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            paths: paths.into_iter().collect(),
            ..Self::new(status, detail)
        }
    }

    /// The caller is known but may not take the action.
    pub(crate) fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, detail)
    }

    /// The request conflicts with what is stored.
    pub(crate) fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, detail)
    }

    /// Repeats the detail as an `error` member, the member the npm client prints.
    #[must_use]
    pub(crate) fn for_npm(mut self) -> Self {
        self.npm = true;
        self
    }

    /// The request is malformed: a name, a path, an address or a body does not parse.
    pub(crate) fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    /// No valid bearer token came with the request.
    pub(crate) fn unauthorised(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, detail)
    }

    /// No valid token came with a request to the registry token endpoint, which a registry client
    /// presents as a bearer token or as the password of Basic credentials.
    pub(crate) fn unauthorised_for_registry(detail: impl Into<String>) -> Self {
        Self {
            challenge: r#"Basic realm="codehub""#,
            ..Self::new(StatusCode::UNAUTHORIZED, detail)
        }
    }

    /// The thing the request names does not exist.
    pub(crate) fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    /// The route does not take the request's method.
    pub(crate) fn method_not_allowed(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::METHOD_NOT_ALLOWED, detail)
    }

    /// No route answers the request.
    pub(crate) fn no_route() -> Self {
        Self::new(StatusCode::NOT_FOUND, "no such route")
    }

    /// A dependency of the server does not answer.
    pub(crate) fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, detail)
    }

    /// The caller sent more requests than its bucket allows; it may try again in `retry_after`
    /// seconds.
    pub(crate) fn rate_limited(retry_after: u64) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too many requests; slow down",
            )
        }
    }

    /// The request body is larger than the server reads.
    pub(crate) fn payload_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the request body is larger than the server accepts",
        )
    }

    /// The process is serving as many requests as it takes at once; the caller may try again in
    /// `retry_after` seconds.
    pub(crate) fn overloaded(retry_after: u64) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is serving as many requests as it can; try again",
            )
        }
    }

    /// A published version's manifest is larger than `limit` bytes.
    pub(crate) fn manifest_too_large(limit: usize) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("the version's manifest is larger than {limit} bytes"),
        )
    }

    /// A publication was given no place to be read in; the caller may publish again in
    /// `retry_after` seconds.
    pub(crate) fn publishing(refused: Refused, retry_after: u64) -> Self {
        let (status, detail) = match refused {
            Refused::Own => (
                StatusCode::TOO_MANY_REQUESTS,
                "you are publishing already; publish again once that has ended",
            ),
            Refused::Full => (
                StatusCode::SERVICE_UNAVAILABLE,
                "the registry is reading as many publications as it may at once; publish again \
                 shortly",
            ),
        };
        Self {
            retry_after: Some(retry_after),
            ..Self::new(status, detail)
        }
    }

    /// The landing could not be judged, since what the caller may do could not be asked; the
    /// caller may try again in [`RETRY_AFTER_UNJUDGED`] seconds.
    pub(crate) fn unjudged(error: &AuthorisationError) -> Self {
        Self {
            retry_after: Some(RETRY_AFTER_UNJUDGED),
            ..Self::unavailable("what you may do could not be asked, so nothing landed; try again")
        }
        .answering("busy")
        .because(error)
    }

    /// Says that a landing was answered with `answer`.
    #[must_use]
    fn answering(mut self, answer: &'static str) -> Self {
        self.landing = Some(Box::new(NotLanded {
            answer,
            attempt: None,
        }));
        self
    }

    /// The same, of a request that lands nothing, which no landing's answer is said of.
    #[must_use]
    fn of_no_landing(self) -> Self {
        Self {
            landing: None,
            ..self
        }
    }

    /// The request took longer than the server allows.
    pub(crate) fn timed_out() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the request took longer than the server allows",
        )
    }

    /// A failure of ours, `error`; the body names no internals.
    pub(crate) fn failed(error: &dyn Error) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "the server failed").because(error)
    }

    /// The same server error, caused by `error`, which the response logs with its sources and
    /// the body does not name.
    #[must_use]
    pub(crate) fn because(mut self, error: &dyn Error) -> Self {
        self.cause = Some(chain(error));
        self
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        if let Some(cause) = &self.cause {
            tracing::error!(status = self.status.as_u16(), cause, "the request failed");
        }
        let mut body = json!({
            "type": "about:blank",
            "title": self.status.canonical_reason().unwrap_or("Error"),
            "status": self.status.as_u16(),
            "detail": self.detail,
        });
        if let (false, Value::Object(members)) = (self.paths.is_empty(), &mut body) {
            members.insert("paths".to_owned(), json!(self.paths));
        }
        if let (Some(landing), Value::Object(members)) = (self.landing, &mut body) {
            members.insert("answer".to_owned(), json!(landing.answer));
            if let Some(attempt) = landing.attempt {
                members.insert("attempt".to_owned(), json!(attempt));
            }
        }
        if let (true, Value::Object(members)) = (self.npm, &mut body) {
            members.insert("error".to_owned(), json!(self.detail));
        }
        let mut response = (self.status, Json(body)).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(self.challenge),
            );
        }
        response
    }
}

/// `error` and each of its sources that its text does not already hold, joined by `: `.
fn chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        let next_text = next.to_string();
        if !text.contains(&next_text) {
            text.push_str(": ");
            text.push_str(&next_text);
        }
        source = next.source();
    }
    text
}

impl From<IdentityError> for Problem {
    fn from(error: IdentityError) -> Self {
        match error {
            IdentityError::Rejected => Self::unauthorised("the token was rejected"),
            IdentityError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<AuthenticationError> for Problem {
    fn from(error: AuthenticationError) -> Self {
        match error {
            AuthenticationError::Identity(error) => error.into(),
            AuthenticationError::Principal(_) | AuthenticationError::Entropy => {
                Self::failed(&error)
            }
        }
    }
}

impl From<RegistryTokenError> for Problem {
    fn from(error: RegistryTokenError) -> Self {
        match error {
            RegistryTokenError::WrongService | RegistryTokenError::TooManyScopes => {
                Self::bad_request(error.to_string())
            }
            RegistryTokenError::Directory(error) => error.into(),
            RegistryTokenError::Authorisation(error) => error.into(),
            RegistryTokenError::Issuance(_) => Self::failed(&error),
        }
    }
}

impl From<AuthorisationError> for Problem {
    fn from(error: AuthorisationError) -> Self {
        match error {
            AuthorisationError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<DirectoryError> for Problem {
    fn from(error: DirectoryError) -> Self {
        match error {
            DirectoryError::OrganisationExists(name) => {
                Self::new(StatusCode::CONFLICT, format!("organisation {name} exists"))
            }
            DirectoryError::RepositoryExists(organisation, name) => Self::new(
                StatusCode::CONFLICT,
                format!("repository {organisation}/{name} exists"),
            ),
            DirectoryError::OrganisationNotFound(name) => {
                Self::new(StatusCode::NOT_FOUND, format!("no organisation {name}"))
            }
            DirectoryError::RepositoryNotFound(organisation, name) => Self::new(
                StatusCode::NOT_FOUND,
                format!("no repository {organisation}/{name}"),
            ),
            held @ (DirectoryError::OrganisationDeleted { .. }
            | DirectoryError::RepositoryDeleted { .. }) => {
                Self::new(StatusCode::CONFLICT, held.to_string())
            }
            DirectoryError::NotAnAdministrator => {
                AccessError::Denied(Action::DeleteOrganisation).into()
            }
            DirectoryError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<MembershipError> for Problem {
    fn from(error: MembershipError) -> Self {
        match error {
            MembershipError::NotAMember(principal) => Self::new(
                StatusCode::NOT_FOUND,
                format!("{principal} is not a member"),
            ),
            MembershipError::NoSuchTeam(team) => {
                Self::new(StatusCode::NOT_FOUND, format!("there is no team {team}"))
            }
            MembershipError::OrganisationNotFound(name) => {
                DirectoryError::OrganisationNotFound(name).into()
            }
            MembershipError::RepositoryNotFound(repository) => {
                AccessError::RepositoryNotFound(repository).into()
            }
            MembershipError::NotAnAdministrator => {
                AccessError::Denied(Action::AdministerMembers).into()
            }
            MembershipError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<PrincipalDirectoryError> for Problem {
    fn from(error: PrincipalDirectoryError) -> Self {
        match error {
            PrincipalDirectoryError::UnknownPrincipal(principal) => {
                Self::new(StatusCode::NOT_FOUND, format!("no principal {principal}"))
            }
            linked @ PrincipalDirectoryError::LinkedElsewhere(_) => {
                Self::new(StatusCode::CONFLICT, linked.to_string())
            }
            PrincipalDirectoryError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<AccessError> for Problem {
    fn from(error: AccessError) -> Self {
        match error {
            AccessError::RepositoryNotFound(_) => {
                Self::new(StatusCode::NOT_FOUND, "no such repository")
            }
            AccessError::Denied(_) => Self::new(StatusCode::FORBIDDEN, "the action is not allowed"),
            AccessError::PathsDenied { access, paths } => {
                let access = match access {
                    Access::Read => "read",
                    Access::Write => "write",
                    Access::Run => "run",
                    Access::ImagePull => "image_pull",
                    Access::ImagePush => "image_push",
                    Access::Release => "release",
                    Access::Propose => "propose",
                    Access::Secrets => "secrets",
                };
                Self::naming(
                    StatusCode::FORBIDDEN,
                    format!("{access} is not allowed on these paths"),
                    paths.iter().map(ToString::to_string),
                )
            }
            AccessError::Directory(error) => error.into(),
            AccessError::Authorisation(error) => error.into(),
        }
    }
}

impl From<RepositoriesError> for Problem {
    fn from(error: RepositoriesError) -> Self {
        match error {
            RepositoriesError::Access(error) => error.into(),
            RepositoriesError::Directory(error) => error.into(),
            RepositoriesError::Membership(error) => error.into(),
            held @ RepositoriesError::NameHeld { .. } => {
                Self::new(StatusCode::CONFLICT, held.to_string())
            }
        }
    }
}

impl From<RepositoryListError> for Problem {
    fn from(error: RepositoryListError) -> Self {
        match error {
            RepositoryListError::Repositories(error) => error.into(),
            RepositoryListError::Log(error) => error.into(),
        }
    }
}

impl From<MembersError> for Problem {
    fn from(error: MembersError) -> Self {
        match error {
            MembersError::Access(error) => error.into(),
            MembersError::Directory(error) => error.into(),
            MembersError::Membership(error) => error.into(),
            MembersError::Principals(error) => error.into(),
            MembersError::WholeRepositoryGrantOnPrefix => {
                Self::new(StatusCode::BAD_REQUEST, error.to_string())
            }
            MembersError::ExternallyAdministered => Self::new(
                StatusCode::FORBIDDEN,
                "members are administered outside codehub",
            ),
        }
    }
}

impl From<ObjectStoreError> for Problem {
    fn from(error: ObjectStoreError) -> Self {
        match error {
            ObjectStoreError::NotFound(address) => {
                Self::new(StatusCode::NOT_FOUND, format!("no object {address}"))
            }
            ObjectStoreError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<ChangesetLogError> for Problem {
    fn from(error: ChangesetLogError) -> Self {
        match error {
            ChangesetLogError::NotFound(address) => {
                Self::new(StatusCode::NOT_FOUND, format!("no changeset {address}"))
            }
            ChangesetLogError::RefMoved { .. } => {
                Self::new(StatusCode::CONFLICT, "main moved; try again")
            }
            ChangesetLogError::Encode(_) | ChangesetLogError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<DerivedDataError> for Problem {
    fn from(error: DerivedDataError) -> Self {
        match error {
            DerivedDataError::NotFound(address) => {
                Self::new(StatusCode::NOT_FOUND, format!("no changeset {address}"))
            }
            DerivedDataError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<DraftStoreError> for Problem {
    fn from(error: DraftStoreError) -> Self {
        match error {
            DraftStoreError::NotFound(draft) => {
                Self::new(StatusCode::NOT_FOUND, format!("no draft {}", draft.name))
            }
            DraftStoreError::Moved { .. } => {
                Self::new(StatusCode::CONFLICT, "the workspace changed; try again")
            }
            DraftStoreError::Backend(_) => Self::failed(&error),
        }
    }
}

/// What a client older than the server is told where it takes an upload as before ADR 0113.
pub(crate) const UPGRADE: &str = "a client older than this server uploads without having the \
     upload accepted (ADR 0113): upgrade it to the server's version";

impl From<UploadsError> for Problem {
    fn from(error: UploadsError) -> Self {
        match error {
            UploadsError::TooLarge { size, max_size } => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("{size} bytes exceed the {max_size} byte maximum"),
            ),
            UploadsError::TooMany(_) | UploadsError::TooManyBytes(_) => {
                Self::bad_request(error.to_string())
            }
            UploadsError::Busy(_) => Self {
                retry_after: Some(RETRY_AFTER_COLLECTED),
                ..Self::unavailable(
                    "content this acceptance puts is being collected; try again in a moment",
                )
            },
            UploadsError::Objects(error) => error.into(),
            UploadsError::Entropy | UploadsError::Holds(_) | UploadsError::Incoming(_) => {
                Self::failed(&error)
            }
        }
    }
}

/// The seconds an acceptance that met content being collected is told to wait: a sweep removes
/// what it claimed in one step.
const RETRY_AFTER_COLLECTED: u64 = 5;

/// The seconds a landing that could not be judged is told to wait.
const RETRY_AFTER_UNJUDGED: u64 = 5;

impl From<LandError> for Problem {
    fn from(error: LandError) -> Self {
        match error {
            LandError::Conflicts(conflicts) => Self::naming(
                StatusCode::CONFLICT,
                "the draft conflicts with changes landed on main since its base",
                conflicts.keys().map(ToString::to_string),
            )
            .answering("conflict"),
            LandError::UnreadableConflicts(conflicts) => Self::naming(
                StatusCode::CONFLICT,
                "the draft conflicts with changes landed on main since its base, on a path you may \
                 not read",
                conflicts.keys().map(ToString::to_string),
            )
            .answering("conflict"),
            LandError::MainMoved { .. } => {
                Self::new(StatusCode::CONFLICT, "main moved while landing; land again")
                    .answering("changed")
            }
            LandError::Changed => Self::new(
                StatusCode::CONFLICT,
                "what the landing was judged on changed while landing; land again",
            )
            .answering("changed"),
            LandError::Expired => Self::new(
                StatusCode::CONFLICT,
                "the store no longer held the commit; land again",
            )
            .answering("expired"),
            LandError::Unknown { attempt } => Self {
                landing: Some(Box::new(NotLanded {
                    answer: "unknown",
                    attempt: Some(attempt.to_string()),
                })),
                ..Self::unavailable(
                    "whether the landing was made is not known; ask again with the same attempt",
                )
            },
            LandError::AnswersTooOld => Self {
                retry_after: Some(RETRY_AFTER_UNJUDGED),
                ..Self::unavailable(
                    "what you may do could not be asked quickly enough, so nothing landed; try \
                     again",
                )
            }
            .answering("busy"),
            LandError::AttemptReused => Self::new(
                StatusCode::CONFLICT,
                "the attempt id was used for another landing",
            ),
            LandError::AlreadyOnMain => {
                Self::new(StatusCode::CONFLICT, "main already has these changes")
            }
            LandError::NothingChanged => {
                Self::new(StatusCode::CONFLICT, "the draft changes nothing")
            }
            LandError::BaseNotOnMain => {
                Self::new(StatusCode::CONFLICT, "the draft's base is not on main")
            }
            LandError::Objects(error) => error.into(),
            LandError::Log(error) => error.into(),
            LandError::Derived(error) => error.into(),
            LandError::Drafts(error) => error.into(),
            LandError::Access(error) => error.into(),
            LandError::Tree(_)
            | LandError::Encode(_)
            | LandError::Ledger(_)
            | LandError::Entropy
            | LandError::CacheRefs(_)
            | LandError::Holds(_) => Self::failed(&error),
        }
    }
}

impl From<ReadFileError> for Problem {
    fn from(error: ReadFileError) -> Self {
        match error {
            ReadFileError::NotFound(path) => {
                Self::new(StatusCode::NOT_FOUND, format!("no file at {path}"))
            }
            ReadFileError::Objects(error) => error.into(),
            ReadFileError::Log(error) => error.into(),
            ReadFileError::Derived(error) => error.into(),
        }
    }
}

impl From<HistoryError> for Problem {
    fn from(error: HistoryError) -> Self {
        match error {
            HistoryError::Log(error) => error.into(),
            HistoryError::Derived(error) => error.into(),
            HistoryError::FileVersions(_) => Self::failed(&error),
        }
    }
}

impl From<BlameError> for Problem {
    fn from(error: BlameError) -> Self {
        match error {
            BlameError::NotFound(path) => {
                Self::new(StatusCode::NOT_FOUND, format!("no file at {path}"))
            }
            BlameError::History(error) => error.into(),
            BlameError::Objects(error) => error.into(),
            BlameError::Log(error) => error.into(),
            BlameError::Derived(error) => error.into(),
        }
    }
}

impl From<WorkspaceError> for Problem {
    fn from(error: WorkspaceError) -> Self {
        match error {
            WorkspaceError::ObjectMissing(address) => Self::bad_request(format!(
                "the content {address} is not uploaded and accepted for this draft; {UPGRADE}"
            )),
            WorkspaceError::FileRefused(address, refusal) => {
                Self::bad_request(format!("the content {address} is refused: {refusal}"))
            }
            WorkspaceError::Objects(error) => error.into(),
            WorkspaceError::Log(error) => error.into(),
            WorkspaceError::Derived(error) => error.into(),
            WorkspaceError::Drafts(error) => error.into(),
            WorkspaceError::PreconditionsFailed(paths) => Self::naming(
                StatusCode::CONFLICT,
                "the draft no longer holds these paths as the write's preconditions say",
                paths.iter().map(ToString::to_string),
            ),
        }
    }
}

impl From<ListFilesError> for Problem {
    fn from(error: ListFilesError) -> Self {
        match error {
            ListFilesError::Objects(error) => error.into(),
            ListFilesError::Derived(error) => error.into(),
        }
    }
}

impl From<SourceControlError> for Problem {
    fn from(error: SourceControlError) -> Self {
        match error {
            SourceControlError::Access(error) => error.into(),
            SourceControlError::Upload(error) => error.into(),
            SourceControlError::Land(error) => error.into(),
            SourceControlError::ReadFile(error) => error.into(),
            SourceControlError::History(error) => error.into(),
            SourceControlError::Blame(error) => error.into(),
            SourceControlError::Workspace(error) => error.into(),
            SourceControlError::ListFiles(error) => error.into(),
            SourceControlError::Discard(_) => Self::failed(&error),
            SourceControlError::Release(error) => error.into(),
            SourceControlError::Proposal(error) => error.into(),
            SourceControlError::Changesets(error) => error.into(),
        }
    }
}

impl From<ChangesetsError> for Problem {
    fn from(error: ChangesetsError) -> Self {
        match error {
            ChangesetsError::Log(error) => error.into(),
            ChangesetsError::Derived(error) => error.into(),
        }
    }
}

impl From<ProposalError> for Problem {
    fn from(error: ProposalError) -> Self {
        match error {
            ProposalError::Moved { .. } => Self::new(StatusCode::CONFLICT, error.to_string()),
            ProposalError::Missing(_) => Self::not_found(error.to_string()),
            ProposalError::Name(_) => Self::bad_request(error.to_string()),
            ProposalError::Drafts(error) => error.into(),
            ProposalError::Changeset(LandError::Conflicts(conflicts)) => Self::naming(
                StatusCode::CONFLICT,
                "a file of the draft stands where a directory is, or under a file",
                conflicts.keys().map(ToString::to_string),
            ),
            ProposalError::Changeset(LandError::UnreadableConflicts(conflicts)) => Self::naming(
                StatusCode::CONFLICT,
                "a file of the draft stands where a directory is, or under a file, on a path you \
                 may not read",
                conflicts.keys().map(ToString::to_string),
            ),
            ProposalError::Changeset(error) => Self::from(error).of_no_landing(),
            ProposalError::Log(error) => error.into(),
            ProposalError::Derived(error) => error.into(),
        }
    }
}

impl From<SecretsError> for Problem {
    fn from(error: SecretsError) -> Self {
        match error {
            SecretsError::Access(error) => error.into(),
            SecretsError::Full => Self::conflict(error.to_string()),
            SecretsError::Disabled => Self::new(
                StatusCode::NOT_IMPLEMENTED,
                "job secrets are off: no key to seal them with is configured",
            ),
            SecretsError::NotFound(_) => Self::not_found(error.to_string()),
            SecretsError::Sealer(_) => Self::unavailable("the job secrets' key cannot be reached"),
            SecretsError::Store(_) => Self::failed(&error),
        }
    }
}

impl From<ReleaseError> for Problem {
    fn from(error: ReleaseError) -> Self {
        match error {
            ReleaseError::Moved { .. }
            | ReleaseError::Nested(_)
            | ReleaseError::Backward { .. }
            | ReleaseError::NotGreen { .. } => Self::new(StatusCode::CONFLICT, error.to_string()),
            ReleaseError::Missing(_) => Self::not_found(error.to_string()),
            ReleaseError::Name(_) => Self::bad_request(error.to_string()),
            ReleaseError::Log(error) => error.into(),
            ReleaseError::Derived(error) => error.into(),
            ReleaseError::Refs(_) => Self::failed(&error),
        }
    }
}

impl From<RunnerRegistryError> for Problem {
    fn from(error: RunnerRegistryError) -> Self {
        match error {
            RunnerRegistryError::NotFound(id) => Self::new(
                StatusCode::NOT_FOUND,
                format!("no runner registration {id}"),
            ),
            RunnerRegistryError::NoPool(_) => Self::new(StatusCode::NOT_FOUND, error.to_string()),
            RunnerRegistryError::PoolExists(_)
            | RunnerRegistryError::PoolInUse(_)
            | RunnerRegistryError::InAnotherPool(_) => {
                Self::new(StatusCode::CONFLICT, error.to_string())
            }
            RunnerRegistryError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<JobQueueError> for Problem {
    fn from(error: JobQueueError) -> Self {
        match error {
            JobQueueError::NotFound(id) => Self::new(StatusCode::NOT_FOUND, format!("no job {id}")),
            JobQueueError::Finished(id) => {
                Self::new(StatusCode::CONFLICT, format!("job {id} has ended"))
            }
            JobQueueError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<CheckPlanningError> for Problem {
    fn from(error: CheckPlanningError) -> Self {
        match error {
            CheckPlanningError::NotFound(id) => {
                Self::new(StatusCode::NOT_FOUND, format!("no job {id}"))
            }
            CheckPlanningError::Backend(_) => Self::failed(&error),
        }
    }
}

impl From<RunnersError> for Problem {
    fn from(error: RunnersError) -> Self {
        match error {
            RunnersError::Access(error) => error.into(),
            RunnersError::Directory(error) => error.into(),
            RunnersError::Registry(error) => error.into(),
            RunnersError::Queue(error) => error.into(),
            RunnersError::Principals(error) => error.into(),
            RunnersError::Entropy => Self::failed(&error),
            RunnersError::NotGranted => Self::forbidden(error.to_string()),
        }
    }
}

impl From<JobsError> for Problem {
    fn from(error: JobsError) -> Self {
        match error {
            JobsError::Acting => Self::new(StatusCode::FORBIDDEN, error.to_string()),
            JobsError::NotRegistered => Self::new(
                StatusCode::FORBIDDEN,
                "the caller is not a registered runner",
            ),
            JobsError::BelowIsolation(_) => Self::new(StatusCode::FORBIDDEN, error.to_string()),
            JobsError::TokenRefused => Self::unauthorised("the job token is refused"),
            JobsError::Unstored => Self::bad_request(format!(
                "the report names an object the job neither holds by an accepted upload nor was \
                 sent; {UPGRADE}"
            )),
            JobsError::Uploads(error) => error.into(),
            JobsError::Queue(error) => error.into(),
            JobsError::Planning(error) => error.into(),
            JobsError::Registry(error) => error.into(),
            JobsError::Access(error) => error.into(),
            JobsError::Drafts(error) => error.into(),
            JobsError::Principals(error) => error.into(),
            JobsError::WrongKind(_) => Self::bad_request(
                "the report is for the other kind of job than the one the caller holds",
            ),
            JobsError::UnboundChanges(paths) => Self::bad_request(format!(
                "the report changes paths the run was not sent or allowed to add: {}",
                paths
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            JobsError::Untrusted(_) => Self::new(StatusCode::FORBIDDEN, error.to_string()),
            JobsError::Secrets(_) => Self::unavailable("the job secrets cannot be read now"),
            JobsError::NoIdentityTokens => Self::not_found(error.to_string()),
            JobsError::NotACheck(_) | JobsError::FolderNotText(_) => {
                Self::new(StatusCode::FORBIDDEN, error.to_string())
            }
            // The reason names where the key is kept, which is no business of a job.
            JobsError::IdentityToken(_) => {
                Self::unavailable("the identity token cannot be signed now").because(&error)
            }
            JobsError::Entropy
            | JobsError::CacheRefs(_)
            | JobsError::Objects(_)
            | JobsError::Derived(_)
            | JobsError::Log(_)
            | JobsError::Path(_)
            | JobsError::Revert(_) => Self::failed(&error),
        }
    }
}

impl From<ChecksError> for Problem {
    fn from(error: ChecksError) -> Self {
        match error {
            ChecksError::Access(error) => error.into(),
            ChecksError::Queue(error) => error.into(),
            ChecksError::Planning(error) => error.into(),
            ChecksError::Log(error) => error.into(),
            ChecksError::Revert(_) => Self::failed(&error),
            ChecksError::Plan(error) => error.into(),
            ChecksError::Derived(error) => error.into(),
            ChecksError::Positions(_) | ChecksError::Owed(_) => Self::failed(&error),
        }
    }
}

impl From<PlanError> for Problem {
    fn from(error: PlanError) -> Self {
        match error {
            PlanError::Rebase(error) => Self::from(error).of_no_landing(),
            PlanError::Drafts(error) => error.into(),
            missing @ PlanError::MissingProposal(_) => {
                Self::new(StatusCode::NOT_FOUND, missing.to_string())
            }
            PlanError::Derived(error) => error.into(),
            PlanError::Objects(error) => error.into(),
            PlanError::Planning(error) => error.into(),
            PlanError::Log(error) => error.into(),
            PlanError::Definitions { file, reason } => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("{file}: {reason}"),
            ),
            hidden @ PlanError::HiddenDefinitions => {
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, hidden.to_string())
            }
        }
    }
}

impl From<RunsError> for Problem {
    fn from(error: RunsError) -> Self {
        match error {
            RunsError::Access(error) => error.into(),
            RunsError::NotFound(id) => Self::new(StatusCode::NOT_FOUND, format!("no run {id}")),
            RunsError::Finished(id) => {
                Self::new(StatusCode::CONFLICT, format!("run {id} has ended"))
            }
            RunsError::NoRun(draft) => Self::new(
                StatusCode::NOT_FOUND,
                format!("no run of {draft} has ended"),
            ),
            RunsError::AddOutsidePrefix(path) => {
                Self::bad_request(format!("{path} is not under the prefix"))
            }
            RunsError::RunFile { file, error } => Self::bad_request(format!("{file}: {error}")),
            RunsError::Drafts(error) => error.into(),
            RunsError::Derived(error) => error.into(),
            RunsError::Objects(error) => error.into(),
            RunsError::Log(error) => error.into(),
            RunsError::CacheRefs(_) => Self::failed(&error),
            RunsError::Queue(error) => error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use app::port::driving::workspaces::source_control::PathConflict;

    use super::*;

    /// Each answer of a landing that is not `moved`, by its status, its word, whether it says when
    /// to ask again and the attempt it names (ADR 0115, "Answers").
    #[test]
    fn a_landing_is_answered_with_the_words_of_the_ledger() {
        const ATTEMPT: &str = "01890a5d-ac96-774b-bcce-b302099a8057";
        let conflicts =
            BTreeMap::from([("a".parse().unwrap(), PathConflict::FileAgainstDirectory)]);
        let answers = [
            (LandError::Conflicts(conflicts.clone()), 409, "conflict"),
            (LandError::UnreadableConflicts(conflicts), 409, "conflict"),
            (LandError::MainMoved { current: None }, 409, "changed"),
            (LandError::Changed, 409, "changed"),
            (LandError::Expired, 409, "expired"),
            (
                LandError::Unknown {
                    attempt: ATTEMPT.parse().unwrap(),
                },
                503,
                "unknown",
            ),
        ];
        for (error, status, answer) in answers {
            let problem = Problem::from(error);
            assert_eq!(problem.status.as_u16(), status, "{answer}");
            let landing = problem.landing.unwrap();
            assert_eq!(landing.answer, answer);
            let attempt = (answer == "unknown").then_some(ATTEMPT);
            assert_eq!(landing.attempt.as_deref(), attempt);
            assert_eq!(problem.retry_after, None);
        }
        for busy in [
            Problem::unjudged(&AuthorisationError::Backend("down".to_owned())),
            Problem::from(LandError::AnswersTooOld),
        ] {
            assert_eq!(busy.status.as_u16(), 503);
            assert_eq!(busy.retry_after, Some(5));
            assert_eq!(busy.landing.unwrap().answer, "busy");
        }
        for error in [
            LandError::AttemptReused,
            LandError::NothingChanged,
            LandError::AlreadyOnMain,
            LandError::BaseNotOnMain,
        ] {
            let problem = Problem::from(error);
            assert_eq!((problem.status.as_u16(), problem.landing), (409, None));
        }
    }

    /// What refuses a plan or a proposal names the paths as a landing does, and is no answer of a
    /// landing.
    #[test]
    fn a_plan_and_a_proposal_carry_no_answer_of_a_landing() {
        for conflicts in [LandError::Conflicts, LandError::UnreadableConflicts] {
            let error = || {
                let path = "a".parse().unwrap();
                conflicts(BTreeMap::from([(path, PathConflict::FileAgainstDirectory)]))
            };
            for problem in [
                Problem::from(PlanError::Rebase(error())),
                Problem::from(ProposalError::Changeset(error())),
            ] {
                assert_eq!((problem.status.as_u16(), problem.landing), (409, None));
                assert_eq!(problem.paths, ["a"]);
            }
        }
    }
}
