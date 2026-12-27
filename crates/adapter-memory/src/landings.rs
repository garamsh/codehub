use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::principal::PrincipalId;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::{Component, Prefix};
use app::port::driven::ledger::changeset_log::Ref;
use app::port::driven::organisation::membership::{Access, Role};
use ledger::domain::body::{Grant, Holder, Permissions};
use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, Text, Time};
use ledger::domain::landing::{Grounds, Held, Landed, Landing, LastMove, MAIN, Records, Term};
use ledger::domain::record::VersionRef;
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, EditsRow, LedgerError};

use crate::changeset_log::MemoryChangesetLog;
use crate::ledger::{Kept, MemoryLedger, Pointer, State, exhausted};
use crate::lock;
use crate::membership::{Members, MemoryMembership};
use crate::repository_directory::{Directory, MemoryRepositoryDirectory};

/// Landings over the ledger, the log whose `main` they move, and the memberships and the
/// directory whose permissions they are judged on. No permission is waited for: a landing sees
/// those there when it is recorded.
pub struct MemoryLandings {
    ledger: Arc<MemoryLedger>,
    log: Arc<MemoryChangesetLog>,
    members: Arc<Mutex<Members>>,
    directory: Arc<Mutex<Directory>>,
}

fn backend(error: impl std::fmt::Display) -> LedgerError {
    LedgerError::Backend(error.to_string())
}

fn now() -> Result<Time, LedgerError> {
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(backend)?
        .as_micros();
    Time::from_unix_micros(i64::try_from(micros).map_err(backend)?).map_err(backend)
}

/// The address of a commit the store of today holds.
fn address(name: CommitName) -> Result<Address, LedgerError> {
    match name {
        CommitName::Stored(digest) => Ok(Address::from_digest(digest)),
        CommitName::Sha1(_) | CommitName::Sha256(_) => {
            Err(backend("the store of today names no commit as Git does"))
        }
    }
}

/// The path `prefix` covers, empty for the whole repository.
fn prefix(prefix: &Prefix) -> Text {
    let components: Vec<&[u8]> = prefix
        .components()
        .iter()
        .map(Component::as_bytes)
        .collect();
    Text::new(components.join(&b'/'))
}

const fn repository(count: Count) -> RepositoryId {
    RepositoryId::new(count.get())
}

impl MemoryLandings {
    /// Landings recorded in `ledger` that move `log`'s `main`, for the members of `membership`
    /// and the repositories of `directory`.
    #[must_use]
    pub fn new(
        ledger: Arc<MemoryLedger>,
        log: Arc<MemoryChangesetLog>,
        membership: &MemoryMembership,
        directory: &MemoryRepositoryDirectory,
    ) -> Self {
        Self {
            ledger,
            log,
            members: Arc::clone(&membership.state),
            directory: Arc::clone(&directory.directory),
        }
    }

    /// What `asked`'s principal holds.
    fn held(&self, attempt: Attempt, of: Count, organisation: &Text) -> Result<Held, LedgerError> {
        let principal: PrincipalId = attempt.principal.to_string().parse().map_err(backend)?;
        let organisation: OrganisationName = std::str::from_utf8(organisation.as_bytes())
            .map_err(backend)?
            .parse()
            .map_err(backend)?;
        let members = lock(&self.members);
        let number = members.numbers.get(&organisation).copied().unwrap_or(0);
        let member = members.members.get(&(organisation.clone(), principal));
        let own = member.into_iter().flat_map(|member| {
            let holder = Holder::Principal(attempt.principal);
            member
                .grants
                .iter()
                .map(move |grant| (holder.clone(), grant))
        });
        let teams = members
            .teams
            .iter()
            .filter(|((at, _), team)| *at == organisation && team.members.contains(&principal))
            .flat_map(|((_, name), team)| {
                let holder = Holder::Team(Text::from(name.as_str()));
                team.grants.iter().map(move |grant| (holder.clone(), grant))
            });
        let grants = own
            .chain(teams)
            .filter(|(_, grant)| {
                grant.repository == repository(of) && grant.access == Access::Write
            })
            .map(|(holder, grant)| Grant {
                holder,
                action: Text::from("write"),
                prefix: prefix(&grant.prefix),
            })
            .collect();
        Ok(Held {
            copy: Count::new(number).map_err(exhausted)?,
            admin: member.is_some_and(|member| member.role == Role::Admin),
            grants,
        })
    }

    /// Whether the repository is there, neither deleted nor hidden.
    fn is_there(&self, of: Count, organisation: &Text) -> bool {
        let directory = lock(&self.directory);
        let of = repository(of);
        directory.place_of(of).is_some_and(|(at, _)| {
            at.as_str().as_bytes() == organisation.as_bytes()
                && !directory.deleted_organisations.contains_key(&at)
                && !directory.deleted_repositories.contains_key(&of)
                && !directory.hidden.contains(&of)
        })
    }

    /// Whether what `landing` used is still held.
    fn permits(&self, landing: &Landing) -> Result<bool, LedgerError> {
        if !self.is_there(landing.work.repository, &landing.organisation) {
            return Ok(false);
        }
        if let Some(until) = landing.answers_until
            && now()? >= until
        {
            return Ok(false);
        }
        let Permissions::Grants { grants, .. } = &landing.used.permissions else {
            return Ok(true);
        };
        let principal = landing.who.principal;
        let attempt = Attempt {
            principal,
            id: principal,
        };
        let held = self.held(attempt, landing.work.repository, &landing.organisation)?;
        let role = Grant::admin(principal);
        Ok(grants.iter().all(|grant| {
            if *grant == role {
                held.admin
            } else {
                held.grants.contains(grant)
            }
        }))
    }
}

