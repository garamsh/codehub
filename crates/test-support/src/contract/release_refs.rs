//! The release refs: the rules of ADR 0074, through the source-control port.

use crate::contract::access::Admin;
use crate::contract::merged::append;
use crate::contract::{Deployment, Repo, draft};
use app::domain::access::principal::Caller;
use app::domain::source::address::Address;
use app::domain::source::path::Path;
use app::domain::source::release::{ReleaseName, ReleaseRef};
use app::port::driven::access::authorisation_decision::{
    Action, AuthorisationDecision, Decision, Resource,
};
use app::port::driven::access::membership::{Access, Role};
use app::port::driven::source::changeset_log::{ChangesetLog, Ref};
use app::port::driving::access::AccessError;
use app::port::driving::access::members::MembersError;
use app::port::driving::source::source_control::{
    ReleaseChange, ReleaseError, SourceControl, SourceControlError,
};

fn name(name: &str) -> ReleaseName {
    name.parse().unwrap()
}

fn folder(path: &str) -> Path {
    path.parse().unwrap()
}

/// Lands three changesets on `main`, oldest first.
async fn three<H: Deployment>(repo: &Repo<'_, H>, ada: &Caller) -> [Address; 3] {
    let mut landed = Vec::new();
    for content in ["1", "2", "3"] {
        let draft = draft(content);
        repo.stage(ada, &draft, &[("src/f", content)]).await;
        landed.push(repo.land(ada, &draft, content).await.unwrap());
    }
    landed.try_into().unwrap()
}

/// Moves the last-green `reference` to `at`, as passing checks would.
async fn pass<H: Deployment>(repo: &Repo<'_, H>, reference: Ref, at: Address) {
    let log = repo.harness.log();
    let held = log.read_ref(repo.id, reference.clone()).await.unwrap();
    log.compare_and_swap(repo.id, reference, held, at)
        .await
        .unwrap();
}

async fn create<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    release: &str,
    target: Address,
    folder: Option<Path>,
) -> Result<ReleaseRef, SourceControlError> {
    let change = ReleaseChange::Create { target, folder };
    repo.harness
        .source_control()
        .put_release_ref(caller, repo.id, &name(release), change)
        .await
}

async fn advance<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    release: &str,
    expected: Address,
    target: Address,
) -> Result<ReleaseRef, SourceControlError> {
    let change = ReleaseChange::Move { expected, target };
    repo.harness
        .source_control()
        .put_release_ref(caller, repo.id, &name(release), change)
        .await
}

async fn delete<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    release: &str,
    expected: Address,
) -> Result<(), SourceControlError> {
    repo.harness
        .source_control()
        .delete_release_ref(caller, repo.id, &name(release), expected)
        .await
}

fn refused<T>(error: ReleaseError) -> Result<T, SourceControlError> {
    Err(SourceControlError::Release(error))
}

/// A release ref is created at or before last-green on `main`, and nowhere else.
pub async fn a_release_ref_is_created_only_at_or_before_last_green<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, third] = three(&repo, &ada).await;
    assert_eq!(
        create(&repo, &ada, "v1", first, None).await,
        refused(ReleaseError::NotGreen { last_green: None })
    );
    pass(&repo, Ref::LastGreen, second).await;
    let side = append(&repo, &[first], "ada", 9, &[("side", "s")]).await;

    for target in [third, side] {
        assert_eq!(
            create(&repo, &ada, "v1", target, None).await,
            refused(ReleaseError::NotGreen {
                last_green: Some(second)
            })
        );
    }
    assert_eq!(
        create(&repo, &ada, "v1", second, None)
            .await
            .map(|r| r.target),
        Ok(second)
    );
    assert_eq!(
        create(&repo, &ada, "v0", first, None)
            .await
            .map(|r| r.target),
        Ok(first)
    );
}

/// A ref that names a folder is bounded by that folder's last-green, and keeps the folder.
pub async fn a_release_ref_keeps_its_folder_and_is_bounded_by_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, third] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, third).await;
    pass(&repo, Ref::FolderLastGreen(folder("src")), first).await;

    assert_eq!(
        create(&repo, &ada, "src/v1", second, Some(folder("src"))).await,
        refused(ReleaseError::NotGreen {
            last_green: Some(first)
        })
    );
    let created = create(&repo, &ada, "src/v1", first, Some(folder("src")))
        .await
        .unwrap();
    assert_eq!(created.folder, Some(folder("src")));
    assert_eq!(
        advance(&repo, &ada, "src/v1", first, third).await,
        refused(ReleaseError::NotGreen {
            last_green: Some(first)
        })
    );

    pass(&repo, Ref::FolderLastGreen(folder("src")), second).await;
    let moved = advance(&repo, &ada, "src/v1", first, second).await.unwrap();
    assert_eq!(moved.folder, Some(folder("src")));
}

/// A release ref moves forward on `main` only.
pub async fn a_release_ref_moves_only_forward<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, third] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, third).await;
    create(&repo, &ada, "v1", second, None).await.unwrap();

    assert_eq!(
        advance(&repo, &ada, "v1", second, first).await,
        refused(ReleaseError::Backward { current: second })
    );
    assert_eq!(
        advance(&repo, &ada, "v1", second, third)
            .await
            .map(|r| r.target),
        Ok(third)
    );
}

