//! A changeset whose blocking check failed or timed out is reverted by a new changeset on `main`.

use std::sync::Arc;

use crate::contract::landings::Refusing;
use crate::contract::runner_deployment::{
    LEASE, RunnerDeployment, Spec, check, land, land_checks, land_checks_in, organisation, runner,
    text,
};
use crate::contract::{Repo, draft};
use app::domain::checks::job::{
    FIRST_RELEASE_WAIT, Heartbeat, Job, JobResult, JobState, Outcome, Produced, StopReason,
};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::RunnerStatement;
use app::domain::checks::revert::Revert;
use app::domain::checks::runner::RegistrationId;
use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::checks::check_definitions::{CheckDefinitions, CheckFileError};
use app::port::driven::checks::job_queue::JobQueue;
use app::port::driven::checks::runner_registry::RunnerRegistry;
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driving::checks::Checks;
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::revert::RevertError;
use app::port::driving::workspaces::source_control::LandError;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use ledger::domain::body::{Permissions, Used};
use ledger::domain::field::{Count, Text};
use ledger::domain::landing::MAIN;
use ledger::domain::record::RefPosition;
use ledger::domain::who::{CODEHUB, Who};
use ledger::port::driven::ledger::{BodyState, LedgerError};

/// What the ledger that fails every move of `main` says.
const BACKEND_DOWN: &str = "ledger down";

/// Claims the next job as `bot` at `now` and reports it as `result` to a jobs service whose ledger
/// cannot move `main`, returning the job and the answer.
async fn report_with_main_failing<H: RunnerDeployment>(
    harness: &H,
    bot: &Caller,
    result: JobResult,
    now: i64,
) -> (Job, Result<(), JobsError>) {
    let claimed = harness.jobs().claim(bot, now).await.unwrap().unwrap().job;
    let failing = Refusing::new(harness.landings(), u32::MAX, |_| {
        Err(LedgerError::Backend(BACKEND_DOWN.to_owned()))
    });
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: harness.objects().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            holds: harness.holds().clone(),
            landings: failing,
            log: harness.log().clone(),
            directory: harness.directory().clone(),
            queue: harness.queue().clone(),
            planning: harness.planning().clone(),
            definitions: harness.definitions().clone(),
            owed: harness.owed().clone(),
            positions: harness.positions().clone(),
        },
        LandingAttempts::default(),
    ));
    let service = JobsService::new(
        JobsAdapters {
            registry: harness.registry().clone(),
            queue: harness.queue().clone(),
            planning: harness.planning().clone(),
            cache_refs: harness.cache_refs().clone(),
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            derived: harness.derived().clone(),
            log: harness.log().clone(),
            drafts: harness.drafts().clone(),
            authorisation: harness.authorisation().clone(),
            directory: harness.directory().clone(),
            principals: harness.principals().clone(),
        },
        checks,
        LEASE,
    );
    let answer = service
        .report(bot, claimed.id, result, Produced::default(), now)
        .await;
    (claimed, answer)
}

/// The reason a revert that failed to move `main` is recorded with.
fn main_failure_reason() -> String {
    RevertError::Land(LandError::Ledger(LedgerError::Backend(
        BACKEND_DOWN.to_owned(),
    )))
    .to_string()
}

/// Eight lines, so that a change to the first and one to the last do not overlap.
const BASE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n";

fn failed() -> JobResult {
    JobResult {
        outcome: Outcome::Failed,
        exit_code: Some(1),
        output: b"broken".to_vec(),
    }
}

fn passed() -> JobResult {
    JobResult {
        outcome: Outcome::Passed,
        exit_code: Some(0),
        output: b"ok".to_vec(),
    }
}

async fn changeset<H: RunnerDeployment>(repo: &Repo<'_, H>, id: Address) -> Changeset {
    repo.harness.log().get(repo.id, id).await.unwrap()
}

async fn jobs<H: RunnerDeployment>(repo: &Repo<'_, H>, ada: &Caller, landed: Address) -> Vec<Job> {
    repo.harness
        .checks()
        .jobs_of(ada, repo.id, landed, 0)
        .await
        .unwrap()
}

