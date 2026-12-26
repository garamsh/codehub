//! Uploads and holds (ADR 0113): what a holder is granted, what an acceptance answers and holds,
//! and what the sweep of uploads removes.

use std::collections::BTreeSet;
use std::sync::Arc;

use app::domain::checks::job::JobId;
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::upload::{HeldBy, UploadId};
use app::domain::workspaces::draft::DraftId;
use app::port::driven::store::content_holds::ContentHolds;
use app::port::driven::store::object_store::Holder;
use app::port::driving::store::upload::{
    ACCEPT_BYTES, Acceptance, Upload, UploadAnswer, UploadsError,
};
use app::use_case::store::upload::{
    ABANDONED_AFTER, HOLD_OUTLIVES, SweepPorts, UploadPorts, UploadSweep, accept, grant_uploads,
};

use crate::contract::{At, Deployment, Repo, draft};

/// The largest content the scenarios grant.
const MAX_SIZE: u64 = 1024;

/// The ports uploads go through in `deployment`.
pub fn ports<D: Deployment>(deployment: &D) -> UploadPorts {
    UploadPorts {
        incoming: deployment.objects().clone(),
        objects: deployment.objects().clone(),
        marks: deployment.marks().clone(),
        holds: deployment.holds().clone(),
    }
}

/// `caller`'s draft `name`, as a holder.
pub fn draft_of(caller: &Caller, name: &str) -> HeldBy {
    HeldBy::Draft(DraftId {
        principal: caller.principal().id(),
        name: draft(name),
    })
}

/// What `held_by` is told when it asks to upload `content`.
pub async fn ask<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    content: &str,
) -> UploadAnswer {
    ask_at(repo, held_by, content, 0).await
}

/// What `held_by` is told when it asks to upload `content` at `now`.
pub async fn ask_at<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    content: &str,
    now: i64,
) -> UploadAnswer {
    let contents = [Upload {
        address: Address::of(content.as_bytes()),
        size: content.len() as u64,
    }];
    let mut answers = grant_uploads(
        &ports(repo.harness),
        repo.id,
        held_by,
        &BTreeSet::new(),
        Holder::Client,
        &contents,
        MAX_SIZE,
        now,
    )
    .await
    .unwrap();
    assert_eq!(answers.len(), 1);
    answers.remove(0)
}

/// Grants `held_by` an upload of `content` and stands in for its client sending the bytes under
/// the grant; returns the upload's id.
pub async fn upload<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    content: &str,
) -> UploadId {
    match ask(repo, held_by, content).await {
        UploadAnswer::Granted { upload, .. } => {
            repo.harness
                .objects()
                .arrive(repo.id, upload, content.as_bytes().to_vec());
            upload
        }
        held @ UploadAnswer::Held(_) => panic!("not granted: {held:?}"),
    }
}

/// How the acceptance of `upload` for `held_by` is answered at `now`.
pub async fn accepted<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    upload: UploadId,
    now: i64,
) -> Acceptance {
    let answers = accept(&ports(repo.harness), repo.id, held_by, &[upload], now)
        .await
        .unwrap();
    assert_eq!(answers, [(upload, answers[0].1)]);
    answers[0].1
}

async fn holds<D: Deployment>(repo: &Repo<'_, D>, held_by: &HeldBy, content: &str) -> bool {
    let address = Address::of(content.as_bytes());
    repo.harness
        .holds()
        .held(repo.id, held_by, &[address])
        .await
        .unwrap()
        .contains(&address)
}

/// The sweep of uploads in `deployment` at `now`.
fn sweep<D: Deployment>(deployment: &D, now: i64) -> UploadSweep<At> {
    UploadSweep {
        ports: SweepPorts {
            incoming: deployment.objects().clone(),
            holds: deployment.holds().clone(),
            drafts: deployment.drafts().clone(),
            queue: deployment.queue().clone(),
        },
        environment: Arc::new(At(now)),
    }
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap()
}

/// An upload granted to another holder and one never granted are both answered as missing,
/// whether or not the store holds the content; the holder's own is accepted.
pub async fn another_holders_upload_and_one_never_granted_are_answered_alike<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (ada_work, bob_work) = (draft_of(&ada, "work"), draft_of(&bob, "work"));
    // `stored` is in the store already, under a grant of Ada's; `fresh` is not.
    let stored = upload(&repo, &ada_work, "stored").await;
    assert_eq!(
        accepted(&repo, &ada_work, stored, 1).await,
        Acceptance::Accepted(Address::of(b"stored"))
    );
    for content in ["stored", "fresh"] {
        let bobs = upload(&repo, &bob_work, content).await;
        let never = UploadId::from_bytes([7; 16]);

        assert_eq!(
            accepted(&repo, &ada_work, bobs, 2).await,
            Acceptance::Missing
        );
        assert_eq!(
            accepted(&repo, &ada_work, never, 2).await,
            Acceptance::Missing
        );
        // The control: the same upload is accepted for the holder it was granted to.
        assert_eq!(
            accepted(&repo, &bob_work, bobs, 2).await,
            Acceptance::Accepted(Address::of(content.as_bytes()))
        );
    }
    assert!(!holds(&repo, &ada_work, "fresh").await);
}

