//! The people's use cases, all served by [`Accounts`].

use std::sync::Arc;

use crate::domain::people::attempt::{AttemptKey, AttemptLimit, RequestSource};
use crate::domain::people::invitation::Invitation;
use crate::domain::people::person::{Person, PersonName};
use crate::domain::people::recovery_code::{RECOVERY_CODES, RecoveryCode, hash_presented};
use crate::domain::people::session::SessionStart;
use crate::domain::provider::device::{Decision, DeviceRequest};
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::{Secret, SecretHash};
use crate::port::driven::people::people_store::{PeopleStore, PeopleStoreError, StandingChange};
use crate::port::driving::people::accounts::{Accepted, People, PeopleError, SignedIn};
use crate::port::driving::provider::device_flow::{DeviceDecisionError, DeviceFlow};
use crate::use_case::provider::{random, unix_millis};

/// How long what the people use cases hand out stays valid, and the limits on attempts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PeopleSettings {
    /// How long an invitation may be accepted, in seconds.
    pub invitation_lifetime: u32,
    /// How long a session lasts, in seconds.
    pub session_lifetime: u32,
    /// The attempts at a recovery code one source may make.
    pub recovery_attempts: AttemptLimit,
    /// The attempts at a user code one person may make.
    pub user_code_attempts: AttemptLimit,
}

impl Default for PeopleSettings {
    /// A week for an invitation and 12 hours for a session; five recovery codes per source in 15
    /// minutes, and five user codes per person in 10 minutes, a device code's lifetime.
    fn default() -> Self {
        Self {
            invitation_lifetime: 7 * 24 * 3_600,
            session_lifetime: 12 * 3_600,
            recovery_attempts: AttemptLimit {
                max: 5,
                window: 15 * 60,
            },
            user_code_attempts: AttemptLimit {
                max: 5,
                window: 10 * 60,
            },
        }
    }
}

/// The people's use cases: [`People`] over a [`PeopleStore`], deciding device authorizations
/// through the provider's [`DeviceFlow`].
pub struct Accounts {
    store: Arc<dyn PeopleStore>,
    devices: Arc<dyn DeviceFlow>,
    settings: PeopleSettings,
}

impl Accounts {
    /// The use cases keeping their state in `store` and deciding through `devices`, as `settings`
    /// say.
    #[must_use]
    pub fn new(
        store: Arc<dyn PeopleStore>,
        devices: Arc<dyn DeviceFlow>,
        settings: PeopleSettings,
    ) -> Self {
        Self {
            store,
            devices,
            settings,
        }
    }

    /// The person `session` signs in, or [`PeopleError::NotSignedIn`].
    async fn person_of(&self, session: &str, now: i64) -> Result<Person, PeopleError> {
        self.signed_in(session, now)
            .await?
            .map(|signed_in| signed_in.person)
            .ok_or(PeopleError::NotSignedIn)
    }

    /// The admin `session` signs in, or [`PeopleError::NotSignedIn`] or [`PeopleError::NotAdmin`].
    async fn admin_of(&self, session: &str, now: i64) -> Result<Person, PeopleError> {
        let person = self.person_of(session, now).await?;
        if person.admin {
            Ok(person)
        } else {
            Err(PeopleError::NotAdmin)
        }
    }

    /// A new session's token and what the store keeps of it.
    fn new_session(&self, now: i64) -> Result<(Secret, SessionStart), PeopleError> {
        let token = Secret::from_random(random().ok_or(PeopleError::Entropy)?);
        let start = SessionStart {
            token: token.hash(),
            authenticated_at: now,
            expires_at: now + i64::from(self.settings.session_lifetime),
            passkey: None,
            signed_in_for: None,
        };
        Ok((token, start))
    }