/// The job of `landed` for the check `name`.
async fn job_of<H: RunnerDeployment>(
    repo: &Repo<'_, H>,
    ada: &Caller,
    landed: Address,
    name: &str,
) -> Job {
    jobs(repo, ada, landed)
        .await
        .into_iter()
        .find(|job| job.check.name.as_str() == name)
        .unwrap()
}

async fn last_green<H: RunnerDeployment>(repo: &Repo<'_, H>) -> Option<Address> {
    repo.harness
        .log()
        .read_ref(repo.id, Ref::LastGreen)
        .await
        .unwrap()
}

/// The registrations `bot` holds.
async fn held<H: RunnerDeployment>(harness: &H, bot: &Caller) -> Vec<RegistrationId> {
    harness
        .registry()
        .of_principal(bot.principal().id())
        .await
        .unwrap()
        .iter()
        .map(|registration| registration.id)
        .collect()
}

/// Claims the next job as `bot` at `now` and reports it as `result`, returning it.
async fn report<H: RunnerDeployment>(
    harness: &H,
    bot: &Caller,
    result: JobResult,
    now: i64,
) -> Job {
    let claimed = harness.jobs().claim(bot, now).await.unwrap().unwrap().job;
    harness
        .jobs()
        .report(bot, claimed.id, result, Produced::default(), now)
        .await
        .unwrap();
    harness.follow().await;
    claimed
}

/// Lands a changeset defining `specs` that also writes `files`.
async fn land_with_checks<H: RunnerDeployment>(
    repo: &Repo<'_, H>,
    ada: &Caller,
    name: &str,
    specs: &[Spec],
    files: &[(&str, &str)],
) -> Address {
    let body = text(specs);
    repo.harness.teach(
        &body,
        Ok(crate::contract::runner_deployment::definitions(specs)),
    );
    let file = repo.harness.definitions().file().to_string();
    let mut all = vec![(file.as_str(), body.as_str())];
    all.extend_from_slice(files);
    land(repo, ada, name, &all).await.unwrap()
}

/// Lands, without queuing its checks, a draft of `files`.
async fn land_plain<H: RunnerDeployment>(
    repo: &Repo<'_, H>,
    ada: &Caller,
    name: &str,
    files: &[(&str, &str)],
) -> Address {
    let name = draft(name);
    repo.stage(ada, &name, files).await;
    repo.land(ada, &name, "plain").await.unwrap()
}

/// A failing blocking check lands a changeset authored `codehub` that undoes its changeset, with
/// the check named in its message and the time of the report, and records it with the job.
pub async fn a_failing_blocking_check_reverts_its_changeset_as_a_new_changeset<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE), ("b", "b\n")])
        .await
        .unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n"), ("c", "new\n")],
    )
    .await;
    assert_eq!(repo.main().await, Some(bad));

    let ended = report(&harness, &bot, failed(), 7).await;

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    let landed = changeset(&repo, reverted).await;
    assert_eq!(landed.parents, [bad]);
    assert_eq!(landed.author, "codehub");
    assert_eq!(landed.message, format!("Revert {bad}"));
    assert_eq!(landed.timestamp, 7);
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
    assert_eq!(repo.read("b").await.as_deref(), Some("b\n"));
    assert_eq!(repo.read("c").await, None);
    assert_eq!(
        repo.read(&repo.harness.definitions().file().to_string())
            .await,
        None
    );
    let job = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(job.id, ended.id);
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// The record of a revert codehub makes says which landing it undoes, that it is codehub's, and
/// that no one's permission was used for it.
pub async fn a_revert_records_what_it_undoes_and_that_no_one_permitted_it<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    land_with_checks(&repo, &ada, "bad", &[check("unit")], &[("a", "x\n")]).await;
    land_plain(&repo, &ada, "after", &[("b", "b\n")]).await;

    report(&harness, &bot, failed(), 7).await;

    let of = Count::new(repo.id.value()).unwrap();
    let main = Text::from(MAIN);
    let ledger = harness.ledger();
    let moves = ledger.moves(of, &main, Count::ZERO).await.unwrap();
    assert_eq!(moves.len(), 4);
    let revert = &moves[3].record.given;
    assert_eq!(revert.header.who, Who::principal(CODEHUB));
    let undone = RefPosition {
        reference: main,
        position: Count::new(2).unwrap(),
    };
    assert_eq!(revert.undoes, Some(undone));
    let used = ledger.body(of, revert.used.unwrap()).await.unwrap();
    let Some(BodyState::Kept(used)) = used else {
        panic!("{used:?}");
    };
    let nobodys = Used {
        paths: [
            Text::from("a"),
            Text::from(repo.harness.definitions().file().to_string().as_str()),
        ]
        .into(),
        permissions: Permissions::Nobodys,
    };
    assert_eq!(used.bytes(), nobodys.bytes());
    // The control: what a person landed names what permitted it.
    let landed = ledger.body(of, moves[1].record.given.used.unwrap()).await;
    let Ok(Some(BodyState::Kept(landed))) = landed else {
        panic!("{landed:?}");
    };
    assert!(landed.bytes().windows(5).any(|bytes| bytes == b"admin"));
}

