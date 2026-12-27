//! The passkey use cases, all served by [`Passkeys`].

use std::sync::Arc;

use crate::domain::passkey::ceremony::{
    Asserted, AssertionResponse, CHALLENGE_BYTES, Challenge, PendingCeremony, Purpose, Refusal,
    RegistrationResponse, verify_assertion, verify_registration,
};
use crate::domain::passkey::credential::{Credential, CredentialId, PasskeyName};
use crate::domain::passkey::public_key::ALGORITHMS;
use crate::domain::passkey::relying_party::RelyingParty;
use crate::domain::people::attempt::{AttemptKey, AttemptLimit, RequestSource};
use crate::domain::people::person::Person;
use crate::domain::people::session::{Session, SessionStart};
use crate::domain::provider::secret::{Secret, SecretHash};
use crate::port::driven::passkey::passkey_store::{Deletion, PasskeyStore};
use crate::port::driven::people::people_store::PeopleStore;
use crate::port::driving::passkey::ceremonies::{
    Ceremonies, CreationOptions, PasskeyError, RequestOptions, SignInStart,
};
use crate::port::driving::passkey::own_passkeys::OwnPasskeys;
use crate::use_case::provider::random;

/// The relying party the ceremonies are checked against and how long what they hand out lasts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PasskeySettings {
    /// The RP ID and origin.
    pub relying_party: RelyingParty,
    /// How long a ceremony may be finished, in seconds.
    pub ceremony_lifetime: u32,
    /// How long a session a passkey signs in lasts, in seconds.
    pub session_lifetime: u32,
    /// The sign-ins one source may start.
    pub sign_in_starts: AttemptLimit,
}

impl PasskeySettings {
    /// The settings of `relying_party`, with five minutes to finish a ceremony, the default
    /// WebAuthn Level 3 recommends ("Recommended Range for Ceremony Timeouts"), and 12 hours for a
    /// session, as long as one a recovery code signs in; one source starts 60 sign-ins in five
    /// minutes (issue #618).
    #[must_use]
    pub fn new(relying_party: RelyingParty) -> Self {
        Self {
            relying_party,
            ceremony_lifetime: 5 * 60,
            session_lifetime: 12 * 3_600,
            sign_in_starts: AttemptLimit {
                max: 60,
                window: 5 * 60,
            },
        }
    }
}

/// The passkey use cases: [`Ceremonies`] and [`OwnPasskeys`] over a [`PasskeyStore`], signing
/// people in through the [`PeopleStore`].
pub struct Passkeys {
    store: Arc<dyn PasskeyStore>,
    people: Arc<dyn PeopleStore>,
    settings: PasskeySettings,
}

impl Passkeys {
    /// The use cases keeping passkeys in `store` and sessions in `people`, as `settings` say.
    #[must_use]
    pub fn new(
        store: Arc<dyn PasskeyStore>,
        people: Arc<dyn PeopleStore>,
        settings: PasskeySettings,
    ) -> Self {
        Self {
            store,
            people,
            settings,
        }
    }

    /// The session kept under `session` and the person it signs in, or
    /// [`PasskeyError::NotSignedIn`].
    async fn session_of(
        &self,
        session: &SecretHash,
        now: i64,
    ) -> Result<(Session, Person), PasskeyError> {
        self.people
            .session(session, now)
            .await
            .map_err(PasskeyError::People)?
            .ok_or(PasskeyError::NotSignedIn)
    }

    /// The person `session` signs in where they signed in lately enough to change their passkeys,
    /// or [`PasskeyError::NotRecent`].
    async fn recent_person_of(
        &self,
        session: &SecretHash,
        now: i64,
    ) -> Result<Person, PasskeyError> {
        let (session, person) = self.session_of(session, now).await?;
        if session.is_recent(now) {
            Ok(person)
        } else {
            Err(PasskeyError::NotRecent)
        }
    }

    /// Keeps a new ceremony for `purpose` under `key`: its challenge.
    async fn start(
        &self,
        key: SecretHash,
        purpose: Purpose,
        now: i64,
    ) -> Result<Challenge, PasskeyError> {
        let challenge =
            Challenge::from_random(random::<CHALLENGE_BYTES>().ok_or(PasskeyError::Entropy)?);
        let ceremony = PendingCeremony {
            key,
            challenge,
            purpose,
            expires_at: now + i64::from(self.settings.ceremony_lifetime),
        };
        self.store
            .put_ceremony(&ceremony, now)
            .await
            .map_err(PasskeyError::Store)?;
        Ok(challenge)
    }

    /// Takes the ceremony kept under `key` where it was started for `purpose`, or
    /// [`PasskeyError::UnknownCeremony`]. Taken, it is forgotten either way.
    async fn take(
        &self,
        key: &SecretHash,
        purpose: Purpose,
        now: i64,
    ) -> Result<Challenge, PasskeyError> {
        let ceremony = self
            .store
            .take_ceremony(key, now)
            .await
            .map_err(PasskeyError::Store)?
            .ok_or(PasskeyError::UnknownCeremony)?;
        if ceremony.purpose == purpose {
            Ok(ceremony.challenge)
        } else {
            Err(PasskeyError::UnknownCeremony)
        }
    }
}

#[async_trait::async_trait]
impl Ceremonies for Passkeys {
    async fn begin_registration(
        &self,
        session: &str,
        now: i64,
    ) -> Result<CreationOptions, PasskeyError> {
        let key = SecretHash::of(session);
        let person = self.recent_person_of(&key, now).await?;
        let challenge = self
            .start(key, Purpose::Register(person.subject), now)
            .await?;
        let exclude = self
            .store
            .credentials(&person.subject)
            .await
            .map_err(PasskeyError::Store)?
            .into_iter()
            .map(|credential| credential.id)
            .collect();
        Ok(CreationOptions {
            challenge,
            rp_id: self.settings.relying_party.id().to_owned(),
            user_id: person.subject.to_bytes(),
            user_name: person.name,
            algorithms: ALGORITHMS,
            exclude,
            timeout: self.settings.ceremony_lifetime,
        })
    }

