//! What a caller who may read part of a repository learns of it (ADR 0112): the checks, their
//! output, a plan and a revert, as one who may read only some of its folders is shown them. Each
//! later part of the storage change that ADR brings adds its own scenarios here.

use crate::contract::draft;
use crate::contract::permissions::{members, revoke_through};
use crate::contract::runner_deployment::{
    RunnerDeployment, Spec, check, definitions, land, land_checks_in, organisation, runner, text,
};

use app::domain::checks::check::Command;
use app::domain::checks::job::{Job, JobResult, Outcome, Produced};
use app::domain::checks::revert::Revert;
use app::domain::ledger::merge::FileConflict;
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::checks::check_definitions::{CheckDefinitions, CheckFileError};
use app::port::driven::organisation::authorisation_decision::Action;
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::store::object_store::ObjectStore;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::{
    Checks, ChecksError, Plan, PlanError, PlanOutcome, PlannedCheck, RunReason,
};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::Members;
use app::port::driving::workspaces::source_control::{
    LandError, Landing, LineCounts, MAX_DIFF_FILES, PathConflict, ProposalSummary, SourceControl,
    SourceControlError,
};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};

fn result(outcome: Outcome, output: &[u8]) -> JobResult {
    JobResult {
        outcome,
        exit_code: Some(i32::from(outcome != Outcome::Passed)),
        output: output.to_vec(),
    }
}

/// Makes `name` a member of `acme` holding `access` on each of `prefixes` of its repository
/// `app`, as `admin` grants it, and returns its caller.
pub(super) async fn member<H: RunnerDeployment>(
    harness: &H,
    admin: &Caller,
    name: &str,
    grants: &[(&str, Access)],
) -> Caller {
    let caller = harness.caller(name).await;
    let members = MembersService::new(
        MembersAdapters {
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            membership: harness.membership().clone(),
            principals: harness.principals().clone(),
        },
        Administration::BuiltIn,
    );
    let acme = organisation("acme");
    members
        .add_member(admin, &acme, caller.principal().id(), Role::Member)
        .await
        .unwrap();
    for (prefix, access) in grants {
        let prefix = if prefix.is_empty() {
            Prefix::whole()
        } else {
            Prefix::from(prefix.parse::<Path>().unwrap())
        };
        members
            .add_grant(
                admin,
                &acme,
                caller.principal().id(),
                &"app".parse().unwrap(),
                prefix,
                *access,
            )
            .await
            .unwrap();
    }
    caller
}

/// Claims and reports every job as `bot`, each passing with the output `ok`, until none is left.
async fn pass_all<H: RunnerDeployment>(harness: &H, bot: &Caller) {
    while let Some(claimed) = harness.jobs().claim(bot, 0).await.unwrap() {
        harness
            .jobs()
            .report(
                bot,
                claimed.job.id,
                result(Outcome::Passed, b"ok"),
                Produced::default(),
                0,
            )
            .await
            .unwrap();
    }
}

/// The jobs of `changeset` as `caller` is shown them, by check, with their output tail.
async fn shown<H: RunnerDeployment>(
    harness: &H,
    caller: &Caller,
    repository: app::domain::organisation::repository::RepositoryId,
    changeset: Address,
) -> Vec<(String, String)> {
    let mut shown: Vec<(String, String)> = harness
        .checks()
        .jobs_of(caller, repository, changeset, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|job: Job| {
            (
                job.check.id().to_string(),
                String::from_utf8(job.output).unwrap(),
            )
        })
        .collect();
    shown.sort();
    shown
}

/// A reader of folder `a` is shown the checks `a` declares and none of `b`'s, and the output of a
/// check only where it may read the check's whole scope: not where an input reaches into `b`,
/// nor where a pattern's fixed part is the root (`//secret-*/x`), nor where a needed check in
/// `b` widens it. Who may read everything is shown it all.
pub async fn a_partial_reader_sees_the_checks_it_may_read_and_their_output_within_their_scope<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = land_checks_in(
        &repo,
        &ada,
        "checks",
        &[
            (
                "a",
                &[
                    check("unit"),
                    check("wide").reading(&["src/**", "//b/**"]),
                    check("glob").reading(&["//secret-*/x"]),
                    check("needy").needing(&["//b:secret"]),
                ],
            ),
            ("b", &[check("secret")]),
        ],
    )
    .await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    pass_all(&harness, &bot).await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Read)]).await;

    let ok = |name: &str| (name.to_owned(), "ok".to_owned());
    let hidden = |name: &str| (name.to_owned(), String::new());
    assert_eq!(
        shown(&harness, &rae, repo.id, landed).await,
        [
            hidden("a:glob"),
            hidden("a:needy"),
            ok("a:unit"),
            hidden("a:wide")
        ]
    );
    // The control: who may read the whole repository is shown every check and its output.
    assert_eq!(
        shown(&harness, &ada, repo.id, landed).await,
        [
            ok("a:glob"),
            ok("a:needy"),
            ok("a:unit"),
            ok("a:wide"),
            ok("b:secret")
        ]
    );
}