/// A blocking check that times out reverts its changeset too, and says so in the message.
pub async fn a_timed_out_blocking_check_reverts_its_changeset<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("slow").timing_out_after(100)],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap().job;
    assert_eq!(repo.main().await, Some(bad));

    // Reading the checks at the deadline times the job out, which reverts the changeset.
    let seen = harness
        .checks()
        .jobs_of(&ada, repo.id, bad, 150)
        .await
        .unwrap();

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    let landed = changeset(&repo, reverted).await;
    assert_eq!(landed.message, format!("Revert {bad}"));
    assert_eq!(landed.timestamp, 150);
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
    assert_eq!(seen[0].id, claimed.id);
    let job = job_of(&repo, &ada, bad, "slow").await;
    assert_eq!(job.state, JobState::TimedOut);
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// A blocking job that times out when a runner's heartbeat arrives past its deadline still
/// reverts its changeset: the expiry the heartbeat triggers reaches the revert.
pub async fn a_blocking_check_timed_out_by_a_heartbeat_reverts_its_changeset<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("slow").timing_out_after(100)],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap().job;

    let answer = harness.jobs().heartbeat(&bot, claimed.id, 150).await;

    assert_eq!(answer, Ok(Heartbeat::Stop(StopReason::TimedOut)));
    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(
        changeset(&repo, reverted).await.message,
        format!("Revert {bad}")
    );
    let job = job_of(&repo, &ada, bad, "slow").await;
    assert_eq!(job.state, JobState::TimedOut);
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// A change that landed after the failed changeset survives its revert, whether it is to another
/// path or to other lines of the same file.
pub async fn a_later_non_overlapping_change_survives_the_revert<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE), ("b", "b\n")])
        .await
        .unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let later = land_plain(
        &repo,
        &ada,
        "later",
        &[("a", "x\n2\n3\n4\n5\n6\n7\ny\n"), ("b", "later\n")],
    )
    .await;
    assert_eq!(repo.main().await, Some(later));

    report(&harness, &bot, failed(), 1).await;

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, later);
    assert_eq!(changeset(&repo, reverted).await.parents, [later]);
    assert_eq!(
        repo.read("a").await.as_deref(),
        Some("1\n2\n3\n4\n5\n6\n7\ny\n")
    );
    assert_eq!(repo.read("b").await.as_deref(), Some("later\n"));
    let job = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// A revert that conflicts with a later change lands nothing, and the job records the paths that
/// conflict.
pub async fn a_conflicting_revert_lands_nothing_and_is_recorded<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE), ("b", "b\n")])
        .await
        .unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n"), ("b", "bad\n")],
    )
    .await;
    let later = land_plain(&repo, &ada, "later", &[("a", "y\n2\n3\n4\n5\n6\n7\n8\n")]).await;

    report(&harness, &bot, failed(), 1).await;

    assert_eq!(repo.main().await, Some(later));
    assert_eq!(
        repo.read("a").await.as_deref(),
        Some("y\n2\n3\n4\n5\n6\n7\n8\n")
    );
    let job = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(
        job.revert,
        Some(Revert::Conflicted(["a".parse().unwrap()].into()))
    );
}