/// Each change is a compare-and-swap on the one ref it names.
pub async fn a_release_ref_changes_only_from_where_it_is_expected<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, third] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, third).await;
    create(&repo, &ada, "v1", second, None).await.unwrap();
    let moved = ReleaseError::Moved {
        current: Some(second),
    };

    assert_eq!(
        create(&repo, &ada, "v1", third, None).await,
        refused(moved.clone())
    );
    assert_eq!(
        advance(&repo, &ada, "v1", first, third).await,
        refused(moved.clone())
    );
    assert_eq!(delete(&repo, &ada, "v1", first).await, refused(moved));
    assert_eq!(
        advance(&repo, &ada, "v2", first, third).await,
        refused(ReleaseError::Moved { current: None })
    );
    // Control: another ref of the repository changes on its own.
    create(&repo, &ada, "v2", first, None).await.unwrap();
    assert!(advance(&repo, &ada, "v1", second, third).await.is_ok());
}

/// A deleted name is gone and may be created again, even behind where it was.
pub async fn a_deleted_release_ref_may_be_created_again<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, _] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, second).await;
    create(&repo, &ada, "v1", second, None).await.unwrap();

    delete(&repo, &ada, "v1", second).await.unwrap();

    assert_eq!(
        delete(&repo, &ada, "v1", second).await,
        refused(ReleaseError::Missing(name("v1")))
    );
    assert!(create(&repo, &ada, "v1", first, None).await.is_ok());
}

/// `read` on the repository reads the refs; only `release` changes the release refs, and `write`
/// does not.
pub async fn release_refs_are_read_with_read_and_changed_with_release<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, third] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, second).await;
    pass(&repo, Ref::FolderLastGreen(folder("src")), first).await;
    create(&repo, &ada, "v1", first, None).await.unwrap();
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Read).await;
    admin.grant(&bob, "", Access::Write).await;
    let source_control = harness.source_control();

    let refs = source_control.refs(&bob, repo.id).await.unwrap();
    assert_eq!(refs.main, Some(third));
    assert_eq!(refs.last_green, Some(second));
    assert_eq!(refs.folders.get(&folder("src")), Some(&first));
    assert_eq!(
        refs.releases,
        [ReleaseRef {
            name: name("v1"),
            target: first,
            folder: None
        }]
    );
    let denied = Err(SourceControlError::Access(AccessError::Denied(
        Action::Release,
    )));
    assert_eq!(create(&repo, &bob, "v2", first, None).await, denied);
    assert_eq!(
        delete(&repo, &bob, "v1", first).await,
        Err(SourceControlError::Access(AccessError::Denied(
            Action::Release
        )))
    );
    assert_eq!(
        source_control.refs(&eve, repo.id).await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );

    admin.grant(&bob, "", Access::Release).await;
    assert!(create(&repo, &bob, "v2", first, None).await.is_ok());
}

/// A reader of one folder is listed that folder's refs and the refs of no folder, and no other
/// folder's.
pub async fn a_folder_reader_lists_no_other_folders_refs<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let [first, second, _] = three(&repo, &ada).await;
    pass(&repo, Ref::LastGreen, second).await;
    pass(&repo, Ref::FolderLastGreen(folder("src")), first).await;
    pass(&repo, Ref::FolderLastGreen(folder("docs")), first).await;
    create(&repo, &ada, "all", first, None).await.unwrap();
    create(&repo, &ada, "docs", first, Some(folder("docs")))
        .await
        .unwrap();
    create(&repo, &ada, "src", first, Some(folder("src")))
        .await
        .unwrap();
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "docs", Access::Read).await;

    let refs = harness.source_control().refs(&bob, repo.id).await.unwrap();

    assert_eq!(refs.last_green, Some(second));
    assert_eq!(
        refs.folders.into_keys().collect::<Vec<_>>(),
        [folder("docs")]
    );
    let listed: Vec<ReleaseName> = refs.releases.into_iter().map(|held| held.name).collect();
    assert_eq!(listed, [name("all"), name("docs")]);
}

/// `release` is granted for the whole repository only, and no other action includes it or is
/// included by it.
pub async fn release_is_its_own_action_on_the_whole_repository<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    let resource = Resource::Repository {
        organisation: "acme".parse().unwrap(),
        name: "app".parse().unwrap(),
        repository: repo.id,
    };
    let decide = async |action| {
        harness
            .authorisation()
            .decide(bob.principal(), action, &resource)
            .await
            .unwrap()
    };
    let others = [
        Action::Read,
        Action::Write,
        Action::Run,
        Action::ImagePull,
        Action::ImagePush,
    ];

    assert_eq!(
        admin.try_grant(&bob, "src", Access::Release).await,
        Err(MembersError::WholeRepositoryGrantOnPrefix)
    );
    for access in [
        Access::Read,
        Access::Write,
        Access::Run,
        Access::ImagePull,
        Access::ImagePush,
    ] {
        admin.grant(&bob, "", access).await;
    }
    assert_eq!(decide(Action::Release).await, Decision::Deny);

    let carol = harness.caller("carol").await;
    admin.add(&carol, Role::Member).await;
    admin.grant(&carol, "", Access::Release).await;
    for action in others {
        let decision = harness
            .authorisation()
            .decide(carol.principal(), action, &resource)
            .await
            .unwrap();
        assert_eq!(decision, Decision::Deny, "{action:?}");
    }
    let decision = harness
        .authorisation()
        .decide(carol.principal(), Action::Release, &resource)
        .await
        .unwrap();
    assert_eq!(decision, Decision::Allow);
}
