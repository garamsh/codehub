//! Authenticating callers and authorising them per path, through the driving ports.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::contract::{Deployment, MAX_UPLOAD_SIZE, Repo, draft};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::credential::Presentation;
use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::identity_verification::IdentityError;
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::authentication::{Authentication, AuthenticationError};
use app::port::driving::organisation::members::{Members, MembersError};
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::port::driving::workspaces::source_control::{LandError, Landing};
use app::port::driving::workspaces::source_control::{SourceControl, SourceControlError, Walk};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};

/// A prefix over the path `path`, whole components only; empty is the whole repository.
fn prefix(path: &str) -> Prefix {
    if path.is_empty() {
        Prefix::whole()
    } else {
        Prefix::from(path.parse::<Path>().unwrap())
    }
}

fn acme() -> OrganisationName {
    "acme".parse().unwrap()
}

/// The members port over the harness's adapters, administered by `admin` in `acme`.
pub(crate) struct Admin<'a, H> {
    pub(crate) harness: &'a H,
    pub(crate) caller: &'a Caller,
}

impl<H: Deployment> Admin<'_, H> {
    pub(crate) async fn add(&self, member: &Caller, role: Role) {
        MembersService::new(
            MembersAdapters {
                directory: self.harness.directory().clone(),
                authorisation: self.harness.authorisation().clone(),
                membership: self.harness.membership().clone(),
                principals: self.harness.principals().clone(),
            },
            Administration::BuiltIn,
        )
        .add_member(self.caller, &acme(), member.principal().id(), role)
        .await
        .unwrap();
    }

    async fn remove(&self, member: &Caller) {
        MembersService::new(
            MembersAdapters {
                directory: self.harness.directory().clone(),
                authorisation: self.harness.authorisation().clone(),
                membership: self.harness.membership().clone(),
                principals: self.harness.principals().clone(),
            },
            Administration::BuiltIn,
        )
        .remove_member(self.caller, &acme(), member.principal().id())
        .await
        .unwrap();
    }

    pub(crate) async fn grant(&self, member: &Caller, path: &str, access: Access) {
        self.try_grant(member, path, access).await.unwrap();
    }

    pub(crate) async fn try_grant(
        &self,
        member: &Caller,
        path: &str,
        access: Access,
    ) -> Result<(), MembersError> {
        self.try_grant_on(member, "app", path, access).await
    }

    /// Grants `access` below `path` of the repository `repository` of `acme`.
    pub(crate) async fn grant_on(
        &self,
        member: &Caller,
        repository: &str,
        path: &str,
        access: Access,
    ) {
        self.try_grant_on(member, repository, path, access)
            .await
            .unwrap();
    }

    async fn try_grant_on(
        &self,
        member: &Caller,
        repository: &str,
        path: &str,
        access: Access,
    ) -> Result<(), MembersError> {
        MembersService::new(
            MembersAdapters {
                directory: self.harness.directory().clone(),
                authorisation: self.harness.authorisation().clone(),
                membership: self.harness.membership().clone(),
                principals: self.harness.principals().clone(),
            },
            Administration::BuiltIn,
        )
        .add_grant(
            self.caller,
            &acme(),
            member.principal().id(),
            &repository.parse().unwrap(),
            prefix(path),
            access,
        )
        .await
    }

    pub(crate) async fn ungrant(&self, member: &Caller, path: &str, access: Access) {
        MembersService::new(
            MembersAdapters {
                directory: self.harness.directory().clone(),
                authorisation: self.harness.authorisation().clone(),
                membership: self.harness.membership().clone(),
                principals: self.harness.principals().clone(),
            },
            Administration::BuiltIn,
        )
        .remove_grant(
            self.caller,
            &acme(),
            member.principal().id(),
            &"app".parse().unwrap(),
            prefix(path),
            access,
        )
        .await
        .unwrap();
    }
}

/// Stages a regular file `content` at `path` in `caller`'s draft `name`, through the port.
async fn try_stage<H: Deployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    path: &str,
    content: &str,
) -> Result<(), SourceControlError> {
    let content: Address = repo.upload_for(caller, &draft(name), content).await;
    harness
        .source_control()
        .stage(
            caller,
            repo.id,
            &draft(name),
            path.parse().unwrap(),
            Change::File(File {
                chunked: false,
                kind: FileKind::Regular,
                content,
            }),
            Vec::new(),
        )
        .await
}

