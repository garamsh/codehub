//! The numbered history of an organisation's permissions (ADR 0117), and the locks under which
//! they change (ADR 0115).

#[cfg(test)]
pub mod common;

use std::time::Duration;

use adapter_postgres::{Database, PostgresDirectoryPurge};
use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::organisation::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use app::port::driven::organisation::membership::{
    Access, Grant, Membership, MembershipError, Role,
};
use app::port::driven::organisation::repository_directory::{DirectoryError, RepositoryDirectory};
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

/// Why a change was refused, by either of the ports that make one.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    Membership(MembershipError),
    Directory(DirectoryError),
}

#[cfg(test)]
impl From<MembershipError> for Refused {
    fn from(error: MembershipError) -> Self {
        Self::Membership(error)
    }
}

#[cfg(test)]
impl From<DirectoryError> for Refused {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

/// Two administrators of the organisation, as who they are when they change it.
#[cfg(test)]
struct Admins {
    ada: ChangedBy,
    eve: ChangedBy,
}

/// What is committed while a change waits.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum Ahead {
    /// `eve` is taken out of the organisation.
    EveOut,
    /// The organisation or the repository is deleted.
    Deleted(Change),
}

#[cfg(test)]
impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        let ada = harness.bot("ada", actors::BOT).await;
        let bob = harness.caller("bob").await.principal().id();
        let by = ChangedBy::from(&ada).allowed_elsewhere();
        harness
            .directory
            .create_organisation(&acme(), &by)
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
            by,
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
        self.make_as(change, &self.by).await.unwrap();
    }

    /// Makes `change` as `by`, or says why it was refused.
    async fn make_as(&self, change: Change, by: &ChangedBy) -> Result<(), Refused> {
        let (membership, directory) = (&self.harness.membership, &self.harness.directory);
        let (acme, crew, app) = (acme(), crew(), "app".parse().unwrap());
        let (bob, grant) = (self.bob, self.grant());
        let deletion = Deletion {
            at: 1,
            by: by.clone(),
        };
        match change {
            Change::Role(role) => membership.grant_role(&acme, bob, role, by).await?,
            Change::NoRole => membership.revoke_role(&acme, bob, by).await?,
            Change::Grant(true) => membership.add_grant(&acme, bob, grant, by).await?,
            Change::Grant(false) => membership.remove_grant(&acme, bob, &grant, by).await?,
            Change::Team(true) => membership.create_team(&acme, &crew, by).await?,
            Change::Team(false) => membership.delete_team(&acme, &crew, by).await?,
            Change::TeamMember(true) => {
                membership.add_team_member(&acme, &crew, bob, by).await?;
            }
            Change::TeamMember(false) => {
                membership.remove_team_member(&acme, &crew, bob, by).await?;
            }
            Change::TeamGrant(true) => {
                membership.add_team_grant(&acme, &crew, grant, by).await?;
            }
            Change::TeamGrant(false) => {
                membership
                    .remove_team_grant(&acme, &crew, &grant, by)
                    .await?;
            }
            Change::Public(public) => {
                membership
                    .set_public(&acme, self.repository, public, by)
                    .await?;
            }
            Change::Repository(false) => {
                directory.delete_repository(&acme, &app, &deletion).await?;
            }
            Change::Repository(true) => {
                directory.undelete_repository(&acme, &app, by).await?;
            }
            Change::Organisation(false) => {
                directory.delete_organisation(&acme, &deletion).await?;
            }
            Change::Organisation(true) => {
                directory.undelete_organisation(&acme, by).await?;
            }
        }
        Ok(())
    }

    /// Makes `first` as `ada` and, behind it in the line for the organisation's permissions,
    /// `second` as `eve`, both of which wait for a landing that rests on them; returns why
    /// `second` was refused, and asserts that `first` was not.
    async fn in_line(&self, first: Ahead, second: Change, admins: &Admins) -> Result<(), Refused> {
        let mut landing = self.connection().await;
        let mut transaction = landing.begin().await.unwrap();
        let key = LockKey::permissions("acme");
        sqlx::query("select pg_advisory_xact_lock_shared($1, $2)")
            .bind(key.kind)
            .bind(key.number)
            .execute(&mut *transaction)
            .await
            .unwrap();
        let ahead = async {
            match first {
                Ahead::EveOut => self
                    .harness
                    .membership
                    .revoke_role(&acme(), admins.eve.principal, &admins.ada)
                    .await
                    .unwrap(),
                Ahead::Deleted(change) => self.make_as(change, &admins.ada).await.unwrap(),
            }
        };
        let behind = async {
            self.waiting(1).await;
            self.make_as(second, &admins.eve).await
        };
        let release = async {
            self.waiting(2).await;
            transaction.commit().await.unwrap();
        };
        tokio::join!(ahead, behind, release).1
    }

    /// Waits until `count` changes wait for the lock of the organisation's permissions.
    async fn waiting(&self, count: i64) {
        let mut connection = self.connection().await;
        let waits = async {
            loop {
                let found: i64 = sqlx::query_scalar(
                    "select count(*) from pg_locks l join pg_database d on d.oid = l.database \
                     where d.datname = current_database() and l.locktype = 'advisory' \
                         and not l.granted",
                )
                .fetch_one(&mut connection)
                .await
                .unwrap();
                if found == count {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), waits)
            .await
            .unwrap();
    }

    /// How many lines the history has, whoever made them.
    async fn lines(&self) -> i64 {
        sqlx::query_scalar("select count(*) from organisation.permission_changes")
            .fetch_one(&mut self.connection().await)
            .await
            .unwrap()
    }

    /// Makes `ada` and `eve` administrators.
    async fn admins(&self) -> Admins {
        let ada = ChangedBy::from(&self.harness.caller("ada").await);
        let eve = ChangedBy::from(&self.harness.caller("eve").await);
        for admin in [&ada, &eve] {
            self.administers(admin).await;
        }
        Admins { ada, eve }
    }

    async fn administers(&self, admin: &ChangedBy) {
        self.harness
            .membership
            .grant_role(&acme(), admin.principal, Role::Admin, &self.by)
            .await
            .unwrap();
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
        (true, "new_organisation"),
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
    assert_eq!(setup.history().await.len(), 5);
}

/// Whoever takes something away waits for a landing that rests on it, which holds the lock of the
/// organisation's permissions shared (ADR 0115). Giving takes the same lock (ADR 0117).
#[tokio::test]
async fn every_change_of_a_permission_waits_for_a_landing_that_rests_on_them() {
    let setup = Setup::new().await;
    let mut landing = setup.connection().await;
    let mut lines = 1;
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
    assert_eq!(numbers, (1..=17).collect::<Vec<_>>());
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
        .create_organisation(&acme(), &setup.by)
        .await
        .unwrap();
    assert_eq!(
        setup.history().await.last(),
        Some(&(5, true, "new_organisation".to_owned()))
    );
    setup.make(Change::Role(Role::Admin)).await;
    assert_eq!(
        setup.history().await.last(),
        Some(&(6, true, "member bob admin".to_owned()))
    );
}

/// What a change rests on is read again once it no longer waits (ADR 0115): whoever was an
/// administrator when asked and is none when their turn comes changes nothing.
#[tokio::test]
async fn a_change_by_someone_taken_out_while_it_waited_is_refused() {
    let setup = Setup::new().await;
    let admins = setup.admins().await;
    for change in CHANGES {
        let before = setup.lines().await;
        let refused = setup.in_line(Ahead::EveOut, change, &admins).await;

        let expected = if matches!(change, Change::Repository(_) | Change::Organisation(_)) {
            Refused::Directory(DirectoryError::NotAnAdministrator)
        } else {
            Refused::Membership(MembershipError::NotAnAdministrator)
        };
        assert_eq!(refused, Err(expected), "{change:?}");
        assert_eq!(setup.lines().await, before + 1, "{change:?}");

        // The control: an administrator again, eve makes the same change.
        setup.administers(&admins.eve).await;
        setup.make_as(change, &admins.eve).await.unwrap();
        assert_eq!(setup.lines().await, before + 3, "{change:?}");
    }

    // The organisation is deleted now, and bob was made its member no more.
    let bob = ChangedBy {
        principal: setup.bob,
        ..admins.eve.clone()
    };
    let before = setup.lines().await;
    assert_eq!(
        setup.make_as(Change::Organisation(true), &bob).await,
        Err(Refused::Directory(DirectoryError::NotAnAdministrator))
    );
    assert_eq!(setup.lines().await, before);
    setup
        .make_as(Change::Organisation(true), &admins.eve)
        .await
        .unwrap();
}

/// Nothing is given or taken away in an organisation, or on a repository, that was deleted while
/// the change waited.
#[tokio::test]
async fn a_change_of_what_was_deleted_while_it_waited_is_refused() {
    let setup = Setup::new().await;
    let admins = setup.admins().await;
    let app: RepositoryName = "app".parse().unwrap();
    for change in CHANGES {
        let before = setup.lines().await;
        let organisation = Ahead::Deleted(Change::Organisation(false));
        let refused = setup.in_line(organisation, change, &admins).await;
        let expected = if matches!(change, Change::Organisation(_)) {
            Refused::Directory(DirectoryError::OrganisationNotFound(acme()))
        } else if matches!(change, Change::Repository(_)) {
            Refused::Directory(DirectoryError::RepositoryNotFound(acme(), app.clone()))
        } else {
            Refused::Membership(MembershipError::OrganisationNotFound(acme()))
        };
        assert_eq!(refused, Err(expected), "{change:?}");
        assert_eq!(setup.lines().await, before + 1, "{change:?}");
        setup.make(Change::Organisation(true)).await;

        if matches!(
            change,
            Change::Grant(_) | Change::TeamGrant(_) | Change::Public(_)
        ) {
            let before = setup.lines().await;
            let repository = Ahead::Deleted(Change::Repository(false));
            assert_eq!(
                setup.in_line(repository, change, &admins).await,
                Err(Refused::Membership(MembershipError::RepositoryNotFound(
                    setup.repository
                ))),
                "{change:?}"
            );
            assert_eq!(setup.lines().await, before + 1, "{change:?}");
            setup.make(Change::Repository(true)).await;
        }

        // The control: with both there again, eve makes the same change.
        setup.make_as(change, &admins.eve).await.unwrap();
    }
}

/// An outside says who may change what (ADR 0036), so nobody need be a member here, and the
/// organisation must still be there.
#[tokio::test]
async fn a_change_an_outside_allowed_needs_the_organisation_and_no_administrator() {
    let setup = Setup::new().await;
    let outside = Admins {
        ada: setup.by.clone(),
        eve: ChangedBy::from(&setup.harness.caller("eve").await).allowed_elsewhere(),
    };
    setup
        .make_as(Change::Repository(false), &outside.eve)
        .await
        .unwrap();

    let deleted = Ahead::Deleted(Change::Organisation(false));
    assert_eq!(
        setup
            .in_line(deleted, Change::Repository(true), &outside)
            .await,
        Err(Refused::Directory(DirectoryError::RepositoryNotFound(
            acme(),
            "app".parse().unwrap()
        )))
    );
    assert_eq!(
        setup.make_as(Change::Role(Role::Admin), &outside.eve).await,
        Err(Refused::Membership(MembershipError::OrganisationNotFound(
            acme()
        )))
    );
}

/// An organisation made through its use case has its own line as number 1 and its first
/// administrator's as number 2, so the number 0, which says the history had not begun, is read in
/// none made since.
#[tokio::test]
async fn a_new_organisation_and_its_first_administrator_are_its_first_numbers() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;

    let lines: Vec<(i64, bool, String, String)> = sqlx::query_as(
        "select number, given, concat_ws(' ', subject, principal::text, role), changed_by::text \
         from organisation.permission_changes order by number",
    )
    .fetch_all(&mut PgConnection::connect(&harness.url()).await.unwrap())
    .await
    .unwrap();
    let ada = ada.principal().id().to_string();
    assert_eq!(
        lines,
        [
            (1, true, "new_organisation".to_owned(), ada.clone()),
            (2, true, format!("member {ada} admin"), ada),
        ]
    );
}