/// A reader of folder `a` making a plan is shown only the checks `a` declares, and of their
/// inputs only those whose fixed part it may read; the owner of the same plan sees them all.
pub async fn a_partial_readers_plan_names_only_what_it_may_read<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks_in(
        &repo,
        &ada,
        "checks",
        &[
            ("a", &[check("wide").reading(&["src/**", "//b/**"])]),
            ("b", &[check("secret")]),
        ],
    )
    .await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let work = draft("work");
    repo.stage(&rae, &work, &[("a/src/x", "x\n")]).await;
    repo.stage(&ada, &work, &[("a/src/x", "x\n")]).await;
    let planned = |checks: &[PlannedCheck]| -> Vec<(String, Vec<String>)> {
        checks
            .iter()
            .map(|planned| {
                (
                    planned.check.to_string(),
                    planned.inputs.iter().map(ToString::to_string).collect(),
                )
            })
            .collect()
    };

    let raes = harness.checks().plan(&rae, repo.id, &work).await.unwrap();
    let adas = harness.checks().plan(&ada, repo.id, &work).await.unwrap();

    assert_eq!(
        planned(&raes.checks),
        [("a:wide".to_owned(), vec!["src/**".to_owned()])]
    );
    assert!(
        raes.checks
            .iter()
            .all(|check| matches!(check.outcome, PlanOutcome::Run(_)))
    );
    // The control: the same plan made by who may read everything.
    assert_eq!(
        planned(&adas.checks),
        [
            (
                "a:wide".to_owned(),
                vec!["src/**".to_owned(), "//b/**".to_owned()]
            ),
            ("b:secret".to_owned(), vec!["**".to_owned()]),
        ]
    );
}

/// A plan of a draft that conflicts is refused as its landing is: naming the paths its maker may
/// read, and saying that there are others.
pub async fn a_plans_conflict_names_no_path_its_maker_may_not_read<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let both = |content| [("a/f", content), ("b/f", content)];
    land(&repo, &ada, "base", &both("1\n")).await.unwrap();
    let rae = member(&harness, &ada, "rae", &[("", Access::Write)]).await;
    let work = draft("work");
    repo.stage(&rae, &work, &both("rae\n")).await;
    repo.stage(&ada, &work, &both("late\n")).await;
    land(&repo, &ada, "first", &both("ada\n")).await.unwrap();
    // Taken away since it staged: it reads `a` alone.
    let members = members(&harness);
    revoke_through(&members, &ada, &rae, Access::Write).await;
    members
        .add_grant(
            &ada,
            &organisation("acme"),
            rae.principal().id(),
            &"app".parse().unwrap(),
            Prefix::from("a".parse::<Path>().unwrap()),
            Access::Read,
        )
        .await
        .unwrap();
    let conflict = |path: &str| {
        (
            path.parse().unwrap(),
            PathConflict::File(FileConflict::Lines),
        )
    };

    let raes = harness.checks().plan(&rae, repo.id, &work).await;
    let adas = harness.checks().plan(&ada, repo.id, &work).await;

    assert_eq!(
        raes,
        Err(ChecksError::Plan(PlanError::Rebase(
            LandError::UnreadableConflicts([conflict("a/f")].into())
        )))
    );
    // The control: who may read both is told both.
    assert_eq!(
        adas,
        Err(ChecksError::Plan(PlanError::Rebase(LandError::Conflicts(
            [conflict("a/f"), conflict("b/f")].into()
        ))))
    );
}

/// The paths of a revert that conflicted are shown only where the caller may read them, and the
/// revert's message names the reverted changeset and not the check.
pub async fn a_partial_reader_is_shown_only_the_conflicting_paths_it_may_read<
    H: RunnerDeployment,
>() {
    const BASE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n";
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a/f", BASE), ("b/f", BASE)])
        .await
        .unwrap();
    let file = harness.definitions().file().to_string();
    let specs = [check("unit")];
    let body = crate::contract::runner_deployment::text(&specs);
    harness.teach(
        &body,
        Ok(crate::contract::runner_deployment::definitions(&specs)),
    );
    let bad = land(
        &repo,
        &ada,
        "bad",
        &[
            (file.as_str(), body.as_str()),
            ("a/f", "x\n2\n3\n4\n5\n6\n7\n8\n"),
            ("b/f", "x\n2\n3\n4\n5\n6\n7\n8\n"),
        ],
    )
    .await
    .unwrap();
    let later = draft("later");
    repo.stage(
        &ada,
        &later,
        &[
            ("a/f", "y\n2\n3\n4\n5\n6\n7\n8\n"),
            ("b/f", "y\n2\n3\n4\n5\n6\n7\n8\n"),
        ],
    )
    .await;
    repo.land(&ada, &later, "later").await.unwrap();
    let claimed = harness.jobs().claim(&bot, 1).await.unwrap().unwrap().job;
    harness
        .jobs()
        .report(
            &bot,
            claimed.id,
            result(Outcome::Failed, b"broken"),
            Produced::default(),
            1,
        )
        .await
        .unwrap();
    let rae = member(
        &harness,
        &ada,
        "rae",
        &[(".codehub", Access::Read), ("a", Access::Read)],
    )
    .await;
    let revert_of = |jobs: Vec<Job>| jobs.into_iter().find_map(|job| job.revert);

    let raes = revert_of(
        harness
            .checks()
            .jobs_of(&rae, repo.id, bad, 1)
            .await
            .unwrap(),
    );
    let adas = revert_of(
        harness
            .checks()
            .jobs_of(&ada, repo.id, bad, 1)
            .await
            .unwrap(),
    );

    assert_eq!(
        raes,
        Some(Revert::Conflicted(["a/f".parse().unwrap()].into()))
    );
    // The control: who may read both folders is shown both paths.
    assert_eq!(
        adas,
        Some(Revert::Conflicted(
            ["a/f".parse().unwrap(), "b/f".parse().unwrap()].into()
        ))
    );
}

