//! The store's commits (ADR 0113 "Writing"): what one write leaves, how long it is held, and the
//! marks it removes or is refused by.

use std::collections::BTreeMap;

use app::domain::ledger::changeset::Changeset;
use app::domain::store::address::Address;
use app::domain::store::ancestry::{Jump, Skip};
use app::domain::store::tree::Tree;
use app::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::store::collection_marks::{CollectionMarks, Mark};
use app::port::driven::store::commits::{Commits, CommitsError, HOLD, NewCommit};
use app::port::driven::store::object_store::ObjectStoreError;
use app::port::driving::workspaces::source_control::{LandError, SourceControlError};
use app::use_case::environment::BackgroundEnvironment;

use crate::contract::{Deployment, RealTime, draft};

/// A changeset with no changes, told apart by `message`.
fn changeset(message: &str) -> Changeset {
    Changeset {
        parents: Vec::new(),
        author: "ada".to_owned(),
        timestamp: 1,
        message: message.to_owned(),
        changes: BTreeMap::new(),
    }
}

/// `changeset` with an empty root folder, a skip list entry of its own and the objects `adds`.
fn commit(changeset: &Changeset, adds: Vec<Address>) -> NewCommit {
    let folder = Tree::default();
    let root = folder.address().unwrap();
    let parent = Address::of(b"parent");
    NewCommit {
        encoding: changeset.encode().unwrap(),
        root,
        folders: BTreeMap::from([(root, folder)]),
        skip: Skip {
            depth: 7,
            parent: Some(parent),
            jump: Some(Jump {
                changeset: parent,
                depth: 6,
            }),
        },
        adds,
    }
}

/// One write leaves the commit, its root, its folders and its skip list entry, each in the
/// repository written to alone, and is held an hour by the store's clock; writing it again leaves
/// the same and holds it anew.
pub async fn a_commit_is_written_with_all_it_carries_and_held_an_hour<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await.id;
    let other = deployment.repository(&ada, "other").await.id;
    let changeset = changeset("one");
    let commit = commit(&changeset, Vec::new());
    let id = commit.id();
    assert_eq!(Ok(id), changeset.id());

    for _ in 0..2 {
        let before = RealTime.now();
        let until = deployment.commits().write(repo, &commit).await.unwrap();
        // The database's clock is this machine's; the second either side is for the rounding.
        assert!(until > before + HOLD - 2, "{until} after {before}");
        assert!(until < RealTime.now() + HOLD + 2, "{until} after {before}");

        let (log, derived) = (deployment.log(), deployment.derived());
        assert_eq!(log.get(repo, id).await, Ok(changeset.clone()));
        assert_eq!(derived.root(repo, id).await, Ok(commit.root));
        assert_eq!(derived.tree(repo, commit.root).await, Ok(Tree::default()));
        assert_eq!(derived.skip(repo, id).await, Ok(Some(commit.skip)));
    }
    assert_eq!(HOLD, 3600);
    assert_eq!(
        deployment.log().get(other, id).await,
        Err(ChangesetLogError::NotFound(id))
    );
    assert_eq!(
        deployment.derived().root(other, id).await,
        Err(DerivedDataError::NotFound(id))
    );
}

/// A write removes the marks of the objects the commit adds, and no other's; where a sweep has
/// claimed one, it is answered as missing and nothing is written.
pub async fn a_commit_removes_the_marks_of_what_it_adds_or_is_refused<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await.id;
    let marks = deployment.marks();
    let (added, claimed, other) = (
        Address::of(b"added"),
        Address::of(b"claimed"),
        Address::of(b"other"),
    );
    marks
        .mark(repo, &[added, claimed, other], 10)
        .await
        .unwrap();
    assert_eq!(marks.claim(repo, &[claimed]).await, Ok(vec![claimed]));

    let refused = commit(&changeset("refused"), vec![claimed]);
    assert_eq!(
        deployment.commits().write(repo, &refused).await,
        Err(CommitsError::Missing(claimed))
    );
    let id = refused.id();
    assert_eq!(
        deployment.log().get(repo, id).await,
        Err(ChangesetLogError::NotFound(id))
    );
    assert_eq!(
        deployment.derived().root(repo, id).await,
        Err(DerivedDataError::NotFound(id))
    );
    assert_eq!(
        deployment.derived().tree(repo, refused.root).await,
        Err(DerivedDataError::NotFound(refused.root))
    );
    assert_eq!(deployment.derived().skip(repo, id).await, Ok(None));

    let written = commit(&changeset("written"), vec![added]);
    deployment.commits().write(repo, &written).await.unwrap();
    let mut left = marks.marks(repo).await.unwrap();
    left.sort_by_key(|mark| mark.claimed);
    assert_eq!(
        left,
        [(other, false), (claimed, true)].map(|(address, claimed)| Mark {
            address,
            marked_at: 10,
            claimed,
        })
    );
}

/// A landing whose file a sweep has claimed is answered as missing and leaves `main`; one whose
/// file is marked and not claimed lands, and the mark is gone.
pub async fn a_landing_names_only_files_no_sweep_has_claimed<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let marks = deployment.marks();
    repo.stage(&ada, &draft("claimed"), &[("a", "claimed\n")])
        .await;
    repo.stage(&ada, &draft("marked"), &[("b", "marked\n")])
        .await;
    let (claimed, marked) = (Address::of(b"claimed\n"), Address::of(b"marked\n"));
    marks.mark(repo.id, &[claimed, marked], 10).await.unwrap();
    assert_eq!(marks.claim(repo.id, &[claimed]).await, Ok(vec![claimed]));

    assert_eq!(
        repo.land(&ada, &draft("claimed"), "claimed").await,
        Err(SourceControlError::Land(LandError::Objects(
            ObjectStoreError::NotFound(claimed)
        )))
    );
    assert_eq!(repo.main().await, None);

    let landed = repo.land(&ada, &draft("marked"), "marked").await.unwrap();
    assert_eq!(
        deployment.log().read_ref(repo.id, Ref::Main).await,
        Ok(Some(landed))
    );
    let left = marks.marks(repo.id).await.unwrap();
    assert_eq!(
        left.iter().map(|mark| mark.address).collect::<Vec<_>>(),
        [claimed]
    );
}
