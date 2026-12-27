//! What a landing reads and writes of the ledger (ADR 0115, "A landing"; ADR 0128) through any
//! adapter of its port.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::organisation::membership::{Access, Grant, Membership, Role};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use ledger::domain::body::{self, Body, Holder, Permissions, Used};
use ledger::domain::chain::breaks;
use ledger::domain::digest::{CommitName, ContentDigest, EditsDigest};
use ledger::domain::edits::{ChangedPath, Entry};
use ledger::domain::field::{Count, Id, Text, Time};
use ledger::domain::landing::{Draft, Grounds, Landed, Landing, MAIN, Work};
use ledger::domain::record::{
    Commit, Header, How, Made, MoveRecord, NewChange, NewMove, NewTakeover, Recorded, RefPosition,
    VersionRef,
};
use ledger::domain::who::{CODEHUB, Who};
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, BodyState, LedgerError};

use super::Deployment;

/// Landings that refuse the first moves of `main` they are asked for, with what `refused` answers
/// each, and count the moves asked.
pub struct Refusing {
    /// The landings that do the rest.
    pub inner: Arc<dyn Landings>,
    /// How many moves are refused yet.
    pub refusals: AtomicU32,
    /// The answer.
    pub refused: fn(&Landing) -> Result<Outcome, LedgerError>,
    /// How many were asked.
    pub asked: AtomicU32,
}

impl Refusing {
    /// `inner` with its first `refusals` moves refused.
    #[must_use]
    pub fn new(
        inner: Arc<dyn Landings>,
        refusals: u32,
        refused: fn(&Landing) -> Result<Outcome, LedgerError>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            refusals: AtomicU32::new(refusals),
            refused,
            asked: AtomicU32::new(0),
        })
    }
}

#[async_trait::async_trait]
impl Landings for Refusing {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        self.inner.grounds(asked).await
    }

    async fn land(&self, attempt: Attempt, landing: &Landing) -> Result<Outcome, LedgerError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let refuse = self
            .refusals
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if refuse {
            (self.refused)(landing)
        } else {
            self.inner.land(attempt, landing).await
        }
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        self.inner.arrived_at(repository, commit).await
    }
}

/// `acme` with the repository `app` and the team `crew`, `ada` its administrator, and `bob`, a
/// member who may write under `src` and lands.
pub struct Setup<H> {
    /// The harness.
    pub harness: H,
    /// The repository.
    pub repository: RepositoryId,
    /// `ada`.
    pub ada: PrincipalId,
    /// `bob`.
    pub bob: PrincipalId,
}

/// The organisation of the scenarios.
#[must_use]
pub fn acme() -> OrganisationName {
    "acme".parse().unwrap()
}

fn app() -> RepositoryName {
    "app".parse().unwrap()
}

fn crew() -> TeamName {
    "crew".parse().unwrap()
}

fn count(value: u64) -> Count {
    Count::new(value).unwrap()
}

/// `principal` as the ledger names it.
#[must_use]
pub fn id(principal: PrincipalId) -> Id {
    principal.to_string().parse().unwrap()
}

/// The commit `byte`, as the store of today names it.
#[must_use]
pub fn commit(byte: u8) -> Commit {
    Commit {
        name: CommitName::Stored([byte; 32]),
        digest: ContentDigest::Stored([byte; 32]),
    }
}

fn edits(content: &[u8]) -> Option<EditsDigest> {
    EditsDigest::of([ChangedPath {
        path: b"src/a.txt".to_vec(),
        before: None,
        after: Some(Entry::file(false, content)),
    }])
}

/// `hours` hours after `at`.
fn hours_after(at: Time, hours: i64) -> Time {
    Time::from_unix_micros(at.unix_micros() + hours * 3_600_000_000).unwrap()
}

/// `principal` as who changes the permissions, which nothing here judges.
const fn changed_by(principal: PrincipalId) -> ChangedBy {
    ChangedBy {
        principal,
        actor: None,
        as_administrator: false,
    }
}