/// A landing that adds a check whose scope reaches where its author may not read is refused,
/// naming the unreadable prefix; the same check reading only its own folder lands.
pub async fn a_landing_that_adds_a_check_reading_beyond_its_author_is_refused<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("b/secret", "s\n")])
        .await
        .unwrap();
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let file = format!("a/{}", harness.definitions().file());
    let teach = |specs: &[crate::contract::runner_deployment::Spec]| {
        let body = crate::contract::runner_deployment::text(specs);
        harness.teach(
            &body,
            Ok(crate::contract::runner_deployment::definitions(specs)),
        );
        body
    };
    let prying = teach(&[check("pry").reading(&["//b/**"])]);
    let own = teach(&[check("unit").reading(&["src/**"])]);

    let refused = land(&repo, &rae, "pry", &[(file.as_str(), prying.as_str())]).await;
    assert!(
        matches!(
            &refused,
            Err(SourceControlError::Land(LandError::Access(AccessError::PathsDenied {
                access: Access::Read,
                paths,
            }))) if *paths == ["b".parse().unwrap()].into()
        ),
        "{refused:?}"
    );
    // The control: a check reading only what its author may read lands.
    assert!(
        land(&repo, &rae, "own", &[(file.as_str(), own.as_str())])
            .await
            .is_ok()
    );
}

/// Teaches `harness` what the check file listing `specs` reads as, and returns its text.
fn taught<H: RunnerDeployment>(harness: &H, specs: &[Spec]) -> String {
    let body = text(specs);
    harness.teach(&body, Ok(definitions(specs)));
    body
}

/// A landing is judged by the tree it lands, its draft rebased onto `main` as `main` is then:
/// a check added in a draft opened before `helper`, which it needs and which reads `b`, was
/// defined is refused once the two check files merge, naming nothing, and `main` stays.
pub async fn a_landing_is_judged_by_the_tree_it_lands<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let file = format!("a/{}", harness.definitions().file());
    let unit = taught(&harness, &[check("unit")]);
    land(
        &repo,
        &ada,
        "base",
        &[("b/secret", "s\n"), (file.as_str(), unit.as_str())],
    )
    .await
    .unwrap();
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let needy = taught(
        &harness,
        &[check("unit"), check("needy").needing(&["helper"])],
    );
    let late = draft("needy");
    repo.stage(&rae, &late, &[(file.as_str(), needy.as_str())])
        .await;
    let helper = check("helper").reading(&["//b/**"]);
    let helped = taught(&harness, &[helper, check("unit")]);
    let main = land(&repo, &ada, "helper", &[(file.as_str(), helped.as_str())])
        .await
        .unwrap();
    taught(
        &harness,
        &[helper, check("unit"), check("needy").needing(&["helper"])],
    );

    let refused = repo.land(&rae, &late, "needy").await;
    assert!(
        matches!(
            &refused,
            Err(SourceControlError::Land(LandError::Access(
                AccessError::Denied(Action::Read)
            )))
        ),
        "{refused:?}"
    );
    assert_eq!(repo.main().await, Some(main));
}

/// A landing whose check reaches, through a check it needs, where its author may not read is
/// refused naming no path and no check; one whose own input reaches there names that input's
/// prefix.
pub async fn a_landing_refused_for_what_a_need_reads_names_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks_in(&repo, &ada, "checks", &[("b", &[check("secret")])]).await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let file = format!("a/{}", harness.definitions().file());
    let peeking = taught(&harness, &[check("peek").needing(&["//b:secret"])]);
    let prying = taught(&harness, &[check("pry").reading(&["//b/**"])]);

    let refused = land(&repo, &rae, "peek", &[(file.as_str(), peeking.as_str())]).await;
    assert!(
        matches!(
            &refused,
            Err(SourceControlError::Land(LandError::Access(
                AccessError::Denied(Action::Read)
            )))
        ),
        "{refused:?}"
    );
    // The control: the check's own input is named, as its author wrote it.
    let named = land(&repo, &rae, "pry", &[(file.as_str(), prying.as_str())]).await;
    assert!(
        matches!(
            &named,
            Err(SourceControlError::Land(LandError::Access(AccessError::PathsDenied {
                access: Access::Read,
                paths,
            }))) if *paths == ["b".parse().unwrap()].into()
        ),
        "{named:?}"
    );
}

