//! The contract of a landing and its record through the `PostgreSQL` adapters.

#[cfg(test)]
pub mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::{Jump, Skip};
use app::domain::store::tree::Tree;
use app::port::driven::index::derived_data::DerivedData;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::store::commits::{Commits, NewCommit};
use app::port::driving::workspaces::source_control::{Landing, SourceControl};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use ledger::domain::chain::breaks;
use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, Text};
use ledger::domain::landing::MAIN;
use ledger::domain::record::Commit;
use ledger::domain::who::CODEHUB;
use test_support::contract::{Deployment, draft, recorded_landing};
use tokio::task::JoinSet;

#[tokio::test]
async fn an_attempt_asked_again_leaves_what_was_recorded_since() {
    recorded_landing::an_attempt_asked_again_leaves_what_was_recorded_since::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_is_its_principals_and_its_workspaces() {
    recorded_landing::an_attempt_is_its_principals_and_its_workspaces::<Harness>().await;
}

#[tokio::test]
async fn a_draft_that_changes_nothing_is_refused_unless_its_attempt_landed() {
    recorded_landing::a_draft_that_changes_nothing_is_refused_unless_its_attempt_landed::<Harness>(
    )
    .await;
}

#[tokio::test]
async fn a_permission_taken_away_before_the_move_refuses_the_landing() {
    recorded_landing::a_permission_taken_away_before_the_move_refuses_the_landing::<Harness>()
        .await;
}

#[tokio::test]
async fn an_outsides_answers_are_recorded_and_grow_old() {
    recorded_landing::an_outsides_answers_are_recorded_and_grow_old::<Harness>().await;
}

#[tokio::test]
async fn a_conflict_names_no_path_the_caller_may_not_read() {
    recorded_landing::a_conflict_names_no_path_the_caller_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_answer_is_lost_lands_once() {
    recorded_landing::a_landing_whose_answer_is_lost_lands_once::<Harness>().await;
}

#[tokio::test]
async fn a_hold_that_ended_is_taken_again_once() {
    recorded_landing::a_hold_that_ended_is_taken_again_once::<Harness>().await;
}

#[tokio::test]
async fn a_version_records_how_it_was_made() {
    recorded_landing::a_version_records_how_it_was_made::<Harness>().await;
}

/// Lands `n` through a server of the version before, which writes the commit and moves `main`
/// without recording it.
#[cfg(test)]
async fn land_unrecorded(harness: &Harness, repository: RepositoryId, n: i64) -> Address {
    loop {
        let main = harness.log().read_ref(repository, Ref::Main).await.unwrap();
        let changeset = Changeset {
            parents: main.into_iter().collect(),
            author: "ada".to_owned(),
            timestamp: n,
            message: format!("unrecorded {n}"),
            changes: BTreeMap::new(),
        };
        // It changes nothing, so its root folder is its parent's.
        let derived = harness.derived();
        let (root, folders, skip) = if let Some(main) = main {
            let root = derived.root(repository, main).await.unwrap();
            let parent = derived.skip(repository, main).await.unwrap().unwrap();
            let skip = Skip {
                depth: parent.depth + 1,
                parent: Some(main),
                jump: Some(Jump {
                    changeset: main,
                    depth: parent.depth,
                }),
            };
            (root, BTreeMap::new(), skip)
        } else {
            let folder = Tree::default();
            let root = folder.address().unwrap();
            (root, BTreeMap::from([(root, folder)]), Skip::ROOT)
        };
        let commit = NewCommit {
            encoding: changeset.encode().unwrap(),
            root,
            folders,
            skip,
            adds: Vec::new(),
        };
        let new = commit.id();
        harness.commits().write(repository, &commit).await.unwrap();
        let swapped = harness
            .log()
            .compare_and_swap(repository, Ref::Main, main, new)
            .await;
        match swapped {
            Ok(()) => return new,
            Err(ChangesetLogError::RefMoved { .. }) => {}
            Err(error) => panic!("{error}"),
        }
    }
}

/// Servers that record landings and one of the version before, landing on one `main` at once: the
/// record has no gap and no overlap, each landing recorded is one move onto its own parent, and
/// what the other server moved is recorded as codehub's moves over an interval.
#[tokio::test]
async fn servers_before_and_after_the_ledger_leave_one_order() {
    let harness = Harness::with_pool(8).await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let names: Vec<String> = (0..12).map(|n| format!("d{n}")).collect();
    for name in &names {
        repo.stage(&ada, &draft(name), &[(name, "1\n")]).await;
    }
    let servers = [harness.source_control(), harness.source_control()].map(|server| {
        let attempts = LandingAttempts::new(NonZeroU32::new(100).unwrap());
        Arc::new(server.with_landing_attempts(attempts))
    });
    let mut landings = JoinSet::new();
    for (name, server) in names.iter().zip(servers.iter().cycle()) {
        let (name, server, ada, id) = (name.clone(), server.clone(), ada.clone(), repo.id);
        landings.spawn(async move {
            let landing = Landing {
                message: name.clone(),
                timestamp: 0,
            };
            server.land(&ada, id, &draft(&name), landing, None).await
        });
    }
    let mut unrecorded = BTreeSet::new();
    for n in 0..6 {
        unrecorded.insert(land_unrecorded(&harness, repo.id, n).await);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let recorded = landings.join_all().await;
    // One landing more, for what was moved after the last.
    repo.stage(&ada, &draft("last"), &[("last", "1\n")]).await;
    let last = repo.land(&ada, &draft("last"), "last").await.unwrap();

    // Every commit of `main`, oldest first, by its place.
    let mut chain = Vec::new();
    let mut at = Some(last);
    while let Some(commit) = at {
        chain.push(commit);
        let changeset = harness.log().get(repo.id, commit).await.unwrap();
        at = changeset.parents.first().copied();
    }
    chain.reverse();
    assert_eq!(chain.len(), 12 + 6 + 1);
    let place = |commit: Option<Commit>| match commit {
        None => 0,
        Some(commit) => {
            let CommitName::Stored(name) = commit.name else {
                panic!("a name of Git's");
            };
            let commit = Address::from_digest(name);
            1 + chain.iter().position(|at| *at == commit).unwrap()
        }
    };

    let of = Count::new(repo.id.value()).unwrap();
    let ledger = harness.ledger();
    let moves = ledger
        .moves(of, &Text::from(MAIN), Count::ZERO)
        .await
        .unwrap();
    assert_eq!(breaks(&moves), Vec::new());
    let mut reached = 0;
    let mut in_intervals = BTreeSet::new();
    for movement in &moves {
        let given = &movement.record.given;
        assert_eq!(place(given.before), reached);
        let before = reached;
        reached = place(given.after);
        assert!(before < reached);
        if given.header.who.principal == CODEHUB {
            assert!(given.arrived.is_empty());
            assert_eq!((given.rules, given.judge, given.used), (None, None, None));
            in_intervals.extend(chain[before..reached].iter().copied());
        } else {
            assert_eq!(reached, before + 1, "a landing moves by its own commit");
            assert_eq!(given.arrived.len(), 1);
        }
    }
    assert_eq!(reached, chain.len());
    assert_eq!(in_intervals, unrecorded);
    for landed in recorded {
        let landed = landed.unwrap();
        let movement = &moves[usize::try_from(landed.position).unwrap() - 1];
        assert_eq!(
            movement.record.given.after.map(|after| after.name),
            Some(CommitName::Stored(*landed.changeset.digest()))
        );
    }
}

#[tokio::test]
async fn an_answer_is_as_old_as_its_question() {
    recorded_landing::an_answer_is_as_old_as_its_question::<Harness>().await;
}

#[tokio::test]
async fn many_paths_are_asked_about_side_by_side() {
    recorded_landing::many_paths_are_asked_about_side_by_side::<Harness>().await;
}

#[tokio::test]
async fn an_outside_too_slow_for_its_limit_refuses_within_one_round() {
    recorded_landing::an_outside_too_slow_for_its_limit_refuses_within_one_round::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_nobody_can_judge_is_not_known() {
    recorded_landing::an_attempt_nobody_can_judge_is_not_known::<Harness>().await;
}

#[tokio::test]
async fn a_proposals_conflict_names_no_path_the_caller_may_not_read() {
    recorded_landing::a_proposals_conflict_names_no_path_the_caller_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn an_answer_does_not_age_while_large_files_are_read() {
    recorded_landing::an_answer_does_not_age_while_large_files_are_read::<Harness>().await;
}

#[tokio::test]
async fn an_answer_past_half_its_limit_is_asked_for_again() {
    recorded_landing::an_answer_past_half_its_limit_is_asked_for_again::<Harness>().await;
}

#[tokio::test]
async fn one_slow_answer_ends_the_landing_at_the_limit() {
    recorded_landing::one_slow_answer_ends_the_landing_at_the_limit::<Harness>().await;
}