    async fn finish_registration(
        &self,
        session: &str,
        response: &RegistrationResponse,
        name: &PasskeyName,
        now: i64,
    ) -> Result<CredentialId, PasskeyError> {
        let key = SecretHash::of(session);
        let (_, person) = self.session_of(&key, now).await?;
        let challenge = self
            .take(&key, Purpose::Register(person.subject), now)
            .await?;
        let registered = verify_registration(&self.settings.relying_party, &challenge, response)
            .map_err(PasskeyError::Refused)?;
        let credential = Credential {
            id: registered.id,
            subject: person.subject,
            public_key: registered.public_key,
            sign_count: registered.sign_count,
            backup_eligible: registered.backup_eligible,
            backed_up: registered.backed_up,
            aaguid: registered.aaguid,
            transports: registered.transports,
            name: name.clone(),
            created_at: now,
        };
        if self
            .store
            .put_credential(&credential)
            .await
            .map_err(PasskeyError::Store)?
        {
            Ok(credential.id)
        } else {
            Err(PasskeyError::CredentialTaken)
        }
    }

    async fn begin_sign_in(
        &self,
        source: RequestSource,
        now: i64,
    ) -> Result<SignInStart, PasskeyError> {
        let limit = self.settings.sign_in_starts;
        if !self
            .people
            .admit_attempt(&AttemptKey::passkey_sign_in(source), limit, now)
            .await
            .map_err(PasskeyError::People)?
        {
            return Err(PasskeyError::TooManyRequests {
                window: limit.window,
            });
        }
        let ceremony = Secret::from_random(random().ok_or(PasskeyError::Entropy)?);
        let challenge = self.start(ceremony.hash(), Purpose::SignIn, now).await?;
        Ok(SignInStart {
            ceremony,
            options: RequestOptions {
                challenge,
                rp_id: self.settings.relying_party.id().to_owned(),
                timeout: self.settings.ceremony_lifetime,
            },
        })
    }

    async fn finish_sign_in(
        &self,
        ceremony: &str,
        response: &AssertionResponse,
        request: Option<&str>,
        now: i64,
    ) -> Result<Secret, PasskeyError> {
        let challenge = self
            .take(&SecretHash::of(ceremony), Purpose::SignIn, now)
            .await?;
        let id = CredentialId::try_from(response.credential_id.clone())
            .map_err(|_| PasskeyError::UnknownCredential)?;
        let credential = self
            .store
            .credential(&id)
            .await
            .map_err(PasskeyError::Store)?
            .ok_or(PasskeyError::UnknownCredential)?;
        let user_handle = credential.subject.to_bytes();
        let asserted = Asserted {
            public_key: &credential.public_key,
            user_handle: &user_handle,
            sign_count: credential.sign_count,
            backup_eligible: credential.backup_eligible,
        };
        let verified =
            verify_assertion(&self.settings.relying_party, &challenge, asserted, response)
                .map_err(PasskeyError::Refused)?;
        // Of two assertions verified against the same counter, the second finds it moved.
        if !self
            .store
            .advance_sign_count(
                &id,
                credential.sign_count,
                verified.sign_count,
                verified.backed_up,
            )
            .await
            .map_err(PasskeyError::Store)?
        {
            return Err(PasskeyError::Refused(Refusal::SignCount));
        }
        let token = Secret::from_random(random().ok_or(PasskeyError::Entropy)?);
        let session = SessionStart {
            token: token.hash(),
            authenticated_at: now,
            expires_at: now + i64::from(self.settings.session_lifetime),
            passkey: Some(id),
            signed_in_for: request.map(SecretHash::of),
        };
        if self
            .people
            .start_session(&credential.subject, &session, now)
            .await
            .map_err(PasskeyError::People)?
        {
            Ok(token)
        } else {
            Err(PasskeyError::UnknownCredential)
        }
    }
}

#[async_trait::async_trait]
impl OwnPasskeys for Passkeys {
    async fn list(&self, session: &str, now: i64) -> Result<Vec<Credential>, PasskeyError> {
        let (_, person) = self.session_of(&SecretHash::of(session), now).await?;
        self.store
            .credentials(&person.subject)
            .await
            .map_err(PasskeyError::Store)
    }

    async fn rename(
        &self,
        session: &str,
        id: &CredentialId,
        name: &PasskeyName,
        now: i64,
    ) -> Result<(), PasskeyError> {
        let (_, person) = self.session_of(&SecretHash::of(session), now).await?;
        if self
            .store
            .rename_credential(&person.subject, id, name)
            .await
            .map_err(PasskeyError::Store)?
        {
            Ok(())
        } else {
            Err(PasskeyError::UnknownCredential)
        }
    }

    async fn delete(&self, session: &str, id: &CredentialId, now: i64) -> Result<(), PasskeyError> {
        let person = self.recent_person_of(&SecretHash::of(session), now).await?;
        match self
            .store
            .delete_credential(&person.subject, id)
            .await
            .map_err(PasskeyError::Store)?
        {
            Deletion::Deleted => Ok(()),
            Deletion::Unknown => Err(PasskeyError::UnknownCredential),
            Deletion::LastWithoutRecoveryCode => Err(PasskeyError::LastPasskey),
        }
    }
}