/// The owner of `a` changes `a:unit`, which a check of `b` it may not read needs, and lands: only
/// a check whose definition a landing adds or changes is asked about.
pub async fn a_landing_that_changes_a_needed_check_asks_nothing_of_who_needs_it<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks_in(
        &repo,
        &ada,
        "checks",
        &[
            ("a", &[check("unit")]),
            ("b", &[check("hidden").needing(&["//a:unit"])]),
        ],
    )
    .await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let file = format!("a/{}", harness.definitions().file());
    let narrowed = taught(&harness, &[check("unit").reading(&["src/**"])]);

    let landed = land(&repo, &rae, "narrow", &[(file.as_str(), narrowed.as_str())]).await;
    assert!(landed.is_ok(), "{landed:?}");
}

/// A check file on `main` that cannot be parsed neither lets a changed check of another file
/// through unjudged nor holds back one its author may read.
pub async fn a_check_file_that_cannot_be_parsed_leaves_the_other_files_judged<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let broken = "[[check]\nthis is not a check file\n";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: "not a check file".to_owned(),
        }),
    );
    let first = draft("broken");
    repo.stage(
        &ada,
        &first,
        &[
            ("b/secret", "s\n"),
            (
                format!("c/{}", harness.definitions().file()).as_str(),
                broken,
            ),
        ],
    )
    .await;
    repo.land(&ada, &first, "broken").await.unwrap();
    let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
    let file = format!("a/{}", harness.definitions().file());
    let prying = taught(&harness, &[check("pry").reading(&["//b/**"])]);
    let own = taught(&harness, &[check("unit").reading(&["src/**"])]);

    let refused = land(&repo, &rae, "pry", &[(file.as_str(), prying.as_str())]).await;
    assert!(
        matches!(
            &refused,
            Err(SourceControlError::Land(LandError::Access(AccessError::PathsDenied {
                access: Access::Read,
                paths,
            }))) if *paths == ["b".parse().unwrap()].into()
        ),
        "{refused:?}"
    );
    // The control: a check reading only what its author may read lands beside the broken file.
    let landed = land(&repo, &rae, "own", &[(file.as_str(), own.as_str())]).await;
    assert!(landed.is_ok(), "{landed:?}");
}

/// The check file `a/` holds before `rae` wraps it, the check `pry` that reads `b`, and what `rae`
/// lands: `wrapped` holds the file's checks as the text of the command of `hold` beside a blocking
/// check `bad`, and `smuggled` puts `pry`'s block in that text too, so that it changes `hold`
/// alone. `restored` is the file a revert of `wrapped` would merge to after `smuggled`.
struct Wrapped {
    plain: String,
    wrapped: String,
    smuggled: String,
    restored: String,
}

/// Writes and teaches the files of [`Wrapped`].
fn wrapped<H: RunnerDeployment>(harness: &H) -> Wrapped {
    let header = "version = 1\n\n";
    let block = |spec: Spec| text(&[spec])[header.len()..].to_owned();
    let unit = block(check("unit"));
    let lint = block(check("lint"));
    let pry = check("pry").reading(&["//b/**"]);
    let hold = |command: &str| {
        let mut hold = definitions(&[check("hold").non_blocking()]).remove(0);
        hold.command = Command::new(command).unwrap();
        hold
    };
    let wrap = |inner: &str| {
        format!(
            "{header}[[check]]\nname = \"hold\"\ncommand = \"\"\"\n{inner}\"\"\"\nlabels = []\nblocking = false\ntimeout = 600\nneeds = []\noutputs = []\ncaches = []\n\n{}",
            block(check("bad")),
        )
    };
    let plain = format!("{header}{unit}{lint}");
    let wrapped = wrap(&format!("{unit}{lint}"));
    let smuggled = wrap(&format!("{unit}{}{lint}", block(pry)));
    let restored = format!("{header}{unit}{}{lint}", block(pry));
    harness.teach(&plain, Ok(definitions(&[check("unit"), check("lint")])));
    let bad = definitions(&[check("bad")]).remove(0);
    harness.teach(
        &wrapped,
        Ok(vec![hold(&format!("{unit}{lint}")), bad.clone()]),
    );
    harness.teach(
        &smuggled,
        Ok(vec![hold(&format!("{unit}{}{lint}", block(pry))), bad]),
    );
    harness.teach(
        &restored,
        Ok(definitions(&[check("unit"), pry, check("lint")])),
    );
    Wrapped {
        plain,
        wrapped,
        smuggled,
        restored,
    }
}