impl<H: Deployment> Setup<H> {
    /// Sets it up.
    ///
    /// # Panics
    ///
    /// Panics where the harness refuses it.
    pub async fn new() -> Self {
        let harness = H::start().await;
        let (ada, bob) = (
            harness.principal_id("ada").await,
            harness.principal_id("bob").await,
        );
        let by = changed_by(ada);
        let directory = harness.directory();
        directory.create_organisation(&acme(), &by).await.unwrap();
        let repository = directory.create_repository(&acme(), &app()).await.unwrap();
        let setup = Self {
            harness,
            repository,
            ada,
            bob,
        };
        let membership = setup.harness.membership();
        for (principal, role) in [(ada, Role::Admin), (bob, Role::Member)] {
            membership
                .grant_role(&acme(), principal, role, &by)
                .await
                .unwrap();
        }
        membership
            .add_grant(&acme(), bob, setup.grant("src"), &by)
            .await
            .unwrap();
        membership.create_team(&acme(), &crew(), &by).await.unwrap();
        setup
    }

    /// `ada`, who changes the permissions.
    #[must_use]
    pub const fn by(&self) -> ChangedBy {
        changed_by(self.ada)
    }

    /// A grant of `write` under `prefix`.
    ///
    /// # Panics
    ///
    /// Panics where `prefix` is no path.
    #[must_use]
    pub fn grant(&self, prefix: &str) -> Grant {
        Grant {
            repository: self.repository,
            prefix: Prefix::from(prefix.parse::<Path>().unwrap()),
            access: Access::Write,
        }
    }

    /// The repository as the ledger names it.
    #[must_use]
    pub fn of(&self) -> Count {
        count(self.repository.value())
    }

    /// The attempt `n` of `principal`.
    ///
    /// # Panics
    ///
    /// Never: the id is one.
    #[must_use]
    pub fn attempt(principal: Id, n: u16) -> Attempt {
        Attempt {
            principal,
            id: format!("01890a5d-ac96-774b-bcce-b302099a{n:04x}")
                .parse()
                .unwrap(),
        }
    }

    /// What `attempt` is judged on.
    ///
    /// # Panics
    ///
    /// Panics where it cannot be read.
    pub async fn grounds(&self, attempt: Attempt) -> Grounds {
        let asked = Asked {
            attempt,
            repository: self.of(),
            organisation: Text::from("acme"),
        };
        self.harness.landings().grounds(&asked).await.unwrap()
    }

    /// A landing by `principal` of the commit `to` with a change to `src/a.txt`, judged on
    /// `grounds`, over `main` where they found it.
    ///
    /// # Panics
    ///
    /// Panics where the grounds do not allow it.
    #[must_use]
    pub fn landing(&self, principal: Id, grounds: Grounds, to: u8) -> Landing {
        let before = grounds.main.map(|name| {
            let CommitName::Stored(bytes) = name else {
                panic!("a name of Git's");
            };
            commit(bytes[0])
        });
        Landing {
            work: Work {
                repository: self.of(),
                draft: Some(Draft {
                    name: Text::from("work"),
                    instance: Count::ONE,
                    version: Count::ONE,
                }),
                undoes: None,
            },
            used: grounds
                .held
                .writing(principal, [&b"src/a.txt"[..]])
                .unwrap(),
            who: Who::principal(principal),
            before,
            after: commit(to),
            edits: edits(&[to]),
            made: Made {
                how: How::Sealed.into(),
                tool: None,
                tool_version: None,
            },
            salt: [to; 32],
            organisation: Text::from("acme"),
            answers_until: None,
            held_until: hours_after(grounds.now, 1),
            grounds,
        }
    }

    /// Reads, judges and records `bob`'s attempt `n` to land the commit `to`.
    ///
    /// # Panics
    ///
    /// Panics where it does not land.
    pub async fn land(&self, n: u16, to: u8) -> Landed {
        let bob = id(self.bob);
        let attempt = Self::attempt(bob, n);
        let landing = self.landing(bob, self.grounds(attempt).await, to);
        match self.record(attempt, &landing).await {
            Ok(Outcome::Landed(landed)) => landed,
            other => panic!("{other:?}"),
        }
    }

