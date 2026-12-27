//! Job secrets (ADR 0095, ADR 0111): set, listed and removed by name under the `secrets` action,
//! never answered back, kept sealed, and handed by the job API to a check's job, which is
//! trusted, and to no run.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::contract::access::Admin;
use crate::contract::runner_deployment::{
    RunnerDeployment, check, land_checks, organisation, runner,
};
use crate::contract::{Deployment, draft, scoped_bot};
use app::domain::checks::check::Command;
use app::domain::checks::secret::{
    ListedSecret, REPOSITORY_SECRET_BYTES_LIMIT, REPOSITORY_SECRET_COUNT_LIMIT, SECRET_VALUE_LIMIT,
    SecretName, SecretValue,
};
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::Path;
use app::port::driven::checks::job_secrets::JobSecrets;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driving::checks::job_api::JobApi;
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::runs::{Runs, StartRun};
use app::port::driving::checks::secrets::{Secrets, SecretsError};
use app::port::driving::organisation::AccessError;
use app::use_case::assembly::Assembly;
use app::use_case::checks::secrets::{JobSecretVault, SecretsService};

fn name(text: &str) -> SecretName {
    text.parse().unwrap()
}

fn value(text: &str) -> SecretValue {
    SecretValue::new(text.to_owned()).unwrap()
}

fn names(listed: &[ListedSecret]) -> Vec<SecretName> {
    listed.iter().map(|secret| secret.name.clone()).collect()
}

/// The secrets port over the deployment's store, sealing with its sealer.
fn secrets<H: Deployment>(harness: &H) -> SecretsService {
    harness.assembly().secrets(harness.vault())
}

/// The secrets port over the deployment's store with no key configured.
fn keyless<H: Deployment>(harness: &H) -> SecretsService {
    let store: Arc<dyn JobSecrets> = harness.job_secrets().clone();
    harness.assembly().secrets(JobSecretVault {
        store,
        sealer: None,
    })
}

/// `acme/app`, administered by `ada`, and `bob`, a member holding `held` on the whole of it.
async fn member_holding<H: RunnerDeployment>(
    harness: &H,
    held: &[Access],
) -> (Caller, Caller, RepositoryId) {
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await.id;
    let bob = harness.caller("bob").await;
    let admin = Admin {
        harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    for access in held {
        admin.grant(&bob, "", *access).await;
    }
    (ada, bob, repo)
}

/// A holder of `secrets` sets, replaces, lists and removes secrets; the list names them only,
/// and the store holds none of the values in clear.
pub async fn a_holder_of_secrets_sets_lists_and_removes_them<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (_, bob, repo) = member_holding(&harness, &[Access::Read, Access::Secrets]).await;
    let port = secrets(&harness);

    port.set(&bob, repo, &name("NPM_TOKEN"), value("first-value"))
        .await
        .unwrap();
    let first = port.list(&bob, repo).await.unwrap()[0].updated_at.unwrap();
    // The time is in whole seconds, so the replacement waits one out.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    port.set(&bob, repo, &name("NPM_TOKEN"), value("second-value"))
        .await
        .unwrap();
    port.set(&bob, repo, &name("AWS_KEY"), value("aws-value"))
        .await
        .unwrap();

    let listed = port.list(&bob, repo).await.unwrap();
    assert_eq!(names(&listed), [name("AWS_KEY"), name("NPM_TOKEN")]);
    assert!(listed[1].updated_at.unwrap() > first, "{listed:?}");
    let stored = harness.job_secrets().sealed(repo).await.unwrap();
    assert_eq!(stored.len(), 2);
    // The replacement is what is kept, not the first value.
    let sealer = harness.vault().sealer.unwrap();
    let (_, replaced) = stored
        .iter()
        .find(|(held, _)| *held == name("NPM_TOKEN"))
        .unwrap();
    assert_eq!(
        sealer.open(repo, &name("NPM_TOKEN"), replaced).await,
        Ok(value("second-value"))
    );
    for (_, sealed) in &stored {
        for clear in ["first-value", "second-value", "aws-value"] {
            let found = sealed
                .bytes()
                .windows(clear.len())
                .any(|window| window == clear.as_bytes());
            assert!(!found, "{clear} is kept in clear");
        }
    }

    port.remove(&bob, repo, &name("NPM_TOKEN")).await.unwrap();
    assert_eq!(
        names(&port.list(&bob, repo).await.unwrap()),
        [name("AWS_KEY")]
    );
    assert_eq!(
        port.remove(&bob, repo, &name("NPM_TOKEN")).await,
        Err(SecretsError::NotFound(name("NPM_TOKEN")))
    );
}

