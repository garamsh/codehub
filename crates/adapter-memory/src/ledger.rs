use std::collections::BTreeMap;
use std::sync::Mutex;

use ledger::domain::body::{Body, named_exactly, says_whose};
use ledger::domain::digest::{BodyDigest, EditsDigest, RecordDigest};
use ledger::domain::field::{Count, Id, Text, Time};
use ledger::domain::landing::Landed;
use ledger::domain::record::{
    About, ChangeRecord, Commit, MoveRecord, NewChange, NewMove, NewRemoval, NewSession,
    NewStatement, NewTakeover, NewVersion, Recorded, RemovalRecord, Request, SessionRecord,
    StatementRecord, TakeoverRecord, VersionRecord, VersionRef,
};
use ledger::port::driven::ledger::{
    Attempt, BodyState, ChangeHistory, EditsRow, Ledger, LedgerError,
};

use crate::lock;

/// The ledger's records in memory, over a database whose timeline [`MemoryLedger::promote`]
/// raises as a promotion of a standby would.
pub struct MemoryLedger {
    pub(crate) state: Mutex<State>,
}

impl Default for MemoryLedger {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default)]
pub(crate) struct State {
    /// The database's timeline.
    pub(crate) timeline: u64,
    /// The term, and the timeline it was taken in.
    term: Option<(Count, u64)>,
    takeovers: Vec<Recorded<TakeoverRecord>>,
    pub(crate) last_change: u64,
    pub(crate) changes: BTreeMap<(Count, Count), Kept>,
    statements: BTreeMap<(Count, Id), Count>,
    sessions: BTreeMap<(Count, Id), Recorded<SessionRecord>>,
    pub(crate) refs: BTreeMap<(Count, Text), Pointer>,
    pub(crate) moves: BTreeMap<(Count, Text), Vec<Recorded<MoveRecord>>>,
    pub(crate) edits: BTreeMap<(Count, EditsDigest), EditsRow>,
    bodies: BTreeMap<(Count, BodyDigest), BodyState>,
    /// The request each attempt id was used for, none once the body of the statement it made is
    /// removed, and what each did, by kind.
    pub(crate) requests: BTreeMap<Attempt, Option<RecordDigest>>,
    done: Done,
    /// What each attempt that landed did.
    pub(crate) landed: BTreeMap<Attempt, Landed>,
}

/// What attempts did, by the kind of record each wrote.
#[derive(Default)]
struct Done {
    changes: BTreeMap<Attempt, Recorded<ChangeRecord>>,
    versions: BTreeMap<Attempt, Recorded<VersionRecord>>,
    statements: BTreeMap<Attempt, Recorded<StatementRecord>>,
    sessions: BTreeMap<Attempt, Recorded<SessionRecord>>,
    moves: BTreeMap<Attempt, Recorded<MoveRecord>>,
}

/// A change and what was added to it.
#[derive(Clone)]
pub(crate) struct Kept {
    pub(crate) change: Recorded<ChangeRecord>,
    pub(crate) generation: Count,
    pub(crate) versions: Vec<Recorded<VersionRecord>>,
    pub(crate) statements: Vec<Recorded<StatementRecord>>,
}

/// Where a ref points, at which position, after which move.
pub(crate) struct Pointer {
    pub(crate) position: Count,
    pub(crate) at: Option<Commit>,
    pub(crate) last: RecordDigest,
}

pub(crate) fn exhausted<T>(_: T) -> LedgerError {
    LedgerError::Exhausted
}

impl MemoryLedger {
    /// A ledger over an empty database on timeline 1.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                timeline: 1,
                ..State::default()
            }),
        }
    }

    /// Raises the database's timeline, as promoting a standby or recovering from an archive does.
    pub fn promote(&self) {
        lock(&self.state).timeline += 1;
    }
}

impl State {
    /// The term to write in: where the timeline is not the one the term was taken in, a takeover
    /// is recorded first and the term rises.
    pub(crate) fn term(&mut self, at: Time) -> Result<Count, LedgerError> {
        match self.term {
            None => {
                self.term = Some((Count::ONE, self.timeline));
                Ok(Count::ONE)
            }
            Some((term, timeline)) if timeline == self.timeline => Ok(term),
            Some(_) => self
                .take_over(NewTakeover::timeline(at))
                .map(|taken| taken.record.term),
        }
    }