    /// Records `landing`.
    ///
    /// # Errors
    ///
    /// As the port.
    pub async fn record(
        &self,
        attempt: Attempt,
        landing: &Landing,
    ) -> Result<Outcome, LedgerError> {
        self.harness.landings().land(attempt, landing).await
    }

    /// Moves `main` as a server that records nothing does.
    ///
    /// # Panics
    ///
    /// Panics where `main` is not at `from`.
    pub async fn move_unrecorded(&self, from: Option<u8>, to: u8) {
        let address = |byte: u8| Address::from_digest([byte; 32]);
        self.harness
            .log()
            .compare_and_swap(self.repository, Ref::Main, from.map(address), address(to))
            .await
            .unwrap();
    }

    /// Where `main` points.
    ///
    /// # Panics
    ///
    /// Panics where it cannot be read.
    pub async fn main(&self) -> Option<Address> {
        self.harness
            .log()
            .read_ref(self.repository, Ref::Main)
            .await
            .unwrap()
    }

    /// The moves of `main`, whose digests and order hold.
    ///
    /// # Panics
    ///
    /// Panics where they do not.
    pub async fn moves(&self) -> Vec<Recorded<MoveRecord>> {
        let moves = self
            .harness
            .ledger()
            .moves(self.of(), &Text::from(MAIN), Count::ZERO)
            .await
            .unwrap();
        assert_eq!(breaks(&moves), Vec::new());
        moves
    }

    /// Moves the ref of the rules, as a change of them does.
    ///
    /// # Panics
    ///
    /// Panics where the ledger refuses it.
    pub async fn change_rules(&self) {
        let ledger = self.harness.ledger();
        let rules = Text::from("rules");
        let moves = ledger.moves(self.of(), &rules, Count::ZERO).await.unwrap();
        let before = moves.last().and_then(|last| last.record.given.after);
        let next = u8::try_from(moves.len()).unwrap() + 1;
        let movement = NewMove {
            header: Header {
                repository: self.of(),
                at: Time::from_unix_micros(0).unwrap(),
                who: Who::principal(id(self.ada)),
            },
            reference: rules,
            before,
            after: Some(commit(next)),
            arrived: BTreeSet::new(),
            left: BTreeSet::new(),
            undoes: None,
            carried_by: None,
            rules: None,
            judge: None,
            filled: BTreeMap::new(),
            generations: BTreeSet::new(),
            edits_read: BTreeSet::new(),
            refs: BTreeSet::new(),
            used: None,
        };
        ledger
            .record_move(None, movement, Vec::new())
            .await
            .unwrap();
    }
}

/// A landing records its change, its one version, the permissions it used and its move, and moves
/// `main`, all resting on what was read.
pub async fn a_landing_is_recorded_whole<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    setup.change_rules().await;
    let attempt = Setup::<H>::attempt(bob, 1);
    let grounds = setup.grounds(attempt).await;
    assert_eq!((grounds.main, grounds.last), (None, None));
    assert_eq!(grounds.rules, Some(Count::ONE));
    assert!(grounds.held.copy > Count::ZERO);
    let landing = setup.landing(bob, grounds, 1);
    let Ok(Outcome::Landed(landed)) = setup.record(attempt, &landing).await else {
        panic!("did not land");
    };
    let version = VersionRef {
        change: landing.grounds.change,
        version: Count::ONE,
    };
    assert_eq!(
        landed,
        Landed {
            work: landing.work.clone(),
            name: commit(1).name,
            position: Count::ONE,
            arrived: version,
        }
    );
    assert_eq!(setup.main().await, Some(Address::from_digest([1; 32])));

    let ledger = setup.harness.ledger();
    let moves = setup.moves().await;
    let [movement] = moves.as_slice() else {
        panic!("{moves:?}");
    };
    let given = &movement.record.given;
    assert_eq!((given.before, given.after), (None, Some(commit(1))));
    assert_eq!(given.header.who, Who::principal(bob));
    assert_eq!(given.header.at, landing.grounds.now);
    assert_eq!(given.arrived, BTreeSet::from([version]));
    assert_eq!(
        (given.rules, given.judge),
        (Some(Count::ONE), Some(Count::ONE))
    );
    let Some(BodyState::Kept(used)) = ledger.body(setup.of(), given.used.unwrap()).await.unwrap()
    else {
        panic!("the permissions used are not kept");
    };
    assert_eq!(used.bytes(), landing.used.bytes());

    let kept = ledger
        .change(setup.of(), version.change)
        .await
        .unwrap()
        .unwrap();
    assert!(kept.change.holds());
    assert_eq!(kept.change.record.given.owner, bob);
    let [kept] = kept.versions.as_slice() else {
        panic!("{kept:?}");
    };
    assert!(kept.holds());
    assert_eq!(kept.record.reference(), version);
    assert_eq!(kept.record.first, Some(version));
    assert_eq!(kept.record.given.made, landing.made);
    assert_eq!(kept.record.given.name, commit(1).name);

    let second = setup.land(2, 2).await;
    assert_eq!(second.position, count(2));
    assert_eq!(setup.moves().await.len(), 2);
}