fn key(repository: Count, reference: &str) -> (Count, Text) {
    (repository, Text::from(reference))
}

/// The term and its timeline, taken first where the timeline is another.
fn term(state: &mut State, now: Time) -> Result<Term, LedgerError> {
    Ok(Term {
        term: state.term(now)?,
        timeline: Count::new(state.timeline).map_err(exhausted)?,
    })
}

/// Writes the records and points the ledger's `main` at the landed commit.
fn write(state: &mut State, landing: &Landing, records: Records) -> Result<(), LedgerError> {
    let of = landing.work.repository;
    let Records {
        unrecorded,
        change,
        version,
        movement,
        used,
    } = records;
    if let (Some(edits), Some(first)) = (landing.edits, version.record.first) {
        let row = state.edits.entry((of, edits)).or_insert(EditsRow {
            first,
            count: Count::ZERO,
        });
        row.count = row.count.next().map_err(exhausted)?;
    }
    state.changes.insert(
        (of, change.record.change),
        Kept {
            change,
            generation: version.record.generation,
            versions: vec![version],
            statements: Vec::new(),
        },
    );
    state.refs.insert(
        key(of, MAIN),
        Pointer {
            position: movement.record.position,
            at: Some(landing.after),
            last: movement.digest,
        },
    );
    state
        .moves
        .entry(key(of, MAIN))
        .or_default()
        .extend(unrecorded.into_iter().chain([movement]));
    state.keep_bodies(of, vec![used]);
    Ok(())
}

#[async_trait::async_trait]
impl Landings for MemoryLandings {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        let mut state = lock(&self.ledger.state);
        let now = now()?;
        let landed = state.landed.get(&asked.attempt).cloned();
        if state.requests.contains_key(&asked.attempt)
            && landed
                .as_ref()
                .is_none_or(|landed| landed.work.repository != asked.repository)
        {
            return Err(LedgerError::AttemptReused);
        }
        let term = term(&mut state, now)?;
        state.last_change += 1;
        let at = |state: &State, reference| {
            state
                .refs
                .get(&key(asked.repository, reference))
                .map(|pointer| LastMove {
                    position: pointer.position,
                    after: pointer.at,
                    digest: pointer.last,
                })
        };
        Ok(Grounds {
            landed,
            term,
            now,
            main: self
                .log
                .at(repository(asked.repository), Ref::Main)
                .map(|address| CommitName::Stored(*address.digest())),
            last: at(&state, MAIN),
            rules: at(&state, "rules").map(|rules| rules.position),
            change: Count::new(state.last_change).map_err(exhausted)?,
            held: self.held(asked.attempt, asked.repository, &asked.organisation)?,
        })
    }

    async fn land(&self, attempt: Attempt, landing: &Landing) -> Result<Outcome, LedgerError> {
        landing.who.spelled()?;
        landing.made.how.known()?;
        if !landing.names_permissions() {
            return Err(LedgerError::Nobodys);
        }
        let of = landing.work.repository;
        let expected = landing.before.map(|at| address(at.name)).transpose()?;
        let target = address(landing.after.name)?;
        let mut state = lock(&self.ledger.state);
        if let Some(landed) = state.landed.get(&attempt) {
            return if landed.work.is_same_landing(&landing.work) {
                Ok(Outcome::Landed(landed.clone()))
            } else {
                Err(LedgerError::AttemptReused)
            };
        }
        if state.requests.contains_key(&attempt) {
            return Err(LedgerError::AttemptReused);
        }
        let grounds = &landing.grounds;
        if term(&mut state, grounds.now)? != grounds.term {
            return Ok(Outcome::Changed(Changed::Term));
        }
        let rules = state.refs.get(&key(of, "rules"));
        if rules.map(|pointer| pointer.position) != grounds.rules {
            return Ok(Outcome::Changed(Changed::Rules));
        }
        if !self.permits(landing)? {
            return Ok(Outcome::Changed(Changed::Permissions));
        }
        let last = state.refs.get(&key(of, MAIN)).map(|pointer| pointer.last);
        let main = self.log.at(repository(of), Ref::Main);
        if main != expected || last != grounds.last.map(|last| last.digest) {
            return Ok(Outcome::Moved(
                main.map(|address| CommitName::Stored(*address.digest())),
            ));
        }
        if now()? >= landing.held_until {
            return Ok(Outcome::Expired);
        }
        let first = landing
            .edits
            .and_then(|edits| state.edits.get(&(of, edits)))
            .map(|row| row.first);
        let records = landing.records(first).map_err(exhausted)?;
        let landed = Landed {
            work: landing.work.clone(),
            name: landing.after.name,
            position: records.movement.record.position,
            arrived: VersionRef {
                change: records.change.record.change,
                version: records.version.record.version,
            },
        };
        if let Err(current) = self.log.swap(repository(of), Ref::Main, expected, target) {
            return Ok(Outcome::Moved(
                current.map(|address| CommitName::Stored(*address.digest())),
            ));
        }
        write(&mut state, landing, records)?;
        state.requests.insert(attempt, Some(landing.work.request()));
        state.landed.insert(attempt, landed.clone());
        Ok(Outcome::Landed(landed))
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        let state = lock(&self.ledger.state);
        let moves = state.moves.get(&key(repository, MAIN));
        Ok(moves
            .into_iter()
            .flatten()
            .rev()
            .map(|movement| &movement.record)
            .find(|record| {
                let to = record.given.after.map(|at| at.name);
                to.as_ref() == Some(commit) && !record.given.arrived.is_empty()
            })
            .map(|record| record.position))
    }
}