    fn take_over(
        &mut self,
        takeover: NewTakeover,
    ) -> Result<Recorded<TakeoverRecord>, LedgerError> {
        let before = self.term.map_or(Count::ZERO, |(term, _)| term);
        let record = Recorded::new(TakeoverRecord {
            term: before.next().map_err(exhausted)?,
            before,
            given: takeover,
        });
        self.term = Some((record.record.term, self.timeline));
        self.takeovers.push(record.clone());
        Ok(record)
    }

    /// Remembers `request` under `attempt`, refusing an id used for another request.
    fn remember(&mut self, attempt: Option<Attempt>, request: RecordDigest) {
        if let Some(attempt) = attempt {
            self.requests.insert(attempt, Some(request));
        }
    }

    /// Whether an earlier attempt with the same id asked the same, or none where there is none.
    ///
    /// The same request makes a record of the same kind, so what it did is under that kind.
    fn repeat<R: Clone>(
        &self,
        attempt: Option<Attempt>,
        request: RecordDigest,
        done: impl FnOnce(&Done) -> &BTreeMap<Attempt, Recorded<R>>,
    ) -> Result<Option<Recorded<R>>, LedgerError> {
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        match self.requests.get(&attempt) {
            None => Ok(None),
            Some(Some(held)) if *held == request => Ok(done(&self.done).get(&attempt).cloned()),
            Some(_) => Err(LedgerError::AttemptReused),
        }
    }

    fn change_mut(&mut self, repository: Count, change: Count) -> Result<&mut Kept, LedgerError> {
        self.changes
            .get_mut(&(repository, change))
            .ok_or(LedgerError::NoSuchChange)
    }

    pub(crate) fn keep_bodies(&mut self, repository: Count, bodies: Vec<Body>) {
        for body in bodies {
            self.bodies
                .entry((repository, body.digest()))
                .or_insert(BodyState::Kept(body));
        }
    }
}

#[async_trait::async_trait]
impl Ledger for MemoryLedger {
    async fn open_change(
        &self,
        attempt: Option<Attempt>,
        change: NewChange,
    ) -> Result<Recorded<ChangeRecord>, LedgerError> {
        change.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(change.header.at)?;
        let request = change.request(&[]);
        if let Some(done) = state.repeat(attempt, request, |done| &done.changes)? {
            return Ok(done);
        }
        let number = Count::new(state.last_change + 1).map_err(exhausted)?;
        let repository = change.header.repository;
        let record = Recorded::new(ChangeRecord {
            term,
            change: number,
            given: change,
        });
        state.last_change = number.get();
        state.changes.insert(
            (repository, number),
            Kept {
                change: record.clone(),
                generation: Count::ZERO,
                versions: Vec::new(),
                statements: Vec::new(),
            },
        );
        state.remember(attempt, request);
        if let Some(attempt) = attempt {
            state.done.changes.insert(attempt, record.clone());
        }
        Ok(record)
    }

    async fn add_version(
        &self,
        attempt: Option<Attempt>,
        version: NewVersion,
    ) -> Result<Recorded<VersionRecord>, LedgerError> {
        version.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(version.header.at)?;
        let request = version.request(&[]);
        if let Some(done) = state.repeat(attempt, request, |done| &done.versions)? {
            return Ok(done);
        }
        let repository = version.header.repository;
        if let Some(from) = version.from {
            let found = state
                .changes
                .get(&(repository, from.change))
                .is_some_and(|kept| {
                    kept.versions
                        .iter()
                        .any(|kept| kept.record.reference() == from)
                });
            if !found {
                return Err(LedgerError::NoSuchVersion);
            }
        }
        let kept = state.change_mut(repository, version.change)?;
        let generation = kept.generation.next().map_err(exhausted)?;
        let number = Count::new(kept.versions.len() as u64 + 1).map_err(exhausted)?;
        let this = VersionRef {
            change: version.change,
            version: number,
        };
        let first = version.edits.map(|edits| {
            state
                .edits
                .get(&(repository, edits))
                .map_or(this, |row| row.first)
        });
        if let Some(edits) = version.edits {
            let row = state.edits.entry((repository, edits)).or_insert(EditsRow {
                first: this,
                count: Count::ZERO,
            });
            row.count = row.count.next().map_err(exhausted)?;
        }
        let record = Recorded::new(VersionRecord {
            term,
            generation,
            version: number,
            first,
            given: version,
        });
        let kept = state.change_mut(repository, this.change)?;
        kept.generation = generation;
        kept.versions.push(record.clone());
        state.remember(attempt, request);
        if let Some(attempt) = attempt {
            state.done.versions.insert(attempt, record.clone());
        }
        Ok(record)
    }