/// Reports every job as `bot` until none is left, failing only `bad` of `failing`.
async fn fail_bad_of<H: RunnerDeployment>(harness: &H, bot: &Caller, failing: Address) {
    while let Some(claimed) = harness.jobs().claim(bot, 0).await.unwrap() {
        let job = claimed.job;
        let outcome = if job.changeset == failing && job.check.name.as_str() == "bad" {
            Outcome::Failed
        } else {
            Outcome::Passed
        };
        harness
            .jobs()
            .report(
                bot,
                job.id,
                result(outcome, b"done"),
                Produced::default(),
                0,
            )
            .await
            .unwrap();
    }
}

/// A revert is a merge no landing judged: where a writer of `a` who may not read `b` wraps `a`'s
/// check file in the command of a check beside one that fails, then lands a check reading `b` as
/// text inside that command, the revert of the first would leave that text a check. It conflicts
/// on the check file and lands nothing, and no job of `pry` is made; the control, a revert of
/// the same changeset after a landing elsewhere, lands the file as it was.
pub async fn a_revert_that_would_define_a_check_no_landing_judged_conflicts<H: RunnerDeployment>() {
    for smuggle in [false, true] {
        let harness = H::start().await;
        let ada = harness.caller("ada").await;
        let repo = harness.repository(&ada, "acme").await;
        let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
        let file = format!("a/{}", harness.definitions().file());
        let texts = wrapped(&harness);
        land(
            &repo,
            &ada,
            "base",
            &[("b/secret", "s\n"), (file.as_str(), texts.plain.as_str())],
        )
        .await
        .unwrap();
        let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
        let wrapping = land(
            &repo,
            &rae,
            "wrap",
            &[(file.as_str(), texts.wrapped.as_str())],
        )
        .await
        .unwrap();
        let later = if smuggle {
            (file.as_str(), texts.smuggled.as_str())
        } else {
            ("a/notes", "n\n")
        };
        let main = land(&repo, &rae, "later", &[later]).await.unwrap();

        fail_bad_of(&harness, &bot, wrapping).await;

        let bad = harness
            .checks()
            .jobs_of(&ada, repo.id, wrapping, 0)
            .await
            .unwrap()
            .into_iter()
            .find(|job| job.check.name.as_str() == "bad")
            .unwrap();
        if smuggle {
            assert_eq!(
                bad.revert,
                Some(Revert::Conflicted([file.parse().unwrap()].into()))
            );
            assert_eq!(repo.main().await, Some(main));
            assert_eq!(
                repo.read(&file).await.as_deref(),
                Some(texts.smuggled.as_str())
            );
            assert_ne!(texts.restored, texts.smuggled);
        } else {
            let reverted = repo.main().await.unwrap();
            assert_eq!(bad.revert, Some(Revert::Landed(reverted)));
            assert_eq!(
                repo.read(&file).await.as_deref(),
                Some(texts.plain.as_str())
            );
        }
        let head = repo.main().await.unwrap();
        let checks: Vec<String> = harness
            .checks()
            .jobs_of(&ada, repo.id, head, 0)
            .await
            .unwrap()
            .into_iter()
            .map(|job| job.check.name.to_string())
            .collect();
        assert!(!checks.iter().any(|name| name == "pry"), "{checks:?}");
    }
}

/// A revert can widen, through `needs`, the scope of a check a later landing added: a writer of
/// `a` who may not read `b` narrows `a:helper`, which read `b`, beside a check that fails, then
/// lands `a/sub:mine` needing it; the revert of the first would have `mine` read `b` through
/// `helper`'s output. It conflicts on `mine`'s check file and lands nothing. The control: where
/// `mine` was there from the start, its scope in the reverted changeset's parent covers the one
/// the revert gives it, and the revert lands.
pub async fn a_revert_that_would_widen_a_later_checks_scope_through_its_needs_conflicts<
    H: RunnerDeployment,
>() {
    for from_the_start in [false, true] {
        let harness = H::start().await;
        let ada = harness.caller("ada").await;
        let repo = harness.repository(&ada, "acme").await;
        let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
        let file = format!("a/{}", harness.definitions().file());
        let sub = format!("a/sub/{}", harness.definitions().file());
        let wide = taught(
            &harness,
            &[check("helper").reading(&["//b/**"]).producing(&["out"])],
        );
        let mine = taught(&harness, &[check("mine").needing(&["//a:helper"])]);
        let mut base = vec![("b/secret", "s\n"), (file.as_str(), wide.as_str())];
        if from_the_start {
            base.push((sub.as_str(), mine.as_str()));
        }
        land(&repo, &ada, "base", &base).await.unwrap();
        let rae = member(&harness, &ada, "rae", &[("a", Access::Write)]).await;
        let narrow = taught(
            &harness,
            &[
                check("helper").reading(&["src/**"]).producing(&["out"]),
                check("bad"),
            ],
        );
        let narrowing = land(&repo, &rae, "narrow", &[(file.as_str(), narrow.as_str())])
            .await
            .unwrap();
        let later = if from_the_start {
            ("a/notes", "n\n")
        } else {
            (sub.as_str(), mine.as_str())
        };
        let main = land(&repo, &rae, "later", &[later]).await.unwrap();

        fail_bad_of(&harness, &bot, narrowing).await;

        let bad = harness
            .checks()
            .jobs_of(&ada, repo.id, narrowing, 0)
            .await
            .unwrap()
            .into_iter()
            .find(|job| job.check.name.as_str() == "bad")
            .unwrap();
        if from_the_start {
            let reverted = repo.main().await.unwrap();
            assert_eq!(bad.revert, Some(Revert::Landed(reverted)));
            assert_eq!(repo.read(&file).await.as_deref(), Some(wide.as_str()));
        } else {
            assert_eq!(
                bad.revert,
                Some(Revert::Conflicted([sub.parse().unwrap()].into()))
            );
            assert_eq!(repo.main().await, Some(main));
            assert_eq!(repo.read(&file).await.as_deref(), Some(narrow.as_str()));
        }
    }
}