/// A second blocking check of the same changeset that fails does not revert it again.
pub async fn a_second_failing_blocking_check_does_not_revert_twice<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit"), check("lint")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;

    report(&harness, &bot, failed(), 1).await;
    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    report(&harness, &bot, failed(), 2).await;

    assert_eq!(repo.main().await, Some(reverted));
    assert_eq!(changeset(&repo, reverted).await.parents, [bad]);
    let recorded: Vec<Option<Revert>> = jobs(&repo, &ada, bad)
        .await
        .into_iter()
        .map(|job| job.revert)
        .collect();
    assert_eq!(recorded.iter().filter(|revert| revert.is_some()).count(), 1);
    assert!(
        jobs(&repo, &ada, bad)
            .await
            .iter()
            .all(|job| job.state == JobState::Failed)
    );
}

/// A failing check that does not block reverts nothing.
pub async fn a_failing_non_blocking_check_reverts_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("lint").non_blocking()],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;

    report(&harness, &bot, failed(), 1).await;

    assert_eq!(repo.main().await, Some(bad));
    let job = job_of(&repo, &ada, bad, "lint").await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.revert, None);
}

/// A blocking check's job its runner gives back, as where its agent could not fetch the job's
/// secrets (ADR 0111), reverts nothing: the job is queued again, and a runner takes it once its
/// wait has passed.
pub async fn a_released_blocking_check_reverts_nothing_and_is_queued_again<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let sound = land_with_checks(
        &repo,
        &ada,
        "sound",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let claimed = harness.jobs().claim(&bot, 1).await.unwrap().unwrap().job;

    harness.jobs().release(&bot, claimed.id, 2).await.unwrap();

    assert_eq!(repo.main().await, Some(sound));
    let released = job_of(&repo, &ada, sound, "unit").await;
    assert_eq!(released.state, JobState::Queued);
    assert_eq!(released.revert, None);
    assert!(harness.jobs().claim(&bot, 3).await.unwrap().is_none());
    let after_its_wait = 2 + FIRST_RELEASE_WAIT;
    let again = harness.jobs().claim(&bot, after_its_wait).await.unwrap();
    assert_eq!(again.unwrap().job.id, claimed.id);
}

/// A cancelled check reverts nothing.
pub async fn a_cancelled_check_reverts_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let job = job_of(&repo, &ada, bad, "unit").await;

    harness
        .checks()
        .cancel(&ada, repo.id, job.id)
        .await
        .unwrap();

    assert_eq!(repo.main().await, Some(bad));
    let cancelled = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert_eq!(cancelled.revert, None);
}

/// A failing check of a revert the server made reverts nothing, so a revert is never reverted in
/// its turn.
pub async fn a_failing_check_of_a_revert_changeset_reverts_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let base = land_checks(&repo, &ada, "base", &[check("unit")]).await;
    // The base's check is cancelled, so it has not passed and the revert's check is not cached.
    let first = job_of(&repo, &ada, base, "unit").await;
    harness
        .checks()
        .cancel(&ada, repo.id, first.id)
        .await
        .unwrap();
    let bad = land_with_checks(&repo, &ada, "bad", &[check("unit")], &[("a", "changed\n")]).await;

    report(&harness, &bot, failed(), 1).await;
    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(last_green(&repo).await, None);
    // The revert restored the definitions, so its own check is queued.
    let queued = job_of(&repo, &ada, reverted, "unit").await;
    assert_eq!(queued.state, JobState::Queued);

    report(&harness, &bot, failed(), 2).await;

    assert_eq!(repo.main().await, Some(reverted));
    assert_eq!(last_green(&repo).await, None);
    let ended = job_of(&repo, &ada, reverted, "unit").await;
    assert_eq!(ended.state, JobState::Failed);
    assert_eq!(ended.revert, None);
}