/// Two holders who upload the same bytes both hold them, whichever is accepted first, and the
/// later acceptance takes nothing from the earlier.
pub async fn two_holders_of_the_same_bytes_each_hold_them_whichever_is_accepted_first<
    D: Deployment,
>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let carol = deployment.caller("carol").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (ada_work, bob_work) = (draft_of(&ada, "work"), draft_of(&bob, "work"));
    for (content, first, second) in [
        ("ada first", &ada_work, &bob_work),
        ("bob first", &bob_work, &ada_work),
    ] {
        let earlier = upload(&repo, first, content).await;
        let later = upload(&repo, second, content).await;
        let address = Address::of(content.as_bytes());

        assert_eq!(
            accepted(&repo, first, earlier, 1).await,
            Acceptance::Accepted(address)
        );
        assert!(holds(&repo, first, content).await);
        assert!(!holds(&repo, second, content).await);
        assert_eq!(
            accepted(&repo, second, later, 2).await,
            Acceptance::Accepted(address)
        );

        assert!(holds(&repo, first, content).await, "{content}");
        assert!(holds(&repo, second, content).await, "{content}");
        // The control: who uploaded nothing holds nothing.
        assert!(!holds(&repo, &draft_of(&carol, "work"), content).await);
    }
}

/// What a holder holds is answered as held and not granted again; another draft of the same
/// principal, and another principal, are granted it.
pub async fn what_a_holder_holds_is_not_granted_again<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let uploaded = upload(&repo, &work, "mine").await;
    accepted(&repo, &work, uploaded, 1).await;

    assert_eq!(
        ask(&repo, &work, "mine").await,
        UploadAnswer::Held(Address::of(b"mine"))
    );
    for other in [draft_of(&ada, "other"), draft_of(&bob, "work")] {
        let answer = ask(&repo, &other, "mine").await;
        assert!(
            matches!(answer, UploadAnswer::Granted { .. }),
            "{other}: {answer:?}"
        );
    }
}

/// An upload whose bytes are gone is accepted again where its holder holds the content, as after
/// an acceptance asked for twice, and is missing where it does not.
pub async fn an_acceptance_asked_for_twice_is_answered_alike<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let uploaded = upload(&repo, &work, "twice").await;
    let address = Address::of(b"twice");
    assert_eq!(
        accepted(&repo, &work, uploaded, 1).await,
        Acceptance::Accepted(address)
    );
    assert!(deployment.objects().uploads(repo.id).is_empty());

    assert_eq!(
        accepted(&repo, &work, uploaded, 2).await,
        Acceptance::Accepted(address)
    );
    // The control: an upload granted and never sent is missing.
    let unsent = match ask(&repo, &work, "unsent").await {
        UploadAnswer::Granted { upload, .. } => upload,
        held @ UploadAnswer::Held(_) => panic!("not granted: {held:?}"),
    };
    assert_eq!(accepted(&repo, &work, unsent, 2).await, Acceptance::Missing);
}

/// The grant that expired is the one the sweep removes, `incoming/` key and row, a day after its
/// URL expired and not before.
pub async fn an_abandoned_upload_is_removed_a_day_after_its_url_expires<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let uploaded = upload(&repo, &work, "abandoned").await;
    let expires_at = match ask(&repo, &draft_of(&ada, "probe"), "probe").await {
        UploadAnswer::Granted { grant, .. } => grant.expires_at,
        held @ UploadAnswer::Held(_) => panic!("not granted: {held:?}"),
    };
    let day = seconds(ABANDONED_AFTER);

    sweep(&deployment, expires_at + day - 1).sweep().await;
    assert_eq!(deployment.objects().uploads(repo.id), [uploaded]);

    sweep(&deployment, expires_at + day + 1).sweep().await;
    assert!(deployment.objects().uploads(repo.id).is_empty());
    // The row went with the key: the upload, sent again, is no longer granted.
    deployment
        .objects()
        .arrive(repo.id, uploaded, b"abandoned".to_vec());
    assert_eq!(
        accepted(&repo, &work, uploaded, expires_at).await,
        Acceptance::Missing
    );
}