/// `secrets` is asked of setting, listing and removing, and `write` does not include it; the
/// same member is let through once it holds `secrets`.
pub async fn secrets_is_asked_and_write_does_not_include_it<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (ada, bob, repo) = member_holding(&harness, &[Access::Write]).await;
    let port = secrets(&harness);
    let denied = Err(SecretsError::Access(AccessError::Denied(Action::Secrets)));

    assert_eq!(
        port.set(&bob, repo, &name("TOKEN"), value("v")).await,
        denied
    );
    assert_eq!(
        port.list(&bob, repo).await.map(|names| names.len()),
        denied.clone().map(|()| 0)
    );
    assert_eq!(port.remove(&bob, repo, &name("TOKEN")).await, denied);
    assert!(harness.job_secrets().listed(repo).await.unwrap().is_empty());

    Admin {
        harness: &harness,
        caller: &ada,
    }
    .grant(&bob, "", Access::Secrets)
    .await;
    port.set(&bob, repo, &name("TOKEN"), value("v"))
        .await
        .unwrap();
    assert_eq!(
        names(&port.list(&bob, repo).await.unwrap()),
        [name("TOKEN")]
    );
}

/// A repository holds at most [`REPOSITORY_SECRET_COUNT_LIMIT`] secrets, of at most
/// [`REPOSITORY_SECRET_BYTES_LIMIT`] bytes together in a command's environment, so that its jobs'
/// commands can start; a refused secret changes nothing, and a replacement counts once.
pub async fn a_repository_holds_secrets_within_its_limits<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (ada, bob, repo) = member_holding(&harness, &[Access::Read, Access::Secrets]).await;
    let port = secrets(&harness);

    for index in 0..REPOSITORY_SECRET_COUNT_LIMIT {
        port.set(&bob, repo, &name(&format!("S_{index:03}")), value("v"))
            .await
            .unwrap();
    }
    assert_eq!(
        port.set(&bob, repo, &name("ONE_MORE"), value("v")).await,
        Err(SecretsError::Full)
    );
    port.set(&bob, repo, &name("S_000"), value("replaced"))
        .await
        .unwrap();
    let held = names(&port.list(&bob, repo).await.unwrap());
    assert_eq!(held.len(), REPOSITORY_SECRET_COUNT_LIMIT);
    assert!(!held.contains(&name("ONE_MORE")));
    port.remove(&bob, repo, &name("S_001")).await.unwrap();
    port.set(&bob, repo, &name("ONE_MORE"), value("v"))
        .await
        .unwrap();

    // Each big secret takes its name, `=`, its value and a NUL; `ada` administers `beta/app`.
    let other = harness.repository(&ada, "beta").await.id;
    let big = "x".repeat(SECRET_VALUE_LIMIT);
    let each = "BIG_0".len() + 1 + SECRET_VALUE_LIMIT + 1;
    let fit = REPOSITORY_SECRET_BYTES_LIMIT / each;
    for index in 0..fit {
        port.set(&ada, other, &name(&format!("BIG_{index}")), value(&big))
            .await
            .unwrap();
    }
    assert_eq!(
        port.set(&ada, other, &name(&format!("BIG_{fit}")), value(&big))
            .await,
        Err(SecretsError::Full)
    );
    assert_eq!(port.list(&ada, other).await.unwrap().len(), fit);
    // Replacing a big value by a small one counts the small one alone.
    port.set(&ada, other, &name("BIG_0"), value("small"))
        .await
        .unwrap();
    port.set(&ada, other, &name(&format!("BIG_{fit}")), value(&big))
        .await
        .unwrap();
}

/// A decision point that counts the questions of `secrets` asked of it and answers as `inner`
/// does.
struct CountsQuestions {
    inner: Arc<dyn AuthorisationDecision>,
    asked: AtomicU32,
}