/// A landing whose check definitions cannot be read is reverted at once, as a failed blocking
/// check is.
pub async fn a_landing_with_unreadable_definitions_is_reverted<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let file = harness.definitions().file().to_string();
    let broken = "[[check]\nthis is not a check file\n";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: "not a check file".to_owned(),
        }),
    );
    let bad = land(
        &repo,
        &ada,
        "broken",
        &[(&file, broken), ("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await
    .unwrap();

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    let landed = changeset(&repo, reverted).await;
    assert_eq!(landed.parents, [bad]);
    assert_eq!(landed.author, "codehub");
    assert_eq!(landed.message, format!("Revert {bad}"));
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
    assert_eq!(repo.read(&file).await, None);
    let job = job_of(&repo, &ada, bad, "checks-file").await;
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// Teaches the harness a check file that cannot be parsed, and returns its body.
fn broken_check_file<H: RunnerDeployment>(harness: &H) -> &'static str {
    let broken = "[[check]\nthis is not a check file\n";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: "not a check file".to_owned(),
        }),
    );
    broken
}

/// The paths of the check files of each of `folders`, the whole repository for the empty one.
fn check_files<H: RunnerDeployment>(harness: &H, folders: [&str; 2]) -> [String; 2] {
    let file = harness.definitions().file().to_string();
    folders.map(|folder| format!("{folder}/{file}"))
}

/// The one job of `jobs` for the folder `folder`.
fn of_folder<'a>(jobs: &'a [Job], folder: &str) -> &'a Job {
    let folder = Prefix::from(folder.parse::<Path>().unwrap());
    jobs.iter().find(|job| job.check.folder == folder).unwrap()
}

/// What lands on a check file that cannot be read, before the checks have followed `main` to it,
/// broke nothing and is not reverted.
pub async fn only_the_landing_that_broke_a_check_file_is_reverted<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let file = harness.definitions().file().to_string();
    let broken = broken_check_file(&harness);
    let bad = land_plain(&repo, &ada, "broken", &[(&file, broken)]).await;
    let one = land_plain(&repo, &ada, "one", &[("b", "b\n")]).await;
    let two = land_plain(&repo, &ada, "two", &[("c", "c\n")]).await;

    harness.follow().await;

    let reverted = repo.main().await.unwrap();
    let landed = changeset(&repo, reverted).await;
    assert_eq!(landed.parents, [two]);
    assert_eq!(landed.message, format!("Revert {bad}"));
    assert_eq!(repo.read(&file).await, None);
    assert_eq!(repo.read("b").await.as_deref(), Some("b\n"));
    assert_eq!(repo.read("c").await.as_deref(), Some("c\n"));
    let job = job_of(&repo, &ada, bad, "checks-file").await;
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
    for innocent in [one, two] {
        let job = job_of(&repo, &ada, innocent, "checks-file").await;
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.revert, None);
    }
}

/// Each landing that breaks the check file of a folder is reverted, though another's was broken
/// already, and what lands on both is not.
pub async fn each_landing_that_broke_a_folders_check_file_is_reverted<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let broken = broken_check_file(&harness);
    let [left, right] = check_files(&harness, ["left", "right"]);
    let first = land_plain(&repo, &ada, "left", &[(&left, broken)]).await;
    let second = land_plain(&repo, &ada, "right", &[(&right, broken)]).await;
    let innocent = land_plain(&repo, &ada, "innocent", &[("b", "b\n")]).await;

    harness.follow().await;

    assert_eq!(repo.read(&left).await, None);
    assert_eq!(repo.read(&right).await, None);
    assert_eq!(repo.read("b").await.as_deref(), Some("b\n"));
    let firsts = jobs(&repo, &ada, first).await;
    assert_eq!(firsts.len(), 1);
    assert!(matches!(
        of_folder(&firsts, "left").revert,
        Some(Revert::Landed(_))
    ));
    let seconds = jobs(&repo, &ada, second).await;
    assert_eq!(of_folder(&seconds, "left").revert, None);
    assert!(matches!(
        of_folder(&seconds, "right").revert,
        Some(Revert::Landed(_))
    ));
    let after = jobs(&repo, &ada, innocent).await;
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|job| job.revert.is_none()));
}