fn denied_paths(access: Access, paths: &[&str]) -> SourceControlError {
    SourceControlError::Access(AccessError::PathsDenied {
        access,
        paths: paths
            .iter()
            .map(|path| path.parse().unwrap())
            .collect::<BTreeSet<Path>>(),
    })
}

/// What landing reports of a draft changing paths its author may not write.
fn land_denied(paths: &[&str]) -> SourceControlError {
    SourceControlError::Land(LandError::Access(AccessError::PathsDenied {
        access: Access::Write,
        paths: paths.iter().map(|path| path.parse().unwrap()).collect(),
    }))
}

/// An invalid credential is rejected.
pub async fn an_invalid_credential_is_rejected<H: Deployment>() {
    let harness = H::start().await;
    let authentication = harness.authentication();
    let unknown = H::credential("mallory");

    assert_eq!(
        authentication
            .authenticate(&Presentation::bearer(unknown.clone()))
            .await
            .err(),
        Some(AuthenticationError::Identity(IdentityError::Rejected))
    );

    // Control: the same credential authenticates once it identifies a principal.
    harness
        .identity()
        .register(&unknown, H::identity_of("mallory"));
    let caller = authentication
        .authenticate(&Presentation::bearer(unknown))
        .await
        .unwrap();
    assert_eq!(caller.principal().identity(), &H::identity_of("mallory"));
}

/// Any caller creates an organisation and becomes its admin.
pub async fn any_caller_creates_an_organisation_and_becomes_its_admin<H: Deployment>() {
    let harness = H::start().await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let repositories = harness.repositories();
    let app = "app".parse().unwrap();

    repositories
        .create_organisation(&bob, &acme())
        .await
        .unwrap();

    // The creator administers it: it may create a repository there.
    assert!(
        repositories
            .create_repository(&bob, &acme(), &app)
            .await
            .is_ok()
    );
    // Control: another authenticated caller, no member, may not.
    assert_eq!(
        repositories
            .create_repository(&eve, &acme(), &"other".parse().unwrap())
            .await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    );
}

/// A non admin cannot create a repository.
pub async fn a_non_admin_cannot_create_a_repository<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    let second = "second".parse().unwrap();

    assert_eq!(
        harness
            .repositories()
            .create_repository(&bob, &acme(), &second)
            .await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    );
    assert_eq!(
        harness
            .repositories()
            .find_repository(&bob, &acme(), &second)
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(acme(), second.clone())
        ))
    );

    // Control: the admin creates it, and the member holding a grant on the first reads it.
    assert!(
        harness
            .repositories()
            .create_repository(&ada, &acme(), &second)
            .await
            .is_ok()
    );
    assert_eq!(
        harness
            .repositories()
            .find_repository(&bob, &acme(), &"app".parse().unwrap())
            .await,
        Ok(repo.id)
    );
}

/// A member with write on a prefix lands inside it and a draft beyond it is rejected.
pub async fn a_member_with_write_on_a_prefix_lands_inside_it_and_a_draft_beyond_it_is_rejected<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "src", Access::Write).await;

    // Inside the prefix lands.
    repo.stage(&bob, &draft("inside"), &[("src/a", "a\n")])
        .await;
    assert!(repo.land(&bob, &draft("inside"), "inside").await.is_ok());
    assert_eq!(repo.read("src/a").await.as_deref(), Some("a\n"));

    // Whole components only: `srcx` is not under `src`, and nor is `docs`.
    assert_eq!(
        try_stage(&harness, &repo, &bob, "beyond", "srcx/a", "x").await,
        Err(denied_paths(Access::Write, &["srcx/a"]))
    );
    assert_eq!(
        try_stage(&harness, &repo, &bob, "beyond", "docs/b", "x").await,
        Err(denied_paths(Access::Write, &["docs/b"]))
    );

    // A draft changing both: the grant was wider when it was staged and has narrowed since.
    admin.grant(&bob, "", Access::Write).await;
    repo.stage(
        &bob,
        &draft("both"),
        &[("src/a", "a2\n"), ("docs/b", "b\n"), ("docs/c", "c\n")],
    )
    .await;
    admin.ungrant(&bob, "", Access::Write).await;
    let main = repo.main().await;

    assert_eq!(
        repo.land(&bob, &draft("both"), "both").await,
        Err(land_denied(&["docs/b", "docs/c"]))
    );
    assert_eq!(repo.main().await, main);
    assert_eq!(repo.read("src/a").await.as_deref(), Some("a\n"));
    assert_eq!(repo.read("docs/b").await, None);

    // Control: the same draft lands once the grant covers every path it changes.
    admin.grant(&bob, "docs", Access::Write).await;
    assert!(repo.land(&bob, &draft("both"), "both").await.is_ok());
    assert_eq!(repo.read("docs/b").await.as_deref(), Some("b\n"));
}