    async fn add_statement(
        &self,
        attempt: Option<Attempt>,
        statement: NewStatement,
        bodies: Vec<Body>,
    ) -> Result<Recorded<StatementRecord>, LedgerError> {
        statement.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(statement.header.at)?;
        if !named_exactly(&[statement.body, statement.used], &bodies) {
            return Err(LedgerError::Bodies);
        }
        if !says_whose(statement.used, &bodies) {
            return Err(LedgerError::Nobodys);
        }
        let request = statement.request(&bodies);
        if let Some(done) = state.repeat(attempt, request, |done| &done.statements)? {
            return Ok(done);
        }
        let repository = statement.header.repository;
        if state.statements.contains_key(&(repository, statement.id)) {
            return Err(LedgerError::Taken);
        }
        let in_change = |state: &State, id: &Id| {
            state.statements.get(&(repository, *id)) == Some(&statement.change)
        };
        match &statement.about {
            About::Version { version, commit } => {
                let found = state
                    .changes
                    .get(&(repository, statement.change))
                    .and_then(|kept| {
                        kept.versions
                            .iter()
                            .find(|kept| kept.record.version == *version)
                    })
                    .is_some_and(|kept| {
                        kept.record.given.name == commit.name
                            && kept.record.given.digest == commit.digest
                    });
                if !found {
                    return Err(LedgerError::NoSuchVersion);
                }
            }
            About::Change(change) => {
                if !state.changes.contains_key(&(repository, *change)) {
                    return Err(LedgerError::NoSuchChange);
                }
            }
            About::Statement(id) => {
                if !in_change(&state, id) {
                    return Err(LedgerError::NoSuchStatement);
                }
            }
        }
        if let Some(replaced) = &statement.replaces
            && !in_change(&state, replaced)
        {
            return Err(LedgerError::NoSuchStatement);
        }
        let kept = state.change_mut(repository, statement.change)?;
        let generation = kept.generation.next().map_err(exhausted)?;
        let (id, change) = (statement.id, statement.change);
        let record = Recorded::new(StatementRecord {
            term,
            generation,
            given: statement,
        });
        kept.generation = generation;
        kept.statements.push(record.clone());
        state.statements.insert((repository, id), change);
        state.keep_bodies(repository, bodies);
        state.remember(attempt, request);
        if let Some(attempt) = attempt {
            state.done.statements.insert(attempt, record.clone());
        }
        Ok(record)
    }

    async fn record_session(
        &self,
        attempt: Option<Attempt>,
        session: NewSession,
    ) -> Result<Recorded<SessionRecord>, LedgerError> {
        session.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(session.header.at)?;
        let request = session.request(&[]);
        if let Some(done) = state.repeat(attempt, request, |done| &done.sessions)? {
            return Ok(done);
        }
        let key = (session.header.repository, session.id);
        if state.sessions.contains_key(&key) {
            return Err(LedgerError::Taken);
        }
        let record = Recorded::new(SessionRecord {
            term,
            given: session,
        });
        state.sessions.insert(key, record.clone());
        state.remember(attempt, request);
        if let Some(attempt) = attempt {
            state.done.sessions.insert(attempt, record.clone());
        }
        Ok(record)
    }