/// A check that needs a check of a folder whose file cannot be read is not a second fault: one
/// failed job stands for the file, and none for the folder that needs it.
pub async fn a_need_into_an_unreadable_folder_is_no_second_fault<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let root: &[Spec] = &[const { check("unit").needing(&["//left:lint"]) }];
    let left: &[Spec] = &[check("lint")];
    land_checks_in(&repo, &ada, "base", &[("", root), ("left", left)]).await;
    let broken = broken_check_file(&harness);
    let [file, _] = check_files(&harness, ["left", "right"]);

    let bad = land_plain(&repo, &ada, "broken", &[(&file, broken)]).await;
    harness.follow().await;

    let jobs = jobs(&repo, &ada, bad).await;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert!(matches!(
        of_folder(&jobs, "left").revert,
        Some(Revert::Landed(_))
    ));
}

/// A runner that reports it enforced the timeout, with no exit code, ends a blocking job timed out
/// and the changeset is reverted as for a server-side timeout.
pub async fn a_runner_reported_timeout_reverts_its_changeset<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;

    let result = JobResult {
        outcome: Outcome::TimedOut,
        exit_code: None,
        output: Vec::new(),
    };
    report(&harness, &bot, result, 5).await;

    let ended = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(ended.state, JobState::TimedOut);
    assert_eq!(ended.exit_code, None);
    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(
        changeset(&repo, reverted).await.message,
        format!("Revert {bad}")
    );
    assert_eq!(ended.revert, Some(Revert::Landed(reverted)));
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
}

/// A runner that reports the job cancelled ends it cancelled, and the changeset is not reverted.
pub async fn a_runner_reported_cancellation_reverts_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;

    let result = JobResult {
        outcome: Outcome::Cancelled,
        exit_code: None,
        output: Vec::new(),
    };
    report(&harness, &bot, result, 5).await;

    assert_eq!(repo.main().await, Some(bad));
    let ended = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(ended.state, JobState::Cancelled);
    assert_eq!(ended.revert, None);
}

/// Two blocking checks of one changeset that fail at the same time land exactly one revert, and
/// only one of their jobs records it.
pub async fn two_blocking_failures_reported_together_land_one_revert<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit"), check("lint")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let first = harness.jobs().claim(&bot, 1).await.unwrap().unwrap().job;
    let second = harness.jobs().claim(&bot, 1).await.unwrap().unwrap().job;
    assert_ne!(first.id, second.id);

    let jobs_port = harness.jobs();
    let (one, other) = tokio::join!(
        jobs_port.report(&bot, first.id, failed(), Produced::default(), 2),
        jobs_port.report(&bot, second.id, failed(), Produced::default(), 2)
    );
    one.unwrap();
    other.unwrap();

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(changeset(&repo, reverted).await.parents, [bad]);
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
    let all = jobs(&repo, &ada, bad).await;
    assert!(all.iter().all(|job| job.state == JobState::Failed));
    let recorded: Vec<_> = all.iter().filter_map(|job| job.revert.clone()).collect();
    assert_eq!(recorded, [Revert::Landed(reverted)]);
}

/// A claim made with a later `now` than the call that reads the checks leaves the blocking job
/// past its deadline to the expiry, so that call still reverts its changeset.
pub async fn a_claim_at_a_later_time_leaves_a_timed_out_blocking_job_to_the_revert<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let bad = slow_job_claimed(&harness, &repo, &ada, &bot).await;

    let claimed = harness
        .queue()
        .claim(
            &held(&harness, &bot).await,
            &RunnerStatement::default(),
            200,
            LEASE,
            JobTokenHash::new([0; 32]),
        )
        .await
        .unwrap();

    assert_eq!(claimed, None);
    assert_timed_out_and_reverted(&harness, &repo, &ada, bad).await;
}

/// A heartbeat made with a later `now` than the call that reads the checks leaves the blocking
/// job past its deadline to the expiry, so that call still reverts its changeset.
pub async fn a_heartbeat_at_a_later_time_leaves_a_timed_out_blocking_job_to_the_revert<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let bad = slow_job_claimed(&harness, &repo, &ada, &bot).await;
    let job = jobs(&repo, &ada, bad).await[0].id;

    let answer = harness
        .queue()
        .heartbeat(job, &held(&harness, &bot).await, 200, LEASE)
        .await;

    assert_eq!(answer, Ok(Heartbeat::Stop(StopReason::TimedOut)));
    assert_timed_out_and_reverted(&harness, &repo, &ada, bad).await;
}