/// A read only member cannot land.
pub async fn a_read_only_member_cannot_land<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    repo.stage(&bob, &draft("work"), &[("a", "a\n")]).await;
    admin.ungrant(&bob, "", Access::Write).await;
    admin.grant(&bob, "", Access::Read).await;

    assert_eq!(
        repo.land(&bob, &draft("work"), "work").await,
        Err(land_denied(&["a"]))
    );
    assert_eq!(
        try_stage(&harness, &repo, &bob, "more", "b", "b").await,
        Err(denied_paths(Access::Write, &["b"]))
    );
    assert_eq!(repo.main().await, None);

    // Control: reading is allowed, and the write grant lands the draft.
    let path: Path = "a".parse().unwrap();
    assert_eq!(
        harness
            .source_control()
            .history(&bob, repo.id, None, &path, Walk::Every)
            .await,
        Ok(Vec::new())
    );
    admin.grant(&bob, "", Access::Write).await;
    assert!(repo.land(&bob, &draft("work"), "work").await.is_ok());
    assert_eq!(repo.read("a").await.as_deref(), Some("a\n"));
}

/// A non member reads and asks for history as of a missing repository.
pub async fn a_non_member_reads_and_asks_for_history_as_of_a_missing_repository<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "a\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    let source_control = harness.source_control();
    let path: Path = "a".parse().unwrap();
    let missing = RepositoryId::new(u64::MAX);
    let not_found = |id| SourceControlError::Access(AccessError::RepositoryNotFound(id));

    // Control: the admin reads and sees the history.
    assert!(
        source_control
            .read_file(&ada, repo.id, None, &path)
            .await
            .is_ok()
    );
    assert_eq!(
        source_control
            .history(&ada, repo.id, None, &path, Walk::Every)
            .await
            .map(|history| history.len()),
        Ok(1)
    );

    assert_eq!(
        source_control
            .read_file(&eve, repo.id, None, &path)
            .await
            .err(),
        Some(not_found(repo.id))
    );
    assert_eq!(
        source_control
            .history(&eve, repo.id, None, &path, Walk::Every)
            .await,
        Err(not_found(repo.id))
    );
    // Nothing else tells it from a repository that does not exist.
    assert_eq!(
        source_control
            .read_file(&ada, missing, None, &path)
            .await
            .err(),
        Some(not_found(missing))
    );
    assert_eq!(
        source_control
            .history(&ada, missing, None, &path, Walk::Every)
            .await,
        Err(not_found(missing))
    );
    assert_eq!(
        harness
            .repositories()
            .find_repository(&eve, &acme(), &"app".parse().unwrap())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(acme(), "app".parse().unwrap())
        ))
    );
    assert_eq!(
        try_stage(&harness, &repo, &eve, "work", "a", "x").await,
        Err(not_found(repo.id))
    );
}