    /// Admits an attempt under `key`, or [`PeopleError::TooManyAttempts`].
    async fn admit(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<(), PeopleError> {
        if self
            .store
            .admit_attempt(key, limit, now)
            .await
            .map_err(PeopleError::Store)?
        {
            Ok(())
        } else {
            Err(PeopleError::TooManyAttempts)
        }
    }
}

/// How long the first admin's invitation may be accepted, in seconds: whoever ran the command
/// opens it right away.
const FIRST_ADMIN_INVITATION_LIFETIME: u32 = 3_600;

/// Invites an admin called `name` on the operator's behalf, whom no session names, and keeps the
/// invitation in `store`: its token, handed out once, valid for an hour from `now`. Whether there
/// is an admin already does not matter, since an operator who lost every admin's sign-in needs it
/// too (issue #618).
///
/// # Errors
///
/// [`PeopleError::InvalidName`], [`PeopleError::Entropy`] or [`PeopleError::Store`].
pub async fn invite_admin_as_operator(
    store: &dyn PeopleStore,
    name: &str,
    now: i64,
) -> Result<Secret, PeopleError> {
    let name: PersonName = name.parse().map_err(PeopleError::InvalidName)?;
    let token = Secret::from_random(random().ok_or(PeopleError::Entropy)?);
    let invitation = Invitation {
        token: token.hash(),
        name,
        admin: true,
        invited_by: None,
        expires_at: now + i64::from(FIRST_ADMIN_INVITATION_LIFETIME),
    };
    // An invitation no person made is refused for no inviter's standing.
    if store
        .put_invitation(&invitation, now)
        .await
        .map_err(PeopleError::Store)?
    {
        Ok(token)
    } else {
        Err(PeopleError::NotSignedIn)
    }
}

/// A suspension, or its end, the store made, or why not. An admin suspended or no longer an
/// admin since their session was read changes nothing.
fn standing_changed(change: StandingChange) -> Result<(), PeopleError> {
    match change {
        StandingChange::Made => Ok(()),
        StandingChange::ActorNotInGoodStanding => Err(PeopleError::NotSignedIn),
        StandingChange::ActorNotAdmin => Err(PeopleError::NotAdmin),
        StandingChange::UnknownPerson => Err(PeopleError::UnknownPerson),
    }
}

/// [`RECOVERY_CODES`] new recovery codes and their hashes.
fn new_recovery_codes() -> Result<(Vec<RecoveryCode>, Vec<SecretHash>), PeopleError> {
    let codes = (0..RECOVERY_CODES)
        .map(|_| random().map(RecoveryCode::from_random))
        .collect::<Option<Vec<_>>>()
        .ok_or(PeopleError::Entropy)?;
    let hashes = codes.iter().map(RecoveryCode::hash).collect();
    Ok((codes, hashes))
}

#[async_trait::async_trait]
impl People for Accounts {
    async fn invite(
        &self,
        session: &str,
        name: &str,
        admin: bool,
        now: i64,
    ) -> Result<Secret, PeopleError> {
        let inviter = self.admin_of(session, now).await?;
        let name: PersonName = name.parse().map_err(PeopleError::InvalidName)?;
        let token = Secret::from_random(random().ok_or(PeopleError::Entropy)?);
        let invitation = Invitation {
            token: token.hash(),
            name,
            admin,
            invited_by: Some(inviter.subject),
            expires_at: now + i64::from(self.settings.invitation_lifetime),
        };
        // An inviter suspended since their session was read keeps no invitation.
        if self
            .store
            .put_invitation(&invitation, now)
            .await
            .map_err(PeopleError::Store)?
        {
            Ok(token)
        } else {
            Err(PeopleError::NotSignedIn)
        }
    }

    async fn accept(&self, token: &str, now: i64) -> Result<Accepted, PeopleError> {
        let subject = Subject::new_v7(unix_millis(now), random().ok_or(PeopleError::Entropy)?);
        let (recovery_codes, hashes) = new_recovery_codes()?;
        let (session, start) = self.new_session(now)?;
        let person = self
            .store
            .accept_invitation(&SecretHash::of(token), &subject, &hashes, &start, now)
            .await
            .map_err(PeopleError::Store)?
            .ok_or(PeopleError::UnknownInvitation)?;
        Ok(Accepted {
            person,
            session,
            recovery_codes,
        })
    }

    async fn recover(
        &self,
        code: &str,
        source: RequestSource,
        request: Option<&str>,
        now: i64,
    ) -> Result<Secret, PeopleError> {
        let key = AttemptKey::recovery(source);
        self.admit(&key, self.settings.recovery_attempts, now)
            .await?;
        let (session, start) = self.new_session(now)?;
        let start = SessionStart {
            signed_in_for: request.map(SecretHash::of),
            ..start
        };
        // The attempt is withdrawn in the step that uses the code, so the code is not used up by a
        // sign-in whose session is not answered.
        let redeemed = self
            .store
            .redeem_recovery_code(&hash_presented(code), &start, &key, now)
            .await
            .map_err(PeopleError::Store)?;
        if redeemed.is_none() {
            return Err(PeopleError::UnknownCode);
        }
        Ok(session)
    }