/// Lands a base and a changeset with a blocking check that times out after 100 seconds, which
/// `bot` claims at 0. Returns that changeset.
async fn slow_job_claimed<H: RunnerDeployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    ada: &Caller,
    bot: &Caller,
) -> Address {
    land(repo, ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        repo,
        ada,
        "bad",
        &[check("slow").timing_out_after(100)],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    harness.jobs().claim(bot, 0).await.unwrap().unwrap();
    bad
}

/// Reading the checks at 150, earlier than a call that passed the job's deadline at 100, times the
/// job out and reverts its changeset.
async fn assert_timed_out_and_reverted<H: RunnerDeployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    ada: &Caller,
    bad: Address,
) {
    let seen = harness
        .checks()
        .jobs_of(ada, repo.id, bad, 150)
        .await
        .unwrap();

    assert_eq!(seen[0].state, JobState::TimedOut);
    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(repo.read("a").await.as_deref(), Some(BASE));
    let job = job_of(repo, ada, bad, "slow").await;
    assert_eq!(job.revert, Some(Revert::Landed(reverted)));
}

/// The checks of a revert are queued like any landing's, and `last-green` stays where it was
/// until they pass. A revert restores a tree whose checks passed once, so they are passed from the
/// cache and `last-green` moves to the revert at once.
pub async fn a_reverts_checks_are_passed_from_the_cache_when_its_tree_passed_before<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let base = land_checks(&repo, &ada, "base", &[check("unit")]).await;
    report(&harness, &bot, passed(), 0).await;
    assert_eq!(last_green(&repo).await, Some(base));
    let bad = land_with_checks(&repo, &ada, "bad", &[check("unit")], &[("a", "changed\n")]).await;

    report(&harness, &bot, failed(), 1).await;

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    let cached = jobs(&repo, &ada, reverted).await;
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].check.name.as_str(), "unit");
    assert_eq!(cached[0].state, JobState::Cached);
    assert_eq!(last_green(&repo).await, Some(reverted));
}

/// A revert that fails to land after its reservation is recorded with the job as failed, with the
/// reason, and the error still reaches the caller.
pub async fn a_revert_that_fails_after_its_reservation_is_recorded_as_failed<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;

    let (claimed, answer) = report_with_main_failing(&harness, &bot, failed(), 1).await;

    assert_eq!(
        answer,
        Err(JobsError::Revert(RevertError::Land(LandError::Ledger(
            LedgerError::Backend(BACKEND_DOWN.to_owned())
        ))))
    );
    assert_eq!(repo.main().await, Some(bad));
    let job = job_of(&repo, &ada, bad, "unit").await;
    assert_eq!(job.id, claimed.id);
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(
        job.revert,
        Some(Revert::Failed {
            reason: main_failure_reason()
        })
    );
}

/// A second blocking check of a changeset whose revert failed does not try the revert again, and
/// leaves the record as it was.
pub async fn a_second_failing_blocking_check_does_not_try_a_failed_revert_again<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", BASE)]).await.unwrap();
    let bad = land_with_checks(
        &repo,
        &ada,
        "bad",
        &[check("unit"), check("lint")],
        &[("a", "x\n2\n3\n4\n5\n6\n7\n8\n")],
    )
    .await;
    let (first, answer) = report_with_main_failing(&harness, &bot, failed(), 1).await;
    assert!(answer.is_err());
    let recorded = Some(Revert::Failed {
        reason: main_failure_reason(),
    });
    assert_eq!(
        jobs(&repo, &ada, bad)
            .await
            .iter()
            .find(|job| job.id == first.id)
            .map(|job| job.revert.clone()),
        Some(recorded.clone())
    );

    // This report can move `main`, so a revert tried again would land.
    let second = report(&harness, &bot, failed(), 2).await;

    assert_ne!(second.id, first.id);
    assert_eq!(repo.main().await, Some(bad));
    let after = jobs(&repo, &ada, bad).await;
    assert_eq!(after.len(), 2);
    for job in after {
        assert_eq!(job.state, JobState::Failed);
        let expected = if job.id == first.id {
            recorded.clone()
        } else {
            None
        };
        assert_eq!(job.revert, expected);
    }
}