/// A removed member loses access.
pub async fn a_removed_member_loses_access<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    repo.stage(&bob, &draft("work"), &[("a", "a\n")]).await;
    let path: Path = "a".parse().unwrap();
    let source_control = harness.source_control();
    assert!(
        harness
            .repositories()
            .find_repository(&bob, &acme(), &"app".parse().unwrap())
            .await
            .is_ok()
    );

    admin.remove(&bob).await;

    assert_eq!(
        repo.land(&bob, &draft("work"), "work").await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
    assert_eq!(
        source_control
            .history(&bob, repo.id, None, &path, Walk::Every)
            .await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
    // Control: the admin is unaffected, and re-adding the member does not restore its grants.
    assert!(
        source_control
            .history(&ada, repo.id, None, &path, Walk::Every)
            .await
            .is_ok()
    );
    admin.add(&bob, Role::Member).await;
    assert_eq!(
        source_control
            .history(&bob, repo.id, None, &path, Walk::Every)
            .await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
}

/// An authorisation decision whose backend is down.
struct Down;

#[async_trait::async_trait]
impl AuthorisationDecision for Down {
    async fn decide(
        &self,
        _subject: &Caller,
        _action: Action,
        _resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        Err(AuthorisationError::Backend("down".to_owned()))
    }
}

/// A failing authorisation backend refuses the call with its description.
pub async fn a_failing_authorisation_backend_refuses_the_call_with_its_description<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "a\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    let path: Path = "a".parse().unwrap();
    let down = SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: harness.landings(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation: Arc::new(Down),
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    );

    assert_eq!(
        down.read_file(&ada, repo.id, None, &path).await.err(),
        Some(SourceControlError::Access(AccessError::Authorisation(
            AuthorisationError::Backend("down".to_owned())
        )))
    );
    // Control: the same call over the working policy succeeds.
    assert!(
        harness
            .source_control()
            .read_file(&ada, repo.id, None, &path)
            .await
            .is_ok()
    );
}

/// A decision over `inner` that counts the calls deciding many resources and the paths decided
/// one at a time.
pub(super) struct CountsCalls {
    pub(super) inner: Arc<dyn AuthorisationDecision>,
    pub(super) many: AtomicU32,
    pub(super) single_paths: AtomicU32,
}

#[async_trait::async_trait]
impl AuthorisationDecision for CountsCalls {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        if matches!(resource, Resource::Path { .. }) {
            self.single_paths.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.decide(subject, action, resource).await
    }

    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        self.many.fetch_add(1, Ordering::SeqCst);
        self.inner.decide_all(subject, action, resources).await
    }
}

/// A landing asks an outside decision point about many paths together: once whether they may be
/// written, and once whether they may be read, which one question cannot ask since it names one
/// action.
pub async fn a_landing_of_many_paths_asks_the_decision_port_once_to_write_and_once_to_read<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(
        &ada,
        &draft("many"),
        &[("a", "a\n"), ("b/c", "c\n"), ("b/d", "d\n"), ("e", "e\n")],
    )
    .await;
    repo.stage(&ada, &draft("one"), &[("f", "f\n")]).await;
    let counted = Arc::new(CountsCalls {
        inner: harness.authorisation().clone(),
        many: AtomicU32::new(0),
        single_paths: AtomicU32::new(0),
    });
    let source_control = SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: harness.landings(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation: Arc::clone(&counted) as Arc<dyn AuthorisationDecision>,
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    );
    let landing = |message: &str| Landing {
        message: message.to_owned(),
        timestamp: 0,
    };

    source_control
        .land(&ada, repo.id, &draft("many"), landing("many"), None)
        .await
        .unwrap();

    assert_eq!(counted.many.load(Ordering::SeqCst), 2);
    assert_eq!(counted.single_paths.load(Ordering::SeqCst), 0);
    assert_eq!(repo.read("b/d").await.as_deref(), Some("d\n"));

    // Control: a landing of one path asks as often, so the count does not follow the paths.
    source_control
        .land(&ada, repo.id, &draft("one"), landing("one"), None)
        .await
        .unwrap();
    assert_eq!(counted.many.load(Ordering::SeqCst), 4);
}

/// The decision on `action` for `subject` on the whole of repository `repo` of `acme`.
async fn decision_on_repository<H: Deployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    subject: &Caller,
    action: Action,
) -> Decision {
    let resource = Resource::Repository {
        organisation: acme(),
        name: "app".parse().unwrap(),
        repository: repo.id,
    };
    harness
        .authorisation()
        .decide(subject, action, &resource)
        .await
        .unwrap()
}