/// Points `proposal/<name>` of `repo` at a changeset of `ada`'s draft of `name` holding `files`.
async fn proposed<H: RunnerDeployment>(
    harness: &H,
    repo: &crate::contract::Repo<'_, H>,
    ada: &Caller,
    name: &str,
    files: &[(&str, &str)],
) {
    let work = draft(name);
    repo.stage(ada, &work, files).await;
    harness
        .source_control()
        .put_proposal_ref(
            ada,
            repo.id,
            &name.parse().unwrap(),
            &work,
            None,
            Landing {
                message: "try".to_owned(),
                timestamp: 7,
            },
        )
        .await
        .unwrap();
}

/// A reader of folder `a` is listed every proposal, in name order and a page at a time, and each
/// is counted, told and paged by the files under `a` alone: a proposal that changes `b` as well,
/// even past the most files whose lines are counted, answers as its twin that does not.
pub async fn a_partial_readers_proposals_count_only_what_it_may_read<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let hidden: Vec<String> = (0..MAX_DIFF_FILES).map(|n| format!("b/{n}")).collect();
    let mut wide: Vec<(&str, &str)> = hidden.iter().map(|path| (&**path, "h\n")).collect();
    wide.push(("a/x", "1\n2\n"));
    proposed(&harness, &repo, &ada, "both", &wide).await;
    proposed(&harness, &repo, &ada, "mine", &[("a/x", "1\n2\n")]).await;
    proposed(&harness, &repo, &ada, "other", &[("b/y", "h\n")]).await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Read)]).await;
    let page = async |caller: &Caller, after: Option<&ProposalSummary>, limit| {
        harness
            .source_control()
            .proposals(caller, repo.id, after.map(|after| &after.name), limit)
            .await
            .unwrap()
    };

    let first = page(&rae, None, 2).await;
    let [both, mine] = &first.proposals[..] else {
        panic!("{first:?}");
    };
    assert_eq!(both.name.to_string(), "both");
    assert_eq!(mine.name.to_string(), "mine");
    assert_eq!(first.next.as_ref(), Some(&mine.name));
    let counted = Some(LineCounts {
        added: 2,
        removed: 0,
    });
    assert_eq!((both.files, both.lines), (1, counted));
    assert_eq!(
        (&both.about, both.files, both.lines),
        (&mine.about, mine.files, mine.lines)
    );
    assert!(both.about.is_some(), "{both:?}");

    let last = page(&rae, Some(mine), 2).await;
    let [other] = &last.proposals[..] else {
        panic!("{last:?}");
    };
    assert_eq!(other.name.to_string(), "other");
    assert_eq!(last.next, None);
    let nothing = Some(LineCounts {
        added: 0,
        removed: 0,
    });
    assert_eq!(
        (&other.about, other.files, other.lines),
        (&None, 0, nothing)
    );

    // The control: who may read everything counts every file, too many to count their lines.
    let whole = page(&ada, None, 20).await;
    let counts: Vec<_> = whole
        .proposals
        .iter()
        .map(|proposal| (proposal.files, proposal.lines.map(|lines| lines.added)))
        .collect();
    assert_eq!(
        counts,
        [(MAX_DIFF_FILES + 1, None), (1, Some(2)), (1, Some(1))]
    );
}

/// Each check of `plan` with what would become of it, by name.
fn outcomes(plan: &Plan) -> Vec<(String, PlanOutcome)> {
    let mut outcomes: Vec<_> = plan
        .checks
        .iter()
        .map(|planned| (planned.check.to_string(), planned.outcome.clone()))
        .collect();
    outcomes.sort_by(|left, right| left.0.cmp(&right.0));
    outcomes
}

/// A reader of folder `a` is answered a proposal's plan and conflicts from the changes under `a`
/// alone: a proposal that also changes `b`, breaks its check file and conflicts there answers as
/// its twin that does not. What would become of a check that reads `b`, itself or through a check
/// it needs, is not told. Who reads everything is answered as for a draft of the same changes.
pub async fn a_partial_readers_proposal_plan_says_nothing_of_what_it_may_not_read<
    H: RunnerDeployment,