/// An attempt that landed answers what it did, however often it is asked and whatever came after:
/// another landing, or a later version of the same opening. Another opening is another landing.
pub async fn an_attempt_that_landed_answers_what_it_did<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    let attempt = Setup::<H>::attempt(bob, 1);
    let first = setup.land(1, 1).await;
    setup.land(2, 2).await;

    let grounds = setup.grounds(attempt).await;
    assert_eq!(grounds.landed, Some(first.clone()));
    let mut again = setup.landing(bob, grounds, 3);
    again.work.draft.as_mut().unwrap().version = count(7);
    assert_eq!(
        setup.record(attempt, &again).await,
        Ok(Outcome::Landed(first.clone()))
    );
    again.work.draft.as_mut().unwrap().instance = count(2);
    assert_eq!(
        setup.record(attempt, &again).await,
        Err(LedgerError::AttemptReused)
    );
    assert_eq!(setup.moves().await.len(), 2);
    assert_eq!(setup.main().await, Some(Address::from_digest([2; 32])));

    // The same id is another attempt where another principal made it.
    let ada = id(setup.ada);
    assert_eq!(
        setup.grounds(Setup::<H>::attempt(ada, 1)).await.landed,
        None
    );
}

/// An attempt id that did something other than land is no landing's.
pub async fn an_attempt_that_did_something_else_is_refused<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    let attempt = Setup::<H>::attempt(bob, 1);
    let landing = setup.landing(bob, setup.grounds(attempt).await, 1);
    setup
        .harness
        .ledger()
        .open_change(
            Some(attempt),
            NewChange {
                header: Header {
                    repository: setup.of(),
                    at: landing.grounds.now,
                    who: Who::principal(bob),
                },
                owner: bob,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        setup.record(attempt, &landing).await,
        Err(LedgerError::AttemptReused)
    );
    let asked = Asked {
        attempt,
        repository: setup.of(),
        organisation: Text::from("acme"),
    };
    assert_eq!(
        setup.harness.landings().grounds(&asked).await,
        Err(LedgerError::AttemptReused)
    );
    assert_eq!(setup.main().await, None);
}

/// What moved `main` without a record, a server that writes none or an import, is recorded by the
/// next landing as one move of codehub's own that says nothing was judged.
pub async fn what_moved_main_without_a_record_is_recorded_as_one_move<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    setup.move_unrecorded(None, 1).await;
    assert_eq!(setup.land(1, 2).await.position, count(2));
    setup.move_unrecorded(Some(2), 3).await;
    setup.move_unrecorded(Some(3), 4).await;
    assert_eq!(setup.land(2, 5).await.position, count(4));

    let moves = setup.moves().await;
    let between = |at: usize| {
        let given = &moves[at].record.given;
        (given.before, given.after)
    };
    assert_eq!(between(0), (None, Some(commit(1))));
    assert_eq!(between(1), (Some(commit(1)), Some(commit(2))));
    assert_eq!(between(2), (Some(commit(2)), Some(commit(4))));
    assert_eq!(between(3), (Some(commit(4)), Some(commit(5))));
    for at in [0, 2] {
        let given = &moves[at].record.given;
        assert_eq!(given.header.who, Who::principal(CODEHUB));
        assert_eq!((given.rules, given.judge, given.used), (None, None, None));
        assert_eq!(given.arrived, BTreeSet::new());
    }
}