    async fn replace_recovery_codes(
        &self,
        session: &str,
        now: i64,
    ) -> Result<Vec<RecoveryCode>, PeopleError> {
        let (session, person) = self
            .store
            .session(&SecretHash::of(session), now)
            .await
            .map_err(PeopleError::Store)?
            .ok_or(PeopleError::NotSignedIn)?;
        if !session.is_recent(now) {
            return Err(PeopleError::NotRecent);
        }
        let (codes, hashes) = new_recovery_codes()?;
        self.store
            .replace_recovery_codes(&person.subject, &hashes)
            .await
            .map_err(PeopleError::Store)?;
        Ok(codes)
    }

    async fn signed_in(&self, session: &str, now: i64) -> Result<Option<SignedIn>, PeopleError> {
        let kept = self
            .store
            .session(&SecretHash::of(session), now)
            .await
            .map_err(PeopleError::Store)?;
        Ok(kept.map(|(session, person)| SignedIn { person, session }))
    }

    async fn sign_out(&self, session: &str) -> Result<(), PeopleError> {
        self.store
            .end_session(&SecretHash::of(session))
            .await
            .map_err(PeopleError::Store)
    }

    async fn device_request(
        &self,
        session: &str,
        user_code: &str,
        now: i64,
    ) -> Result<DeviceRequest, PeopleError> {
        let person = self.person_of(session, now).await?;
        let key = AttemptKey::user_code(&person.subject);
        self.admit(&key, self.settings.user_code_attempts, now)
            .await?;
        match self.devices.pending(user_code, now).await {
            Ok(request) => {
                // As for a decision: a withdrawal that fails leaves the limit one tighter.
                drop(self.store.withdraw_attempt(&key, now).await);
                Ok(request)
            }
            Err(DeviceDecisionError::UnknownCode) => Err(PeopleError::UnknownCode),
            Err(DeviceDecisionError::Store(error)) => Err(PeopleError::Store(
                PeopleStoreError::Unavailable(error.to_string()),
            )),
        }
    }

    async fn decide_device(
        &self,
        session: &str,
        user_code: &str,
        approve: bool,
        now: i64,
    ) -> Result<(), PeopleError> {
        let person = self.person_of(session, now).await?;
        let key = AttemptKey::user_code(&person.subject);
        self.admit(&key, self.settings.user_code_attempts, now)
            .await?;
        let decision = if approve {
            Decision::Approve(person.subject)
        } else {
            Decision::Deny
        };
        match self.devices.decide(user_code, decision, now).await {
            Ok(()) => {
                // The decision is recorded, so it is answered as made, as a recovery that used its
                // code answers its session. A withdrawal that fails leaves the attempt counted
                // until its window passes: the person's limit is one tighter, never looser.
                drop(self.store.withdraw_attempt(&key, now).await);
                Ok(())
            }
            Err(DeviceDecisionError::UnknownCode) => Err(PeopleError::UnknownCode),
            Err(DeviceDecisionError::Store(error)) => Err(PeopleError::Store(
                PeopleStoreError::Unavailable(error.to_string()),
            )),
        }
    }

    async fn list(&self, session: &str, now: i64) -> Result<Vec<Person>, PeopleError> {
        self.admin_of(session, now).await?;
        let mut people = self.store.people().await.map_err(PeopleError::Store)?;
        people.sort_by_cached_key(|person| {
            (
                person.name.as_str().to_lowercase(),
                person.subject.to_bytes(),
            )
        });
        Ok(people)
    }

    async fn suspend(&self, session: &str, subject: &Subject, now: i64) -> Result<(), PeopleError> {
        let admin = self.admin_of(session, now).await?;
        let change = self
            .store
            .suspend(&admin.subject, subject)
            .await
            .map_err(PeopleError::Store)?;
        standing_changed(change)
    }

    async fn unsuspend(
        &self,
        session: &str,
        subject: &Subject,
        now: i64,
    ) -> Result<(), PeopleError> {
        let admin = self.admin_of(session, now).await?;
        let change = self
            .store
            .unsuspend(&admin.subject, subject)
            .await
            .map_err(PeopleError::Store)?;
        standing_changed(change)
    }
}