>() {
    const BASE: &str = "1\n2\n3\n";
    const OURS: &str = "ours\n2\n3\n";
    const THEIRS: &str = "theirs\n2\n3\n";
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks_in(
        &repo,
        &ada,
        "checks",
        &[
            (
                "a",
                &[
                    check("unit").reading(&["src/**"]),
                    check("needy").needing(&["//b:secret"]),
                    check("chain").needing(&["needy"]),
                ],
            ),
            ("b", &[check("secret")]),
        ],
    )
    .await;
    land(&repo, &ada, "base", &[("a/src/x", BASE), ("b/y", BASE)])
        .await
        .unwrap();
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    pass_all(&harness, &bot).await;
    let broken = format!("b/{}", harness.definitions().file());
    harness.teach(
        "broken",
        Err(CheckFileError::Invalid {
            line: 1,
            reason: "no checks".to_owned(),
        }),
    );
    proposed(&harness, &repo, &ada, "mine", &[("a/src/x", OURS)]).await;
    proposed(
        &harness,
        &repo,
        &ada,
        "both",
        &[("a/src/x", OURS), ("b/y", OURS), (&broken, "broken")],
    )
    .await;
    let rae = member(&harness, &ada, "rae", &[("a", Access::Read)]).await;
    let plan = async |caller: &Caller, name: &str| {
        harness
            .checks()
            .proposal_plan(caller, repo.id, &name.parse().unwrap())
            .await
    };
    let conflicts = async |caller: &Caller| -> Vec<(String, Vec<String>)> {
        harness
            .source_control()
            .proposals(caller, repo.id, None, 20)
            .await
            .unwrap()
            .proposals
            .into_iter()
            .map(|proposal| {
                (
                    proposal.name.to_string(),
                    proposal
                        .conflicts
                        .unwrap()
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                )
            })
            .collect()
    };
    let named = |name: &str, paths: &[&str]| -> (String, Vec<String>) {
        let paths = paths.iter().map(|path| (*path).to_owned()).collect();
        (name.to_owned(), paths)
    };

    let mine = plan(&rae, "mine").await.unwrap();
    assert_eq!(plan(&rae, "both").await.unwrap(), mine);
    assert_eq!(
        outcomes(&mine),
        [
            ("a:chain".to_owned(), PlanOutcome::Withheld),
            ("a:needy".to_owned(), PlanOutcome::Withheld),
            (
                "a:unit".to_owned(),
                PlanOutcome::Run(vec![RunReason::InputsChanged])
            ),
        ]
    );
    let drafted = harness
        .checks()
        .plan(&ada, repo.id, &draft("mine"))
        .await
        .unwrap();
    assert_eq!(plan(&ada, "mine").await.unwrap(), drafted);
    // The control: who may read `b` meets the check file the proposal broke there.
    assert!(plan(&ada, "both").await.is_err());

    // `main` changes what only `both` changes under `b`.
    land(&repo, &ada, "under-b", &[("b/y", THEIRS)])
        .await
        .unwrap();
    assert_eq!(
        conflicts(&rae).await,
        [named("both", &[]), named("mine", &[])]
    );
    assert_eq!(
        conflicts(&ada).await,
        [named("both", &["b/y"]), named("mine", &[])]
    );
    assert_eq!(
        plan(&rae, "both").await.unwrap(),
        plan(&rae, "mine").await.unwrap()
    );

    land(&repo, &ada, "under-a", &[("a/src/x", THEIRS)])
        .await
        .unwrap();
    assert_eq!(
        conflicts(&rae).await,
        [named("both", &["a/src/x"]), named("mine", &["a/src/x"])]
    );
    let refused = |answer: Result<Plan, ChecksError>| format!("{:?}", answer.unwrap_err());
    assert_eq!(
        refused(plan(&rae, "both").await),
        refused(plan(&rae, "mine").await)
    );
    // A file on `main` where a proposal has a folder is a conflict too.
    proposed(&harness, &repo, &ada, "clash", &[("a/c/x", OURS)]).await;
    land(&repo, &ada, "a-file", &[("a/c", THEIRS)])
        .await
        .unwrap();
    assert_eq!(conflicts(&rae).await[1], named("clash", &["a/c"]));
    // Who may read `a/c/x` alone may not read the file `a/c`, so the clash is not named to them.
    let nell = member(&harness, &ada, "nell", &[("a/c/x", Access::Read)]).await;
    assert_eq!(
        conflicts(&nell).await,
        [named("both", &[]), named("clash", &[]), named("mine", &[])]
    );
    let missing = plan(&rae, "none").await;
    assert!(
        matches!(
            missing,
            Err(ChecksError::Plan(PlanError::MissingProposal(_)))
        ),
        "{missing:?}"
    );
}