/// A commit that landed is found by the move it arrived with, and one that `main` was moved to
/// without a record by none.
pub async fn a_commit_is_found_by_the_move_it_arrived_with<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    setup.move_unrecorded(None, 1).await;
    setup.land(1, 2).await;
    setup.land(2, 3).await;
    let landings = setup.harness.landings();
    for (to, position) in [(1, None), (2, Some(2)), (3, Some(3)), (4, None)] {
        let found = landings.arrived_at(setup.of(), &commit(to).name).await;
        assert_eq!(found, Ok(position.map(count)), "{to}");
    }
}

/// A landing whose edits another version already had names that version as the first.
pub async fn the_same_edits_name_the_version_that_had_them_first<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    let first = setup.land(1, 1).await.arrived;
    let attempt = Setup::<H>::attempt(bob, 2);
    let mut landing = setup.landing(bob, setup.grounds(attempt).await, 2);
    landing.edits = edits(&[1]);
    let Ok(Outcome::Landed(landed)) = setup.record(attempt, &landing).await else {
        panic!("did not land");
    };
    let ledger = setup.harness.ledger();
    let kept = ledger
        .change(setup.of(), landed.arrived.change)
        .await
        .unwrap()
        .unwrap();
    assert!(kept.versions[0].holds());
    assert_eq!(kept.versions[0].record.first, Some(first));
    let row = ledger
        .edits(setup.of(), landing.edits.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.first, row.count), (first, count(2)));
    assert_eq!(setup.moves().await.len(), 2);
}

/// What a landing rests on, each changed after its first step read it.
#[derive(Clone, Copy, Debug)]
pub enum Rested {
    /// Another landing moved `main`.
    Main,
    /// A server that records nothing moved `main`.
    Unrecorded,
    /// The rules changed.
    Rules,
    /// The term was raised.
    Term,
    /// The grant used was taken away.
    Grant,
    /// The member left the team whose grant was used.
    TeamMember,
    /// The team's grant used was taken away.
    TeamGrant,
    /// The administrator who lands became a member.
    Admin,
    /// The repository was deleted.
    Repository,
    /// The organisation was deleted.
    Organisation,
}

impl Rested {
    /// Every one there is.
    pub const ALL: [Self; 10] = [
        Self::Main,
        Self::Unrecorded,
        Self::Rules,
        Self::Term,
        Self::Grant,
        Self::TeamMember,
        Self::TeamGrant,
        Self::Admin,
        Self::Repository,
        Self::Organisation,
    ];

    /// Gives the landing what it rests on: who lands.
    ///
    /// # Panics
    ///
    /// Panics where the harness refuses it.
    pub async fn give<H: Deployment>(self, setup: &Setup<H>) -> Id {
        let (membership, by) = (setup.harness.membership(), setup.by());
        match self {
            Self::TeamMember | Self::TeamGrant => {
                let (bob, crew) = (setup.bob, crew());
                membership
                    .remove_grant(&acme(), bob, &setup.grant("src"), &by)
                    .await
                    .unwrap();
                // Another in the team, who stays where bob is taken out of it.
                for member in [setup.ada, bob] {
                    membership
                        .add_team_member(&acme(), &crew, member, &by)
                        .await
                        .unwrap();
                }
                membership
                    .add_team_grant(&acme(), &crew, setup.grant("src"), &by)
                    .await
                    .unwrap();
                id(bob)
            }
            Self::Admin => id(setup.ada),
            Self::Main
            | Self::Unrecorded
            | Self::Rules
            | Self::Term
            | Self::Grant
            | Self::Repository
            | Self::Organisation => id(setup.bob),
        }
    }

