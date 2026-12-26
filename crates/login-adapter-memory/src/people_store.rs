//! The people's state in a mutex, forgotten with the process; it answers the provider's
//! [`Suspensions`] too.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use login::domain::people::attempt::{AttemptKey, AttemptLimit};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::Person;
use login::domain::people::session::{Session, SessionStart};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::{PeopleStore, PeopleStoreError};
use login::port::driven::provider::suspensions::{Suspensions, SuspensionsError};

/// A [`PeopleStore`] in memory, which serves [`Suspensions`] from the people it keeps.
#[derive(Debug, Default)]
pub struct MemoryPeopleStore {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    people: HashMap<Subject, Person>,
    invitations: Vec<Invitation>,
    codes: HashMap<SecretHash, Subject>,
    sessions: HashMap<SecretHash, Session>,
    /// When each attempt counted under a key was admitted, and when it stops being counted.
    attempts: HashMap<AttemptKey, Vec<Attempt>>,
}

/// An attempt as it is counted.
#[derive(Clone, Copy, Debug)]
struct Attempt {
    admitted_at: i64,
    expires_at: i64,
}

impl MemoryPeopleStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps `person` directly, as a test's first admin, whom no invitation made.
    pub fn put_person(&self, person: Person) {
        self.state().people.insert(person.subject, person);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Whether the person named `subject` is kept and not suspended.
    fn in_good_standing(&self, subject: &Subject) -> bool {
        self.people
            .get(subject)
            .is_some_and(|person| !person.suspended)
    }

    /// Keeps `session` for `subject`, and forgets the sessions that ended by `now`.
    fn start_session(&mut self, subject: Subject, session: &SessionStart, now: i64) {
        self.sessions.retain(|_, kept| kept.expires_at > now);
        self.sessions.insert(
            session.token,
            Session {
                token: session.token,
                subject,
                expires_at: session.expires_at,
            },
        );
    }

    /// Admits one more attempt counted under `key` at `now` unless `limit` is reached; whether it
    /// was admitted.
    fn admit_attempt(&mut self, key: &AttemptKey, limit: AttemptLimit, now: i64) -> bool {
        // Every key's expired attempts go, so keys tried once each do not pile up.
        self.attempts.retain(|_, attempts| {
            attempts.retain(|attempt| attempt.expires_at > now);
            !attempts.is_empty()
        });
        let attempts = self.attempts.entry(key.clone()).or_default();
        if attempts.len() >= usize::try_from(limit.max).unwrap_or(usize::MAX) {
            return false;
        }
        attempts.push(Attempt {
            admitted_at: now,
            expires_at: now + i64::from(limit.window),
        });
        true
    }

    /// Withdraws one attempt counted under `key` and admitted at `admitted_at`.
    fn withdraw_attempt(&mut self, key: &AttemptKey, admitted_at: i64) {
        if let Some(attempts) = self.attempts.get_mut(key)
            && let Some(index) = attempts
                .iter()
                .position(|attempt| attempt.admitted_at == admitted_at)
        {
            attempts.remove(index);
        }
    }
}