/// The holds of a draft that is not open, and of a job no claim holds, go a day after they were
/// accepted; those of an open draft stay.
pub async fn the_holds_of_an_ended_holder_go_a_day_after_they_were_accepted<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("open"), &[("a.txt", "staged")])
        .await;
    let (open, closed, job) = (
        draft_of(&ada, "open"),
        draft_of(&ada, "closed"),
        HeldBy::Job(JobId::new(7)),
    );
    let accepted_at = 1_000;
    for held_by in [&open, &closed, &job] {
        let uploaded = upload(&repo, held_by, "held").await;
        accepted(&repo, held_by, uploaded, accepted_at).await;
    }
    let day = seconds(HOLD_OUTLIVES);

    sweep(&deployment, accepted_at + day).sweep().await;
    for held_by in [&open, &closed, &job] {
        assert!(holds(&repo, held_by, "held").await, "{held_by}");
    }

    sweep(&deployment, accepted_at + day + 1).sweep().await;
    assert!(holds(&repo, &open, "held").await);
    assert!(!holds(&repo, &closed, "held").await);
    assert!(!holds(&repo, &job, "held").await);
}

/// A hold accepted again keeps the later time, so that an earlier acceptance cannot shorten it.
pub async fn a_hold_accepted_again_keeps_the_later_time<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let closed = draft_of(&ada, "closed");
    let address = Address::of(b"held");
    let holds_port = deployment.holds();
    holds_port
        .hold(repo.id, &closed, &[address], 5_000)
        .await
        .unwrap();
    holds_port
        .hold(repo.id, &closed, &[address], 1_000)
        .await
        .unwrap();
    let day = seconds(HOLD_OUTLIVES);

    sweep(&deployment, 1_000 + day + 1).sweep().await;
    assert!(holds(&repo, &closed, "held").await);

    sweep(&deployment, 5_000 + day + 1).sweep().await;
    assert!(!holds(&repo, &closed, "held").await);
}

/// A holder told it holds content takes its hold anew, so that the sweep leaves the hold until the
/// holder records the content, though the draft is not open and the hold was a day old.
pub async fn a_held_answer_takes_the_hold_anew_so_the_sweep_leaves_it<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let closed = draft_of(&ada, "closed");
    let uploaded = upload(&repo, &closed, "held").await;
    accepted(&repo, &closed, uploaded, 1_000).await;
    let day = seconds(HOLD_OUTLIVES);
    let asked = 1_000 + day;

    assert_eq!(
        ask_at(&repo, &closed, "held", asked).await,
        UploadAnswer::Held(Address::of(b"held"))
    );
    sweep(&deployment, 1_000 + day + 1).sweep().await;
    assert!(holds(&repo, &closed, "held").await);

    // The control: a day after it was asked, the hold goes.
    sweep(&deployment, asked + day + 1).sweep().await;
    assert!(!holds(&repo, &closed, "held").await);
}

/// A content larger than one acceptance takes is refused when it asks for its grant, whatever the
/// largest file the server takes; one of that size is granted.
pub async fn content_larger_than_one_acceptance_takes_is_refused_at_its_grant<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let grant = |size: u64| {
        let ports = ports(&deployment);
        let work = draft_of(&ada, "work");
        let id = repo.id;
        async move {
            grant_uploads(
                &ports,
                id,
                &work,
                &BTreeSet::new(),
                Holder::Client,
                &[Upload {
                    address: Address::of(b"large"),
                    size,
                }],
                u64::MAX,
                0,
            )
            .await
        }
    };

    assert_eq!(
        grant(ACCEPT_BYTES + 1).await,
        Err(UploadsError::TooLarge {
            size: ACCEPT_BYTES + 1,
            max_size: ACCEPT_BYTES,
        })
    );
    assert!(matches!(
        grant(ACCEPT_BYTES).await.as_deref(),
        Ok([UploadAnswer::Granted { .. }])
    ));
}

/// What one repository grants and holds is not another's.
pub async fn a_repositorys_grants_and_holds_are_its_own<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let other = deployment.repository(&ada, "other").await;
    let work = draft_of(&ada, "work");
    let uploaded = upload(&repo, &work, "own").await;
    deployment
        .objects()
        .arrive(other.id, uploaded, b"own".to_vec());

    assert_eq!(
        accepted(&other, &work, uploaded, 1).await,
        Acceptance::Missing
    );
    assert_eq!(
        accepted(&repo, &work, uploaded, 1).await,
        Acceptance::Accepted(Address::of(b"own"))
    );
    assert!(!holds(&other, &work, "own").await);
    assert_eq!(
        deployment.holds().holds(other.id).await.unwrap(),
        Vec::<Address>::new()
    );
    assert_eq!(
        deployment.holds().holds(repo.id).await.unwrap(),
        [Address::of(b"own")]
    );
}