    /// Changes it.
    ///
    /// # Panics
    ///
    /// Panics where the harness refuses it.
    pub async fn change<H: Deployment>(self, setup: &Setup<H>) {
        let (membership, by) = (setup.harness.membership(), setup.by());
        let directory = setup.harness.directory();
        let deletion = Deletion {
            at: 1,
            by: by.clone(),
        };
        match self {
            Self::Main => drop(setup.land(100, 101).await),
            Self::Unrecorded => {
                let from = setup.main().await.map(|at| at.digest()[0]);
                setup.move_unrecorded(from, 101).await;
            }
            Self::Rules => setup.change_rules().await,
            Self::Term => {
                let takeover = NewTakeover::timeline(Time::from_unix_micros(0).unwrap());
                setup.harness.ledger().raise_term(takeover).await.unwrap();
            }
            Self::Grant => membership
                .remove_grant(&acme(), setup.bob, &setup.grant("src"), &by)
                .await
                .unwrap(),
            Self::TeamMember => membership
                .remove_team_member(&acme(), &crew(), setup.bob, &by)
                .await
                .unwrap(),
            Self::TeamGrant => membership
                .remove_team_grant(&acme(), &crew(), &setup.grant("src"), &by)
                .await
                .unwrap(),
            Self::Admin => membership
                .grant_role(&acme(), setup.ada, Role::Member, &by)
                .await
                .unwrap(),
            Self::Repository => drop(
                directory
                    .delete_repository(&acme(), &app(), &deletion)
                    .await
                    .unwrap(),
            ),
            Self::Organisation => drop(
                directory
                    .delete_organisation(&acme(), &deletion)
                    .await
                    .unwrap(),
            ),
        }
    }

    /// What the landing is then answered.
    #[must_use]
    pub const fn outcome(self) -> Outcome {
        match self {
            Self::Main | Self::Unrecorded => Outcome::Moved(Some(CommitName::Stored([101; 32]))),
            Self::Rules => Outcome::Changed(Changed::Rules),
            Self::Term => Outcome::Changed(Changed::Term),
            Self::Grant
            | Self::TeamMember
            | Self::TeamGrant
            | Self::Admin
            | Self::Repository
            | Self::Organisation => Outcome::Changed(Changed::Permissions),
        }
    }

    /// Whether the landing goes through once judged again.
    #[must_use]
    pub const fn lands_again(self) -> bool {
        matches!(
            self,
            Self::Main | Self::Unrecorded | Self::Rules | Self::Term
        )
    }
}

/// Whatever a landing rests on that changed after it was read stops it, leaves nothing of it, and
/// leaves its attempt id for the landing judged again.
pub async fn a_landing_whose_grounds_changed_records_nothing<H: Deployment>() {
    for rested in Rested::ALL {
        let setup = Setup::<H>::new().await;
        setup.land(1, 1).await;
        let lands = rested.give(&setup).await;
        let attempt = Setup::<H>::attempt(lands, 2);
        let landing = setup.landing(lands, setup.grounds(attempt).await, 2);
        rested.change(&setup).await;
        let (main, moves) = (setup.main().await, setup.moves().await);

        assert_eq!(
            setup.record(attempt, &landing).await,
            Ok(rested.outcome()),
            "{rested:?}"
        );
        assert_eq!(setup.main().await, main, "{rested:?}");
        assert_eq!(setup.moves().await, moves, "{rested:?}");
        let ledger = setup.harness.ledger();
        let change = ledger.change(setup.of(), landing.grounds.change).await;
        assert_eq!(change, Ok(None), "{rested:?}");
        let edits = ledger.edits(setup.of(), landing.edits.unwrap()).await;
        assert_eq!(edits, Ok(None), "{rested:?}");

        let grounds = setup.grounds(attempt).await;
        assert_eq!(grounds.landed, None, "{rested:?}");
        if rested.lands_again() {
            let landing = setup.landing(lands, grounds, 2);
            assert!(
                matches!(
                    setup.record(attempt, &landing).await,
                    Ok(Outcome::Landed(_))
                ),
                "{rested:?}"
            );
        }
    }
}