#[async_trait::async_trait]
impl PeopleStore for MemoryPeopleStore {
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError> {
        Ok(self.state().people.get(subject).cloned())
    }

    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        let mut state = self.state();
        state.invitations.retain(|kept| kept.expires_at > now);
        if invitation
            .invited_by
            .is_some_and(|inviter| !state.in_good_standing(&inviter))
        {
            return Ok(false);
        }
        state.invitations.push(invitation.clone());
        Ok(true)
    }

    async fn accept_invitation(
        &self,
        token: &SecretHash,
        subject: &Subject,
        codes: &[SecretHash],
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Person>, PeopleStoreError> {
        let mut state = self.state();
        let Some(index) = state
            .invitations
            .iter()
            .position(|kept| kept.token == *token && kept.expires_at > now)
        else {
            return Ok(None);
        };
        let invitation = state.invitations.remove(index);
        let person = Person {
            subject: *subject,
            name: invitation.name,
            admin: invitation.admin,
            suspended: false,
            created_at: now,
        };
        state.people.insert(*subject, person.clone());
        for code in codes {
            state.codes.insert(*code, *subject);
        }
        state.start_session(*subject, session, now);
        Ok(Some(person))
    }

    async fn redeem_recovery_code(
        &self,
        code: &SecretHash,
        session: &SessionStart,
        attempt: &AttemptKey,
        now: i64,
    ) -> Result<Option<Subject>, PeopleStoreError> {
        let mut state = self.state();
        let Some(subject) = state
            .codes
            .get(code)
            .copied()
            .filter(|subject| state.in_good_standing(subject))
        else {
            return Ok(None);
        };
        state.codes.remove(code);
        state.start_session(subject, session, now);
        state.withdraw_attempt(attempt, now);
        Ok(Some(subject))
    }

    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError> {
        let mut state = self.state();
        state.codes.retain(|_, holder| holder != subject);
        for code in codes {
            state.codes.insert(*code, *subject);
        }
        Ok(())
    }

    async fn session(
        &self,
        token: &SecretHash,
        now: i64,
    ) -> Result<Option<(Session, Person)>, PeopleStoreError> {
        let state = self.state();
        Ok(state
            .sessions
            .get(token)
            .filter(|session| session.expires_at > now)
            .and_then(|session| {
                state
                    .people
                    .get(&session.subject)
                    .filter(|person| !person.suspended)
                    .map(|person| (*session, person.clone()))
            }))
    }

    async fn end_session(&self, token: &SecretHash) -> Result<(), PeopleStoreError> {
        self.state().sessions.remove(token);
        Ok(())
    }

    async fn suspend(&self, subject: &Subject) -> Result<bool, PeopleStoreError> {
        let mut state = self.state();
        let Some(person) = state.people.get_mut(subject) else {
            return Ok(false);
        };
        person.suspended = true;
        state
            .sessions
            .retain(|_, session| session.subject != *subject);
        state
            .invitations
            .retain(|invitation| invitation.invited_by != Some(*subject));
        Ok(true)
    }

    async fn unsuspend(&self, subject: &Subject) -> Result<bool, PeopleStoreError> {
        Ok(self
            .state()
            .people
            .get_mut(subject)
            .map(|person| person.suspended = false)
            .is_some())
    }

    async fn admit_attempt(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        Ok(self.state().admit_attempt(key, limit, now))
    }

    async fn withdraw_attempt(
        &self,
        key: &AttemptKey,
        admitted_at: i64,
    ) -> Result<(), PeopleStoreError> {
        self.state().withdraw_attempt(key, admitted_at);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Suspensions for MemoryPeopleStore {
    async fn suspended(&self, subject: &Subject) -> Result<bool, SuspensionsError> {
        Ok(self
            .state()
            .people
            .get(subject)
            .is_some_and(|person| person.suspended))
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use login::domain::people::attempt::{AttemptKey, AttemptLimit, RecoverySource};

    use super::State;

    fn recovery(address: [u8; 4]) -> AttemptKey {
        AttemptKey::recovery(RecoverySource::from(IpAddr::from(address)))
    }

    #[test]
    fn admitting_forgets_the_expired_attempts_of_every_key() {
        let mut state = State::default();
        let limit = AttemptLimit { max: 5, window: 60 };
        assert!(state.admit_attempt(&recovery([10, 0, 0, 1]), limit, 0));
        assert!(state.admit_attempt(&recovery([10, 0, 0, 2]), limit, 30));

        assert!(state.admit_attempt(&recovery([10, 0, 0, 3]), limit, 60));
        assert!(!state.attempts.contains_key(&recovery([10, 0, 0, 1])));
        // The control: an attempt still within its window stays counted.
        assert!(state.attempts.contains_key(&recovery([10, 0, 0, 2])));
    }
}