/// A member holding `run` is allowed `run`; one holding only `write`, and a non member, are
/// denied; an admin is allowed; and `run` allows neither `read` nor `write`.
pub async fn a_member_holding_run_is_allowed_run_and_one_holding_write_is_not<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;

    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Run).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &eve, Action::Run).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &ada, Action::Run).await,
        Decision::Allow
    );

    admin.grant(&bob, "", Access::Run).await;
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Run).await,
        Decision::Allow
    );

    // Control: a member holding only `run` may neither read nor write.
    admin.ungrant(&bob, "", Access::Write).await;
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Run).await,
        Decision::Allow
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Read).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Write).await,
        Decision::Deny
    );

    // Control: `run` is asked of a repository, so it is denied on a path, even an admin's.
    let resource = Resource::Path {
        organisation: acme(),
        name: "app".parse().unwrap(),
        repository: repo.id,
        path: "src/a".parse().unwrap(),
    };
    for caller in [&ada, &bob] {
        assert_eq!(
            harness
                .authorisation()
                .decide(caller, Action::Run, &resource)
                .await,
            Ok(Decision::Deny)
        );
    }
}

/// A `run` grant with a non empty prefix is refused, and one for the whole repository is given.
pub async fn a_run_grant_with_a_prefix_is_refused<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;

    assert_eq!(
        admin.try_grant(&bob, "src", Access::Run).await,
        Err(MembersError::WholeRepositoryGrantOnPrefix)
    );
    // Control: a `write` grant on the same prefix is given, and `run` on the whole repository.
    assert_eq!(admin.try_grant(&bob, "src", Access::Write).await, Ok(()));
    assert_eq!(admin.try_grant(&bob, "", Access::Run).await, Ok(()));
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::Run).await,
        Decision::Allow
    );
}

/// A member holding `image_pull` is allowed `image_pull` and not `image_push`, and the other way
/// round; neither action is allowed to a holder of `write` or to a non member, an admin is
/// allowed both, and neither is asked of a path.
pub async fn an_image_grant_allows_its_own_action_and_no_other<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let cat = harness.caller("cat").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.add(&cat, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    admin.grant(&bob, "", Access::ImagePull).await;
    admin.grant(&cat, "", Access::ImagePush).await;

    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::ImagePull).await,
        Decision::Allow
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &cat, Action::ImagePush).await,
        Decision::Allow
    );
    // Neither includes the other, and the holder of `write` holds neither by it.
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::ImagePush).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &cat, Action::ImagePull).await,
        Decision::Deny
    );
    // Neither grants a plain action.
    assert_eq!(
        decision_on_repository(&harness, &repo, &cat, Action::Read).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &cat, Action::Run).await,
        Decision::Deny
    );
    // A non member is denied, an admin allowed both.
    assert_eq!(
        decision_on_repository(&harness, &repo, &eve, Action::ImagePull).await,
        Decision::Deny
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &ada, Action::ImagePull).await,
        Decision::Allow
    );
    assert_eq!(
        decision_on_repository(&harness, &repo, &ada, Action::ImagePush).await,
        Decision::Allow
    );

    // Control: a holder of `write` and `run` only holds neither image action.
    admin.ungrant(&bob, "", Access::ImagePull).await;
    admin.grant(&bob, "", Access::Run).await;
    assert_eq!(
        decision_on_repository(&harness, &repo, &bob, Action::ImagePull).await,
        Decision::Deny
    );

    let resource = Resource::Path {
        organisation: acme(),
        name: "app".parse().unwrap(),
        repository: repo.id,
        path: "src/a".parse().unwrap(),
    };
    for caller in [&ada, &cat] {
        for action in [Action::ImagePull, Action::ImagePush] {
            assert_eq!(
                harness
                    .authorisation()
                    .decide(caller, action, &resource)
                    .await,
                Ok(Decision::Deny)
            );
        }
    }
}

/// An image grant with a non empty prefix is refused, and one for the whole repository is given.
pub async fn an_image_grant_with_a_prefix_is_refused<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let _repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;

    for access in [Access::ImagePull, Access::ImagePush] {
        assert_eq!(
            admin.try_grant(&bob, "src", access).await,
            Err(MembersError::WholeRepositoryGrantOnPrefix)
        );
        // Control: the same grant for the whole repository is given.
        assert_eq!(admin.try_grant(&bob, "", access).await, Ok(()));
    }
}