impl CountsQuestions {
    fn count(&self, action: Action) {
        if action == Action::Secrets {
            self.asked.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for CountsQuestions {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.count(action);
        self.inner.decide(subject, action, resource).await
    }

    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        self.count(action);
        self.inner.decide_all(subject, action, resources).await
    }
}

/// A bot acting for a holder of `secrets` lists, sets and removes no secret where its token's
/// scope does not name `codehub:repo.secrets`, denied before the decision point is asked of
/// `secrets` (ADR 0102); the same bot whose scope names it is let through.
pub async fn a_bot_administers_secrets_only_where_its_scope_names_them<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await.id;
    let reader = scoped_bot(&ada, "codehub:repo.read");
    let counted = Arc::new(CountsQuestions {
        inner: harness.authorisation().clone(),
        asked: AtomicU32::new(0),
    });
    let authorisation: Arc<dyn AuthorisationDecision> = counted.clone();
    let port = Assembly {
        authorisation,
        ..harness.assembly()
    }
    .secrets(harness.vault());
    let denied = SecretsError::Access(AccessError::Denied(Action::Secrets));

    assert_eq!(
        port.set(&reader, repo, &name("TOKEN"), value("v")).await,
        Err(denied.clone())
    );
    assert_eq!(
        port.list(&reader, repo).await.map(|names| names.len()),
        Err(denied.clone())
    );
    assert_eq!(
        port.remove(&reader, repo, &name("TOKEN")).await,
        Err(denied)
    );
    assert_eq!(counted.asked.load(Ordering::SeqCst), 0);
    assert!(harness.job_secrets().listed(repo).await.unwrap().is_empty());

    let administrator = scoped_bot(&ada, "codehub:repo.read codehub:repo.secrets");
    port.set(&administrator, repo, &name("TOKEN"), value("v"))
        .await
        .unwrap();
    assert!(counted.asked.load(Ordering::SeqCst) > 0);
    assert_eq!(
        names(&port.list(&administrator, repo).await.unwrap()),
        [name("TOKEN")]
    );
}

/// With no key configured a secret cannot be set, and one already kept can still be removed.
pub async fn setting_a_secret_without_a_key_is_refused<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (_, bob, repo) = member_holding(&harness, &[Access::Read, Access::Secrets]).await;
    secrets(&harness)
        .set(&bob, repo, &name("KEPT"), value("v"))
        .await
        .unwrap();
    let port = keyless(&harness);

    assert_eq!(
        port.set(&bob, repo, &name("NEW"), value("v")).await,
        Err(SecretsError::Disabled)
    );
    assert_eq!(names(&port.list(&bob, repo).await.unwrap()), [name("KEPT")]);
    port.remove(&bob, repo, &name("KEPT")).await.unwrap();
    assert!(port.list(&bob, repo).await.unwrap().is_empty());
}

/// A check's job, which runs against a changeset landed on `main`, is handed its repository's
/// secrets with their values; a run's job, against an unlanded workspace, is refused them.
pub async fn a_check_job_is_handed_the_secrets_and_a_run_is_refused<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    secrets(&harness)
        .set(&ada, repo.id, &name("NPM_TOKEN"), value("npm-value"))
        .await
        .unwrap();
    land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let jobs = harness.assembly().jobs().with_secrets(harness.vault());

    let claimed = jobs.claim(&bot, 0).await.unwrap().unwrap();
    assert_eq!(
        jobs.secrets(claimed.job.id, &claimed.token, 1).await,
        Ok(vec![(name("NPM_TOKEN"), value("npm-value"))])
    );

    repo.stage(&ada, &draft("work"), &[("src/a", "a")]).await;
    harness
        .assembly()
        .runs()
        .start(
            &ada,
            repo.id,
            &draft("work"),
            StartRun {
                command: Command::new("make").unwrap(),
                prefix: None,
                add: ["src".parse::<Path>().unwrap()].into(),
                outputs: ["out".parse::<Path>().unwrap()].into(),
            },
        )
        .await
        .unwrap();
    let run = jobs.claim_run(&bot, 1).await.unwrap().unwrap();
    let job = app::domain::checks::job::JobId::new(run.run.id.value());
    assert_eq!(
        jobs.secrets(job, &run.token, 2).await,
        Err(JobsError::Untrusted(job))
    );
}
