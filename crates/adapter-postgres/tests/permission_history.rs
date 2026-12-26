//! The numbered history of an organisation's permissions (ADR 0117), and the locks under which
//! they change (ADR 0115).

#[cfg(test)]
pub mod common;

use std::time::Duration;

use adapter_postgres::{Database, PostgresDirectoryPurge};
use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::organisation::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use app::port::driven::organisation::membership::{
    Access, Grant, Membership, MembershipError, Role,
};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use common::Harness;
use ledger::domain::lock::LockKey;
use sqlx::{Connection, PgConnection};
use test_support::contract::{Deployment, actors};

#[cfg(test)]
fn acme() -> OrganisationName {
    "acme".parse().unwrap()
}

#[cfg(test)]
fn crew() -> TeamName {
    "crew".parse().unwrap()
}

/// `ada`'s organisation with one repository, and `bob`, whose permissions the tests change.
#[cfg(test)]
struct Setup {
    harness: Harness,
    repository: RepositoryId,
    by: ChangedBy,
    bob: PrincipalId,
}

/// Every change of permissions there is, in an order in which each changes something.
#[cfg(test)]
const CHANGES: [Change; 16] = [
    Change::Role(Role::Admin),
    Change::Role(Role::Member),
    Change::Grant(true),
    Change::Grant(false),
    Change::Team(true),
    Change::TeamMember(true),
    Change::TeamGrant(true),
    Change::TeamGrant(false),
    Change::TeamMember(false),
    Change::Team(false),
    Change::Public(true),
    Change::Public(false),
    Change::NoRole,
    Change::Repository(false),
    Change::Repository(true),
    Change::Organisation(false),
];

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum Change {
    Role(Role),
    NoRole,
    Grant(bool),
    Team(bool),
    TeamMember(bool),
    TeamGrant(bool),
    Public(bool),
    Repository(bool),
    Organisation(bool),
}