/// `main` moved on and put back where the landing expects it, by a server that records nothing, has
/// moved: the ledger's last move is not the one the landing was judged on.
///
/// # Panics
///
/// Panics where the ledger does not do as it says.
pub async fn a_landing_whose_main_moved_on_and_back_records_nothing<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    setup.land(1, 1).await;
    let bob = id(setup.bob);
    let attempt = Setup::<H>::attempt(bob, 2);
    let landing = setup.landing(bob, setup.grounds(attempt).await, 2);
    setup.land(3, 3).await;
    setup.move_unrecorded(Some(3), 1).await;

    let main = setup.main().await;
    assert_eq!(main, Some(Address::from_digest([1; 32])));
    assert!(matches!(
        setup.record(attempt, &landing).await,
        Ok(Outcome::Moved(Some(_)))
    ));
    assert_eq!(setup.main().await, main);
    assert_eq!(setup.moves().await.len(), 2);
}

/// A landing whose hold in the store has ended does not move `main`, and neither does one whose
/// outside's answers are past their limit.
pub async fn a_landing_past_its_time_records_nothing<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    let attempt = Setup::<H>::attempt(bob, 1);
    let mut landing = setup.landing(bob, setup.grounds(attempt).await, 1);
    let (past, until) = (landing.grounds.now, landing.held_until);
    landing.held_until = past;
    assert_eq!(setup.record(attempt, &landing).await, Ok(Outcome::Expired));
    landing.held_until = until;

    landing.used.permissions = Permissions::Questions(BTreeSet::from([body::Question {
        principal: bob,
        actor: None,
        action: Text::from("write"),
        resource: None,
        path: Some(Text::from("src/a.txt")),
        allowed: true,
        asked_at: past,
    }]));
    landing.answers_until = Some(past);
    assert_eq!(
        setup.record(attempt, &landing).await,
        Ok(Outcome::Changed(Changed::Permissions))
    );
    assert_eq!((setup.main().await, setup.moves().await.len()), (None, 0));

    // The control: the same landing within both times.
    landing.answers_until = Some(until);
    assert!(matches!(
        setup.record(attempt, &landing).await,
        Ok(Outcome::Landed(_))
    ));
}

/// The attempt of a revert asked again for another landing to undo is refused as another content,
/// and asked again for the same it answers what it did.
///
/// # Panics
///
/// Panics where the ledger does not do as it says.
pub async fn an_attempt_at_a_revert_is_of_the_landing_it_undoes<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    setup.land(1, 1).await;
    let undoing = |position| {
        Some(RefPosition {
            reference: Text::from(MAIN),
            position,
        })
    };
    let attempt = Setup::<H>::attempt(CODEHUB, 1);
    let of_bob = setup.grounds(Setup::<H>::attempt(id(setup.bob), 2)).await;
    let mut revert = setup.landing(id(setup.bob), of_bob, 2);
    revert.work.draft = None;
    revert.work.undoes = undoing(Count::ONE);
    revert.who = Who::principal(CODEHUB);
    revert.made.how = How::Revert.into();
    revert.used.permissions = Permissions::Nobodys;
    let Ok(Outcome::Landed(landed)) = setup.record(attempt, &revert).await else {
        panic!("did not land");
    };
    assert_eq!(landed.work, revert.work);

    assert_eq!(
        setup.record(attempt, &revert).await,
        Ok(Outcome::Landed(landed.clone()))
    );
    assert_eq!(setup.grounds(attempt).await.landed, Some(landed));
    let mut other = revert;
    other.work.undoes = undoing(Count::new(2).unwrap());
    assert_eq!(
        setup.record(attempt, &other).await,
        Err(LedgerError::AttemptReused)
    );
    assert_eq!(setup.moves().await.len(), 2);
}