    async fn record_move(
        &self,
        attempt: Option<Attempt>,
        movement: NewMove,
        bodies: Vec<Body>,
    ) -> Result<Recorded<MoveRecord>, LedgerError> {
        movement.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(movement.header.at)?;
        if !named_exactly(&[movement.used], &bodies) {
            return Err(LedgerError::Bodies);
        }
        if !says_whose(movement.used, &bodies) {
            return Err(LedgerError::Nobodys);
        }
        let request = movement.request(&bodies);
        if let Some(done) = state.repeat(attempt, request, |done| &done.moves)? {
            return Ok(done);
        }
        let key = (movement.header.repository, movement.reference.clone());
        let (position, previous) = match state.refs.get(&key) {
            Some(pointer) if pointer.at == movement.before => (
                pointer.position.next().map_err(exhausted)?,
                Some(pointer.last),
            ),
            None if movement.before.is_none() => (Count::ONE, None),
            pointer => {
                return Err(LedgerError::Moved {
                    current: pointer.and_then(|pointer| pointer.at),
                });
            }
        };
        let repository = movement.header.repository;
        let record = Recorded::new(MoveRecord {
            term,
            position,
            previous,
            given: movement,
        });
        state.refs.insert(
            key.clone(),
            Pointer {
                position,
                at: record.record.given.after,
                last: record.digest,
            },
        );
        state.moves.entry(key).or_default().push(record.clone());
        state.keep_bodies(repository, bodies);
        state.remember(attempt, request);
        if let Some(attempt) = attempt {
            state.done.moves.insert(attempt, record.clone());
        }
        Ok(record)
    }

    async fn remove_body(
        &self,
        removal: NewRemoval,
    ) -> Result<Recorded<RemovalRecord>, LedgerError> {
        removal.spelled()?;
        let mut state = lock(&self.state);
        let term = state.term(removal.header.at)?;
        let key = (removal.header.repository, removal.of);
        if !matches!(state.bodies.get(&key), Some(BodyState::Kept(_))) {
            return Err(LedgerError::NoSuchBody);
        }
        let record = Recorded::new(RemovalRecord {
            term,
            given: removal,
        });
        state
            .bodies
            .insert(key, BodyState::Removed(Box::new(record.clone())));
        // The request of a statement holds its body by its bytes, so it goes with them.
        let State { requests, done, .. } = &mut *state;
        for (attempt, made) in &done.statements {
            let given = &made.record.given;
            if given.header.repository == key.0 && given.body == Some(key.1) {
                requests.insert(*attempt, None);
            }
        }
        Ok(record)
    }

    async fn raise_term(
        &self,
        takeover: NewTakeover,
    ) -> Result<Recorded<TakeoverRecord>, LedgerError> {
        takeover.spelled()?;
        let mut state = lock(&self.state);
        state.term(takeover.at)?;
        state.take_over(takeover)
    }

    async fn change(
        &self,
        repository: Count,
        change: Count,
    ) -> Result<Option<ChangeHistory>, LedgerError> {
        Ok(lock(&self.state)
            .changes
            .get(&(repository, change))
            .cloned()
            .map(|kept| ChangeHistory {
                change: kept.change,
                versions: kept.versions,
                statements: kept.statements,
            }))
    }

    async fn moves(
        &self,
        repository: Count,
        reference: &Text,
        after: Count,
    ) -> Result<Vec<Recorded<MoveRecord>>, LedgerError> {
        Ok(lock(&self.state)
            .moves
            .get(&(repository, reference.clone()))
            .into_iter()
            .flatten()
            .filter(|kept| kept.record.position > after)
            .cloned()
            .collect())
    }

    async fn move_at(
        &self,
        repository: Count,
        reference: &Text,
        position: Count,
    ) -> Result<Option<Recorded<MoveRecord>>, LedgerError> {
        Ok(lock(&self.state)
            .moves
            .get(&(repository, reference.clone()))
            .into_iter()
            .flatten()
            .find(|kept| kept.record.position == position)
            .cloned())
    }

    async fn session(
        &self,
        repository: Count,
        id: Id,
    ) -> Result<Option<Recorded<SessionRecord>>, LedgerError> {
        Ok(lock(&self.state).sessions.get(&(repository, id)).cloned())
    }

    async fn body(
        &self,
        repository: Count,
        digest: BodyDigest,
    ) -> Result<Option<BodyState>, LedgerError> {
        Ok(lock(&self.state).bodies.get(&(repository, digest)).cloned())
    }

    async fn edits(
        &self,
        repository: Count,
        edits: EditsDigest,
    ) -> Result<Option<EditsRow>, LedgerError> {
        Ok(lock(&self.state).edits.get(&(repository, edits)).copied())
    }

    async fn takeovers(&self) -> Result<Vec<Recorded<TakeoverRecord>>, LedgerError> {
        Ok(lock(&self.state).takeovers.clone())
    }
}