#[cfg(test)]
impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        let ada = harness.bot("ada", actors::BOT).await;
        let bob = harness.caller("bob").await.principal().id();
        harness
            .directory
            .create_organisation(&acme())
            .await
            .unwrap();
        let repository = harness
            .directory
            .create_repository(&acme(), &"app".parse().unwrap())
            .await
            .unwrap();
        Self {
            harness,
            repository,
            by: (&ada).into(),
            bob,
        }
    }

    fn grant(&self) -> Grant {
        Grant {
            repository: self.repository,
            prefix: Prefix::from("src/lib".parse::<Path>().unwrap()),
            access: Access::Write,
        }
    }

    async fn make(&self, change: Change) {
        let (membership, directory) = (&self.harness.membership, &self.harness.directory);
        let (acme, crew, app) = (acme(), crew(), "app".parse().unwrap());
        let (bob, by) = (self.bob, &self.by);
        let deletion = Deletion {
            at: 1,
            by: by.principal,
            actor: by.actor.clone(),
        };
        match change {
            Change::Role(role) => membership.grant_role(&acme, bob, role, by).await.unwrap(),
            Change::NoRole => membership.revoke_role(&acme, bob, by).await.unwrap(),
            Change::Grant(true) => membership
                .add_grant(&acme, bob, self.grant(), by)
                .await
                .unwrap(),
            Change::Grant(false) => membership
                .remove_grant(&acme, bob, &self.grant(), by)
                .await
                .unwrap(),
            Change::Team(true) => membership.create_team(&acme, &crew, by).await.unwrap(),
            Change::Team(false) => membership.delete_team(&acme, &crew, by).await.unwrap(),
            Change::TeamMember(true) => membership
                .add_team_member(&acme, &crew, bob, by)
                .await
                .unwrap(),
            Change::TeamMember(false) => membership
                .remove_team_member(&acme, &crew, bob, by)
                .await
                .unwrap(),
            Change::TeamGrant(true) => membership
                .add_team_grant(&acme, &crew, self.grant(), by)
                .await
                .unwrap(),
            Change::TeamGrant(false) => membership
                .remove_team_grant(&acme, &crew, &self.grant(), by)
                .await
                .unwrap(),
            Change::Public(public) => membership
                .set_public(&acme, self.repository, public, by)
                .await
                .unwrap(),
            Change::Repository(false) => drop(
                directory
                    .delete_repository(&acme, &app, &deletion)
                    .await
                    .unwrap(),
            ),
            Change::Repository(true) => drop(
                directory
                    .undelete_repository(&acme, &app, by)
                    .await
                    .unwrap(),
            ),
            Change::Organisation(false) => drop(
                directory
                    .delete_organisation(&acme, &deletion)
                    .await
                    .unwrap(),
            ),
            Change::Organisation(true) => {
                drop(directory.undelete_organisation(&acme, by).await.unwrap());
            }
        }
    }

    async fn connection(&self) -> PgConnection {
        PgConnection::connect(&self.harness.url()).await.unwrap()
    }

    /// Each line's number, whether it was given and what it says, oldest first.
    async fn history(&self) -> Vec<(i64, bool, String)> {
        sqlx::query_as(
            "select number, given, concat_ws(' ', subject, \
                 case when principal is not null then 'bob' end, \
                 team, role, case when repository is not null then 'app' end, \
                 convert_from(prefix, 'UTF8'), access) \
             from organisation.permission_changes \
             where organisation = 'acme' and changed_by = $1::uuid \
                 and actor_issuer = 'https://id.test' and actor_subject = $2 \
                 and (principal is null or principal = $3::uuid) \
                 and (repository is null or repository = $4) \
             order by number",
        )
        .bind(self.by.principal.to_string())
        .bind(actors::BOT)
        .bind(self.bob.to_string())
        .bind(i64::try_from(self.repository.value()).unwrap())
        .fetch_all(&mut self.connection().await)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn every_change_of_a_permission_has_a_line_that_says_it_alone() {
    let setup = Setup::new().await;
    for change in CHANGES {
        setup.make(change).await;
    }
    setup.make(Change::Organisation(true)).await;

    let expected = [
        (true, "member bob admin"),
        (true, "member bob member"),
        (true, "grant bob app src/lib write"),
        (false, "grant bob app src/lib write"),
        (true, "team crew"),
        (true, "team_member bob crew"),
        (true, "team_grant crew app src/lib write"),
        (false, "team_grant crew app src/lib write"),
        (false, "team_member bob crew"),
        (false, "team crew"),
        (true, "public app"),
        (false, "public app"),
        (false, "member bob"),
        (false, "repository app"),
        (true, "repository app"),
        (false, "organisation"),
        (true, "organisation"),
    ];
    let expected: Vec<(i64, bool, String)> = (1..)
        .zip(expected)
        .map(|(number, (given, line))| (number, given, line.to_owned()))
        .collect();
    assert_eq!(setup.history().await, expected);
}

#[tokio::test]
async fn what_changes_nothing_or_is_refused_takes_no_number() {
    let setup = Setup::new().await;
    for change in [
        Change::Role(Role::Member),
        Change::Grant(true),
        Change::Team(true),
        Change::Public(true),
    ] {
        setup.make(change).await;
        let before = setup.history().await;
        setup.make(change).await;
        assert_eq!(setup.history().await, before, "{change:?} again");
    }
    let (membership, eve) = (
        &setup.harness.membership,
        setup.harness.caller("eve").await.principal().id(),
    );
    assert_eq!(
        membership
            .add_grant(&acme(), eve, setup.grant(), &setup.by)
            .await,
        Err(MembershipError::NotAMember(eve))
    );
    assert_eq!(setup.history().await.len(), 4);
}

/// Whoever takes something away waits for a landing that rests on it, which holds the lock of the
/// organisation's permissions shared (ADR 0115). Giving takes the same lock (ADR 0117).
#[tokio::test]
async fn every_change_of_a_permission_waits_for_a_landing_that_rests_on_them() {
    let setup = Setup::new().await;
    let mut landing = setup.connection().await;
    let mut lines = 0;
    for change in CHANGES {
        let mut transaction = landing.begin().await.unwrap();
        for key in [LockKey::TERM, LockKey::permissions("acme")] {
            sqlx::query("select pg_advisory_xact_lock_shared($1, $2)")
                .bind(key.kind)
                .bind(key.number)
                .execute(&mut *transaction)
                .await
                .unwrap();
        }
        let made = setup.make(change);
        tokio::pin!(made);
        tokio::select! {
            () = &mut made => panic!("{change:?} did not wait"),
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
        assert_eq!(setup.history().await.len(), lines, "{change:?}");
        transaction.commit().await.unwrap();
        made.await;
        lines += 1;
        assert_eq!(setup.history().await.len(), lines, "{change:?}");
    }
}

#[tokio::test]
async fn changes_at_once_take_numbers_without_a_gap() {
    let setup = Setup::new().await;
    let mut made = tokio::task::JoinSet::new();
    for n in 0..16 {
        let (membership, by) = (setup.harness.membership.clone(), setup.by.clone());
        made.spawn(async move {
            let team: TeamName = format!("team-{n}").parse().unwrap();
            membership.create_team(&acme(), &team, &by).await.unwrap();
        });
    }
    made.join_all().await;

    let numbers: Vec<i64> = setup.history().await.iter().map(|line| line.0).collect();
    assert_eq!(numbers, (1..=16).collect::<Vec<_>>());
}

/// The purge removes the organisation and its repository; what their permissions were stays, and
/// an organisation made later under the name goes on from the last number.
#[tokio::test]
async fn the_history_outlives_the_organisation_and_its_repository() {
    let setup = Setup::new().await;
    for change in [
        Change::Role(Role::Member),
        Change::Grant(true),
        Change::Organisation(false),
    ] {
        setup.make(change).await;
    }
    let before = setup.history().await;
    let due = DueBefore {
        deletion: 10,
        import_progress: 0,
        looked: 10,
    };
    let purge =
        PostgresDirectoryPurge::new(&Database::connect(&setup.harness.url(), 2).await.unwrap());
    let mut purged = Vec::new();
    while let Some(claim) = purge.claim(due, 100, 0).await.unwrap() {
        match &claim.condemned {
            Condemned::Repository { repository, .. } => {
                while purge.remove_rows(*repository, claim.token).await.unwrap() > 0 {}
                purge
                    .remove_repository(*repository, claim.token)
                    .await
                    .unwrap();
                purged.push("repository");
            }
            Condemned::Organisation(name) => {
                purge.remove_organisation(name, claim.token).await.unwrap();
                purged.push("organisation");
            }
        }
    }
    assert_eq!(purged, ["repository", "organisation"]);
    assert_eq!(setup.history().await, before);

    setup
        .harness
        .directory
        .create_organisation(&acme())
        .await
        .unwrap();
    setup.make(Change::Role(Role::Admin)).await;
    assert_eq!(
        setup.history().await.last(),
        Some(&(4, true, "member bob admin".to_owned()))
    );
}

/// An organisation made through its use case has its first administrator as number 1, so the
/// number 0, which says the history had not begun, is read in none made since.
#[tokio::test]
async fn the_first_administrator_of_a_new_organisation_is_its_first_number() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;

    let lines: Vec<(i64, String, bool, String, String)> = sqlx::query_as(
        "select number, subject, given, role, principal::text \
         from organisation.permission_changes order by number",
    )
    .fetch_all(&mut PgConnection::connect(&harness.url()).await.unwrap())
    .await
    .unwrap();
    assert_eq!(
        lines,
        [(
            1,
            "member".to_owned(),
            true,
            "admin".to_owned(),
            ada.principal().id().to_string(),
        )]
    );
}