/// Only a revert codehub makes by itself says that nobody's permission was used.
pub async fn only_a_revert_of_codehubs_own_uses_nobodys_permission<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    setup.land(1, 1).await;
    let nobodys = Used {
        paths: BTreeSet::from([Text::from("src/a.txt")]),
        permissions: Permissions::Nobodys,
    };
    let attempt = Setup::<H>::attempt(CODEHUB, 1);
    let bob = id(setup.bob);
    let grounds = setup.grounds(Setup::<H>::attempt(bob, 2)).await;
    let of_bob = setup.landing(bob, grounds, 2);
    let mut revert = of_bob.clone();
    revert.work.draft = None;
    revert.who = Who::principal(CODEHUB);
    revert.made.how = How::Revert.into();
    revert.used = nobodys.clone();

    let mut by_bob = revert.clone();
    by_bob.who = Who::principal(bob);
    let mut no_revert = revert.clone();
    no_revert.made.how = How::Sealed.into();
    let mut granted = revert.clone();
    granted.used = of_bob.used.clone();
    let mut unasked = of_bob.clone();
    unasked.used.permissions = Permissions::Questions(BTreeSet::new());
    // As of a landing that changes no path.
    let mut unnamed = of_bob.clone();
    unnamed.used = of_bob.grounds.held.writing(bob, []).unwrap();
    for refused in [&by_bob, &no_revert, &granted, &unasked, &unnamed] {
        assert_eq!(
            setup.record(attempt, refused).await,
            Err(LedgerError::Nobodys)
        );
    }
    let body = Body::new([1; 32], nobodys.bytes());
    let movement = NewMove {
        used: Some(body.digest()),
        ..setup.moves().await[0].record.given.clone()
    };
    assert_eq!(
        setup
            .harness
            .ledger()
            .record_move(None, movement, vec![body])
            .await,
        Err(LedgerError::Nobodys)
    );
    assert_eq!(setup.moves().await.len(), 1);

    assert!(matches!(
        setup.record(attempt, &revert).await,
        Ok(Outcome::Landed(_))
    ));
    let moves = setup.moves().await;
    assert_eq!(moves[1].record.given.header.who, Who::principal(CODEHUB));
    assert_eq!(moves[1].record.given.judge, Some(Count::ONE));
}

/// What a principal holds is its role, its own grants of `write` and those of its teams, in this
/// repository alone, by the number of the newest change.
pub async fn the_grounds_say_what_the_principal_holds<H: Deployment>() {
    let setup = Setup::<H>::new().await;
    let bob = id(setup.bob);
    let (membership, by) = (setup.harness.membership(), setup.by());
    let attempt = Setup::<H>::attempt(bob, 1);
    let before = setup.grounds(attempt).await.held;
    assert!(!before.admin);
    let grant = |holder, prefix| body::Grant {
        holder,
        action: Text::from("write"),
        prefix: Text::from(prefix),
    };
    let own = grant(Holder::Principal(bob), "src");
    assert_eq!(before.grants, BTreeSet::from([own.clone()]));

    membership
        .add_team_member(&acme(), &crew(), setup.bob, &by)
        .await
        .unwrap();
    membership
        .add_team_grant(&acme(), &crew(), setup.grant("docs"), &by)
        .await
        .unwrap();
    let other = setup
        .harness
        .directory()
        .create_repository(&acme(), &"other".parse().unwrap())
        .await
        .unwrap();
    let elsewhere = Grant {
        repository: other,
        ..setup.grant("elsewhere")
    };
    let read = Grant {
        access: Access::Read,
        ..setup.grant("read")
    };
    for grant in [elsewhere, read] {
        membership
            .add_grant(&acme(), setup.bob, grant, &by)
            .await
            .unwrap();
    }
    let held = setup.grounds(attempt).await.held;
    let team = grant(Holder::Team(Text::from("crew")), "docs");
    assert_eq!(held.grants, BTreeSet::from([own, team]));
    assert_eq!(held.copy.get(), before.copy.get() + 4);

    let ada = setup.grounds(Setup::<H>::attempt(id(setup.ada), 1)).await;
    assert!(ada.held.admin);
}
