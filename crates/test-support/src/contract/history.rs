//! Reading a path's history through the in-memory adapters.

use crate::contract::merged::merged;
use crate::contract::{Deployment, Repo, draft};
use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::port::driven::index::derived_data::DerivedData;
use app::port::driven::ledger::changeset_log::ChangesetLog;
use app::port::driving::workspaces::source_control::LandError;
use app::port::driving::workspaces::source_control::{SourceControl, Walk};
use app::use_case::index::ancestry::is_first_parent_ancestor;
use std::collections::BTreeMap;

/// A path history query returns its version chain newest first.
pub async fn a_path_history_query_returns_its_version_chain_newest_first<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let mut landed = Vec::new();
    for (message, files) in [
        ("1", &[("a", "a1"), ("b", "b1")][..]),
        ("2", &[("b", "b2")]),
        ("3", &[("a", "a3")]),
        ("4", &[("b", "b4")]),
        ("5", &[("a", "a5")]),
    ] {
        let draft = draft(message);
        repo.stage(&ada, &draft, files).await;
        landed.push(repo.land(&ada, &draft, message).await.unwrap());
    }
    let main = repo.main().await.unwrap();
    assert_eq!(landed.last(), Some(&main));
    assert_eq!(repo.read("a").await.as_deref(), Some("a5"));

    let a = harness
        .source_control()
        .history(
            &ada,
            repo.id,
            Some(main),
            &"a".parse().unwrap(),
            Walk::Every,
        )
        .await
        .unwrap();
    assert_eq!(
        a.iter().map(|node| node.changeset).collect::<Vec<_>>(),
        [landed[4], landed[2], landed[0]]
    );
    assert_eq!(
        a.iter().map(|node| node.file.content).collect::<Vec<_>>(),
        [Address::of(b"a5"), Address::of(b"a3"), Address::of(b"a1")]
    );

    let b = harness
        .source_control()
        .history(
            &ada,
            repo.id,
            Some(main),
            &"b".parse().unwrap(),
            Walk::Every,
        )
        .await
        .unwrap();
    assert_eq!(
        b.iter().map(|node| node.changeset).collect::<Vec<_>>(),
        [landed[3], landed[1], landed[0]]
    );
}

/// A history query without a changeset reads at main.
pub async fn a_history_query_without_a_changeset_reads_at_main<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let path = "a".parse().unwrap();
    let source_control = harness.source_control();

    // Before anything lands there is no `main`, and so no version.
    assert_eq!(
        source_control
            .history(&ada, repo.id, None, &path, Walk::Every)
            .await,
        Ok(Vec::new())
    );

    let mut landed = Vec::new();
    for message in ["1", "2"] {
        let draft = draft(message);
        repo.stage(&ada, &draft, &[("a", message)]).await;
        landed.push(repo.land(&ada, &draft, message).await.unwrap());
    }
    let at_main = source_control
        .history(&ada, repo.id, None, &path, Walk::Every)
        .await
        .unwrap();
    assert_eq!(
        at_main
            .iter()
            .map(|node| node.changeset)
            .collect::<Vec<_>>(),
        [landed[1], landed[0]]
    );
    // Control: an explicit changeset still reads there, not at `main`.
    let at_first = source_control
        .history(&ada, repo.id, Some(landed[0]), &path, Walk::Every)
        .await
        .unwrap();
    assert_eq!(
        at_first
            .iter()
            .map(|node| node.changeset)
            .collect::<Vec<_>>(),
        [landed[0]]
    );
}

/// A history query returns each version's landing message.
pub async fn a_history_query_returns_each_versions_landing_message<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    for (name, message, content) in [("one", "add a", "a1"), ("two", "change a", "a2")] {
        let draft = draft(name);
        repo.stage(&ada, &draft, &[("a", content)]).await;
        repo.land(&ada, &draft, message).await.unwrap();
    }

    let versions = harness
        .source_control()
        .history(&ada, repo.id, None, &"a".parse().unwrap(), Walk::Every)
        .await
        .unwrap();

    assert_eq!(
        versions
            .iter()
            .map(|version| version.message.as_str())
            .collect::<Vec<_>>(),
        ["change a", "add a"]
    );
}