/// A proposal's conflicts answer the same whether or not `main` has a file the reader may not
/// read where the proposal has a folder, and name the clash after it in name order either way.
pub async fn a_hidden_file_changes_no_conflict_a_partial_reader_is_told<H: RunnerDeployment>() {
    let mut answers = Vec::new();
    for hidden in [false, true] {
        let harness = H::start().await;
        let ada = harness.caller("ada").await;
        let repo = harness.repository(&ada, "acme").await;
        land(&repo, &ada, "base", &[("kept", "1\n")]).await.unwrap();
        let files = [("a/c/x", "x\n"), ("z/f/x", "x\n")];
        proposed(&harness, &repo, &ada, "mine", &files).await;
        land(&repo, &ada, "clash", &[("z/f", "main\n")])
            .await
            .unwrap();
        if hidden {
            land(&repo, &ada, "hidden", &[("a/c", "main\n")])
                .await
                .unwrap();
        }
        let grants = [("a/c/x", Access::Read), ("z", Access::Read)];
        let rae = member(&harness, &ada, "rae", &grants).await;
        let page = harness
            .source_control()
            .proposals(&rae, repo.id, None, 20)
            .await
            .unwrap();
        let told: Vec<_> = page
            .proposals
            .into_iter()
            .map(|proposal| (proposal.files, proposal.lines, proposal.conflicts))
            .collect();
        answers.push(told);
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0][0].2, Some(vec!["z/f".parse::<Path>().unwrap()]));
}

/// Conflicts are worked out for as many readable changed files as lines are counted for, and for
/// one more are not, which is not the empty list. A file the reader may not read is not counted.
pub async fn conflicts_are_not_worked_out_past_the_most_files<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a/0", "1\n")]).await.unwrap();
    let paths: Vec<String> = (0..=MAX_DIFF_FILES).map(|n| format!("a/{n}")).collect();
    let over: Vec<(&str, &str)> = paths.iter().map(|path| (&**path, "mine\n")).collect();
    let mut at = over[..MAX_DIFF_FILES].to_vec();
    at.push(("b/0", "mine\n"));
    proposed(&harness, &repo, &ada, "at", &at).await;
    proposed(&harness, &repo, &ada, "over", &over).await;
    land(&repo, &ada, "clash", &[("a/0", "main\n")])
        .await
        .unwrap();
    let rae = member(&harness, &ada, "rae", &[("a", Access::Read)]).await;
    let page = harness
        .source_control()
        .proposals(&rae, repo.id, None, 20)
        .await
        .unwrap();
    let told: Vec<_> = page
        .proposals
        .into_iter()
        .map(|proposal| (proposal.files, proposal.conflicts))
        .collect();
    let clash = vec!["a/0".parse::<Path>().unwrap()];
    assert_eq!(
        told,
        [(MAX_DIFF_FILES, Some(clash)), (MAX_DIFF_FILES + 1, None)]
    );
}

/// Listing and planning a proposal, and planning a draft, whose file `main` also changed, on
/// other lines, merge the two to answer, and leave the object store holding what it held.
pub async fn reading_a_proposal_that_merges_stores_nothing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "base", &[("a/x", "1\n2\n3\n")])
        .await
        .unwrap();
    proposed(&harness, &repo, &ada, "mine", &[("a/x", "1\n2\nmine\n")]).await;
    repo.stage(&ada, &draft("open"), &[("a/x", "1\n2\nopen\n")])
        .await;
    land(&repo, &ada, "first", &[("a/x", "main\n2\n3\n")])
        .await
        .unwrap();
    let held = async || {
        harness
            .objects()
            .written(repo.id, None, 1000)
            .await
            .unwrap()
            .into_iter()
            .map(|written| written.address)
            .collect::<Vec<_>>()
    };
    let before = held().await;

    let listed = harness
        .source_control()
        .proposals(&ada, repo.id, None, 20)
        .await
        .unwrap();
    harness
        .checks()
        .proposal_plan(&ada, repo.id, &"mine".parse().unwrap())
        .await
        .unwrap();
    harness
        .checks()
        .plan(&ada, repo.id, &draft("open"))
        .await
        .unwrap();

    assert_eq!(
        listed.proposals[0].conflicts,
        Some(Vec::new()),
        "{listed:?}"
    );
    assert_eq!(held().await, before);
}

/// The job that stands for a folder's unreadable definitions is shown to who may read that folder,
/// and to no one who may not.
pub async fn unreadable_definitions_are_shown_to_who_may_read_their_folder<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let broken = "not a check file";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: broken.to_owned(),
        }),
    );
    let file = harness.definitions().file().to_string();
    let svc = member(&harness, &ada, "svc-reader", &[("svc", Access::Read)]).await;
    let docs = member(&harness, &ada, "docs-reader", &[("docs", Access::Read)]).await;
    let name = draft("broken");
    repo.stage(&ada, &name, &[(&format!("svc/{file}"), broken)])
        .await;
    let landed = repo.land(&ada, &name, "broken").await.unwrap();
    harness.follow().await;

    let checks = harness.checks();
    let shown = checks.jobs_of(&svc, repo.id, landed, 0).await.unwrap();
    assert_eq!(shown.len(), 1);
    let hidden = checks.jobs_of(&docs, repo.id, landed, 0).await.unwrap();
    assert_eq!(hidden, []);
}