/// Each landing records its changeset's depth and jump, as the jump rule gives them from its
/// parent's entry.
pub async fn each_landing_records_its_changesets_skip_entry<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let mut landed: Vec<(Address, Skip)> = Vec::new();
    for n in 0..16 {
        let name = n.to_string();
        let draft = draft(&name);
        repo.stage(&ada, &draft, &[("a", &name)]).await;
        let id = repo.land(&ada, &draft, &name).await.unwrap();
        let expected = match landed.last() {
            None => Skip::ROOT,
            Some((parent_id, parent)) => {
                let jumped = parent.jump.and_then(|jump| {
                    landed
                        .iter()
                        .find(|(id, _)| *id == jump.changeset)
                        .map(|(_, skip)| *skip)
                });
                Skip::child(*parent_id, parent, jumped.as_ref())
            }
        };
        assert_eq!(
            harness.derived().skip(repo.id, id).await,
            Ok(Some(expected))
        );
        landed.push((id, expected));
    }
}

/// Ancestry follows first parents only, and derives the entries of changesets appended without
/// them.
pub async fn ancestry_follows_first_parents_and_derives_missing_entries<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let append = async |parents: Vec<Address>, message: &str| {
        let changeset = Changeset {
            parents,
            author: "ada".to_owned(),
            timestamp: 0,
            message: message.to_owned(),
            changes: BTreeMap::new(),
        };
        harness.log().append(repo.id, changeset).await.unwrap()
    };
    let root = append(Vec::new(), "root").await;
    let first = append(vec![root], "first").await;
    let side = append(vec![root], "side").await;
    let merge = append(vec![first, side], "merge").await;
    assert_eq!(harness.derived().skip(repo.id, merge).await, Ok(None));

    let is_ancestor = async |ancestor, descendant| {
        is_first_parent_ancestor::<LandError>(
            &**harness.log(),
            &**harness.derived(),
            repo.id,
            ancestor,
            descendant,
        )
        .await
        .unwrap()
    };
    assert!(is_ancestor(root, merge).await);
    assert!(is_ancestor(first, merge).await);
    assert!(is_ancestor(merge, merge).await);
    assert!(!is_ancestor(side, merge).await);
    assert!(!is_ancestor(merge, first).await);
}

/// The changesets of `f`'s history at `at`.
async fn changesets<H: Deployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    caller: &Caller,
    at: Address,
    walk: Walk,
) -> Vec<Address> {
    harness
        .source_control()
        .history(caller, repo.id, Some(at), &"f".parse().unwrap(), walk)
        .await
        .unwrap()
        .iter()
        .map(|version| version.changeset)
        .collect()
}

/// A history through a two-parent merge lists each version once, newest first.
pub async fn a_history_through_a_merge_lists_each_version_once_in_order<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 30).await;

    assert_eq!(
        changesets(&harness, &repo, &ada, history.merge, Walk::Every).await,
        [history.merge, history.right, history.left, history.base]
    );
}

/// Versions with one timestamp are listed by changeset identifier.
pub async fn a_history_orders_versions_of_one_timestamp_by_changeset<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 20).await;
    let mut sides = [history.left, history.right];
    sides.sort();

    assert_eq!(
        changesets(&harness, &repo, &ada, history.merge, Walk::Every).await,
        [history.merge, sides[0], sides[1], history.base]
    );
}

/// A first-parent history follows the first previous version only.
pub async fn a_first_parent_history_follows_the_first_previous_version<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 30).await;

    assert_eq!(
        changesets(&harness, &repo, &ada, history.merge, Walk::FirstPrevious).await,
        [history.merge, history.left, history.base]
    );
}
