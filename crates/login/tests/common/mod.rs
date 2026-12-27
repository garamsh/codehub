//! The provider wired to in-memory adapters, and the values the tests share.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use login::domain::passkey::relying_party::RelyingParty;
use login::domain::people::attempt::{AttemptKey, AttemptLimit, RequestSource};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::{Person, PersonName};
use login::domain::people::recovery_code::hash_presented;
use login::domain::people::session::{Session, SessionStart};
use login::domain::provider::client::{Client, Clients};
use login::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::{GrantId, ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::domain::provider::user_code::UserCode;
use login::port::driven::passkey::passkey_store::PasskeyStore;
use login::port::driven::people::people_store::{PeopleStore, PeopleStoreError, StandingChange};
use login::port::driven::provider::directory::{Directory, DirectoryError};
use login::port::driven::provider::grant_store::{CodeRedemption, GrantStore, GrantStoreError};
use login::port::driving::people::accounts::People;
use login::use_case::passkey::{PasskeySettings, Passkeys};
use login::use_case::people::{Accounts, PeopleSettings};
use login::use_case::provider::{
    DEVICE_STARTS, IntrospectionClient, Lifetimes, Provider, ProviderSettings,
};
use login_adapter_memory::{
    MemoryGrantStore, MemoryPasskeyStore, MemoryPeopleStore, RecordingTokenSigning,
};

/// The issuer every test's provider is.
pub const ISSUER: &str = "https://login.example.com";

/// codehub's audience in every test.
pub const AUDIENCE: &str = "codehub";

/// The redirect URI the web clients registered.
pub const REDIRECT_URI: &str = "https://app.example.com/callback";

/// The id and secret of the introspecting client.
pub const INTROSPECTION: (&str, &str) = ("codehub-core", "introspection-secret");

/// The code verifier of RFC 7636, appendix B.
pub const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

/// The `S256` challenge of [`VERIFIER`].
pub const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// The Unix time the tests start at.
pub const NOW: i64 = 1_800_000_000;

/// A provider over in-memory adapters, the signer, to read what it signed, and the people store
/// it reads people from, to keep people in.
pub struct Harness {
    /// The provider.
    pub provider: Provider,
    /// The signer it signs with.
    pub signing: Arc<RecordingTokenSigning>,
    /// The people store it reads people from.
    pub people: Arc<MemoryPeopleStore>,
}

/// A client from its id, its redirect URIs and whether it takes the device grant.
#[cfg(test)]
fn client(id: &str, redirect_uris: &[&str], device_grant: bool) -> Client {
    Client::new(
        id.parse().unwrap(),
        redirect_uris
            .iter()
            .map(|uri| uri.parse().unwrap())
            .collect(),
        device_grant,
    )
}

/// The settings of a provider serving `ch` and `desktop` (the device grant), and `web` and
/// `other-web` (the authorization code grant, both registered at [`REDIRECT_URI`]), with the
/// default lifetimes.
///
/// # Panics
///
/// Never: every value it parses is valid.
#[cfg(test)]
pub fn settings() -> ProviderSettings {
    ProviderSettings {
        issuer: ISSUER.parse().unwrap(),
        audience: AUDIENCE.parse().unwrap(),
        clients: Clients::new(vec![
            client("ch", &[], true),
            client("desktop", &[], true),
            client("web", &[REDIRECT_URI], false),
            client("other-web", &[REDIRECT_URI], false),
        ])
        .unwrap(),
        introspection: IntrospectionClient::new(INTROSPECTION.0.parse().unwrap(), INTROSPECTION.1),
        verification_uri: format!("{ISSUER}/device"),
        lifetimes: Lifetimes::default(),
        device_starts: DEVICE_STARTS,
    }
}

/// A provider with [`settings`] over in-memory adapters.
#[cfg(test)]
pub fn harness() -> Harness {
    harness_over(Arc::new(MemoryGrantStore::new()))
}

/// A provider with [`settings`] over in-memory adapters, where another request slips in as
/// `slip` says.
#[cfg(test)]
pub fn harness_with(slip: Slip) -> Harness {
    harness_over(Arc::new(Interposed {
        inner: MemoryGrantStore::new(),
        slip,
        slipped: AtomicBool::new(false),
    }))
}

#[cfg(test)]
fn harness_over(store: Arc<dyn GrantStore>) -> Harness {
    let people = Arc::new(MemoryPeopleStore::new(Arc::new(MemoryGrantStore::new())));
    let signing = Arc::new(RecordingTokenSigning::new());
    Harness {
        provider: Provider::new(store, signing.clone(), people.clone(), settings()),
        signing,
        people,
    }
}

/// A provider with [`settings`] over in-memory adapters, reading people from `directory`.
#[cfg(test)]
pub fn harness_reading(directory: Arc<dyn Directory>) -> Provider {
    Provider::new(
        Arc::new(MemoryGrantStore::new()),
        Arc::new(RecordingTokenSigning::new()),
        directory,
        settings(),
    )
}

/// People who cannot be read; every attempt is admitted.
pub struct UnreadableDirectory;

#[async_trait::async_trait]
impl Directory for UnreadableDirectory {
    async fn suspended(&self, _: &Subject) -> Result<bool, DirectoryError> {
        Err(DirectoryError("the people store is down".to_owned()))
    }

    async fn name(&self, _: &Subject) -> Result<Option<PersonName>, DirectoryError> {
        Err(DirectoryError("the people store is down".to_owned()))
    }

    async fn admit(&self, _: &AttemptKey, _: AttemptLimit, _: i64) -> Result<bool, DirectoryError> {
        Ok(true)
    }
}

/// The refresh token another use of a refresh token was answered with, under [`Slip::RefreshUsed`].
pub const SLIPPED_IN_REFRESH: &str = "slipped-in-refresh";

/// Where another request slips in between a request's steps, and what it does there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slip {
    /// Another poll takes every approved device authorization before this one does.
    DeviceTaken,
    /// Another use rotates a refresh token right after this one read it, and is answered with
    /// [`SLIPPED_IN_REFRESH`]; once.
    RefreshUsed,
    /// The authorization code is presented again right after this request redeemed it; once.
    CodePresentedAgain,
}

/// A store in memory where another request slips in as [`Slip`] says.
struct Interposed {
    inner: MemoryGrantStore,
    slip: Slip,
    slipped: AtomicBool,
}

impl Interposed {
    /// Whether the slip is `slip` and has not happened yet; it has from now.
    fn slips(&self, slip: Slip) -> bool {
        self.slip == slip && !self.slipped.swap(true, Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl GrantStore for Interposed {
    async fn put_device_authorization(
        &self,
        authorization: &DeviceAuthorization,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        self.inner
            .put_device_authorization(authorization, now)
            .await
    }

    async fn pending_device_authorization(
        &self,
        user_code: &UserCode,
        now: i64,
    ) -> Result<Option<DeviceRequest>, GrantStoreError> {
        self.inner
            .pending_device_authorization(user_code, now)
            .await
    }

    async fn decide_device_authorization(
        &self,
        user_code: &UserCode,
        decision: Decision,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        self.inner
            .decide_device_authorization(user_code, decision, now)
            .await
    }

    async fn poll_device_authorization(
        &self,
        device_code: &SecretHash,
        now: i64,
    ) -> Result<Option<DeviceAuthorization>, GrantStoreError> {
        self.inner.poll_device_authorization(device_code, now).await
    }

    async fn take_device_authorization(
        &self,
        device_code: &SecretHash,
    ) -> Result<bool, GrantStoreError> {
        if self.slip == Slip::DeviceTaken {
            return Ok(false);
        }
        self.inner.take_device_authorization(device_code).await
    }

    async fn put_authorization_code(
        &self,
        code: &AuthorizationCode,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        self.inner.put_authorization_code(code, now).await
    }

    async fn redeem_authorization_code(
        &self,
        code: &SecretHash,
    ) -> Result<CodeRedemption, GrantStoreError> {
        let redemption = self.inner.redeem_authorization_code(code).await?;
        if matches!(redemption, CodeRedemption::Redeemed(_)) && self.slips(Slip::CodePresentedAgain)
        {
            self.inner.redeem_authorization_code(code).await?;
        }
        Ok(redemption)
    }

    async fn create_grant(
        &self,
        grant: &Grant,
        refresh: Option<&RefreshToken>,
        access: &AccessToken,
        code: Option<&SecretHash>,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        self.inner
            .create_grant(grant, refresh, access, code, now)
            .await
    }

    async fn refresh_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(RefreshToken, Grant)>, GrantStoreError> {
        let read = self.inner.refresh_token(token).await?;
        if let Some((kept, grant)) = &read
            && self.slips(Slip::RefreshUsed)
        {
            let at = kept.expires_at - 1;
            let next = RefreshToken {
                token: SecretHash::of(SLIPPED_IN_REFRESH),
                grant_id: grant.id,
                expires_at: kept.expires_at,
                used: false,
            };
            let access = AccessToken {
                token: SecretHash::of("slipped-in-access"),
                grant_id: grant.id,
                token_id: "slipped-in".to_owned(),
                scope: grant.scope.clone(),
                issued_at: at,
                expires_at: kept.expires_at,
            };
            self.inner
                .rotate_refresh_token(token, &next, &access, at)
                .await?;
        }
        Ok(read)
    }

    async fn rotate_refresh_token(
        &self,
        used: &SecretHash,
        next: &RefreshToken,
        access: &AccessToken,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        self.inner
            .rotate_refresh_token(used, next, access, now)
            .await
    }

    async fn revoke_grant(&self, grant: &GrantId) -> Result<(), GrantStoreError> {
        self.inner.revoke_grant(grant).await
    }

    async fn access_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(AccessToken, Grant)>, GrantStoreError> {
        self.inner.access_token(token).await
    }
}

/// A subject drawn from `seed`.
#[cfg(test)]
pub fn subject(seed: u8) -> Subject {
    Subject::new_v7(1_766_000_000_000, [seed; ID_RANDOM_BYTES])
}

/// The source of a client at `address`.
///
/// # Panics
///
/// Where `address` is not an IP address.
#[cfg(test)]
pub fn source(address: &str) -> RequestSource {
    RequestSource::from(address.parse::<std::net::IpAddr>().unwrap())
}

/// Where every request of a test comes from that tries no other.
///
/// # Panics
///
/// Never.
#[cfg(test)]
pub fn here() -> RequestSource {
    source("192.0.2.7")
}

/// The recovery code of the admin in [`people`].
pub const ADMIN_CODE: &str = "ADM1-ADM1-ADM1-ADM1";

/// The people's use cases and the provider they decide device authorizations through, over
/// in-memory adapters.
pub struct PeopleHarness {
    /// The people's use cases.
    pub accounts: Accounts,
    /// The provider.
    pub provider: Arc<Provider>,
    /// The people store in memory, to read whether a person is suspended.
    pub people: Arc<MemoryPeopleStore>,
}

/// The people's use cases with the default settings, over a store holding one admin, subject 9,
/// who signs in with [`ADMIN_CODE`], beside the provider's grant store.
///
/// # Panics
///
/// Never: the in-memory store does not fail.
#[cfg(test)]
pub async fn people() -> PeopleHarness {
    people_over(|store| store).await
}

/// [`people`], with the use cases over the store `wrap` makes of the in-memory one; the provider
/// reads people from the in-memory one, which revokes grants in the provider's store.
///
/// # Panics
///
/// Never: the in-memory store does not fail.
#[cfg(test)]
pub async fn people_over(
    wrap: impl FnOnce(Arc<MemoryPeopleStore>) -> Arc<dyn PeopleStore>,
) -> PeopleHarness {
    let grants = Arc::new(MemoryGrantStore::new());
    let memory = Arc::new(MemoryPeopleStore::new(grants.clone()));
    memory.put_person(Person {
        subject: subject(9),
        name: "Admin".parse().unwrap(),
        admin: true,
        suspended: false,
        created_at: NOW,
    });
    memory
        .replace_recovery_codes(&subject(9), &[hash_presented(ADMIN_CODE)])
        .await
        .unwrap();
    let provider = Arc::new(Provider::new(
        grants,
        Arc::new(RecordingTokenSigning::new()),
        memory.clone(),
        settings(),
    ));
    PeopleHarness {
        accounts: Accounts::new(
            wrap(memory.clone()),
            provider.clone(),
            PeopleSettings::default(),
        ),
        provider,
        people: memory,
    }
}

/// The passkey use cases and the people's, over in-memory adapters sharing one people store, and
/// the passkey store, to read what it keeps.
pub struct PasskeyHarness {
    /// The people's use cases.
    pub accounts: Accounts,
    /// The passkey use cases, for the relying party of [`ISSUER`].
    pub passkeys: Passkeys,
    /// The passkey store they keep passkeys in.
    pub store: Arc<dyn PasskeyStore>,
    /// The session of the admin, signed in with [`ADMIN_CODE`].
    pub admin: String,
}

/// The passkey use cases with the default settings for the relying party of [`ISSUER`], over the
/// store `wrap` makes of the in-memory one and the people store of [`people`].
///
/// # Panics
///
/// Never: the issuer names a domain.
#[cfg(test)]
pub async fn passkeys_over(
    wrap: impl FnOnce(MemoryPasskeyStore) -> Arc<dyn PasskeyStore>,
) -> PasskeyHarness {
    let people = people().await;
    let store = wrap(MemoryPasskeyStore::new(people.people.clone()));
    let relying_party = RelyingParty::of_issuer(&ISSUER.parse().unwrap()).unwrap();
    let admin = people
        .accounts
        .recover(ADMIN_CODE, source("10.0.0.1"), None, NOW)
        .await
        .unwrap()
        .as_str()
        .to_owned();
    PasskeyHarness {
        passkeys: Passkeys::new(
            store.clone(),
            people.people,
            PasskeySettings::new(relying_party),
        ),
        accounts: people.accounts,
        store,
        admin,
    }
}

/// The people's use cases as in [`people`], over a store that holds a second admin, subject 8,
/// who suspends subject 9 right after subject 9's session is first read.
///
/// # Panics
///
/// Never: the in-memory store does not fail.
#[cfg(test)]
pub async fn people_where_the_admin_is_suspended_on_reading() -> PeopleHarness {
    people_over(|inner| {
        inner.put_person(Person {
            subject: subject(8),
            name: "Other".parse().unwrap(),
            admin: true,
            suspended: false,
            created_at: NOW,
        });
        Arc::new(SuspendedOnReading {
            inner,
            slipped: AtomicBool::new(false),
        })
    })
    .await
}

/// A people store in memory where subject 8 suspends subject 9 right after subject 9's session is
/// first read; once.
struct SuspendedOnReading {
    inner: Arc<MemoryPeopleStore>,
    slipped: AtomicBool,
}

#[async_trait::async_trait]
impl PeopleStore for SuspendedOnReading {
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError> {
        self.inner.person(subject).await
    }

    async fn people(&self) -> Result<Vec<Person>, PeopleStoreError> {
        self.inner.people().await
    }

    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.inner.put_invitation(invitation, now).await
    }

    async fn accept_invitation(
        &self,
        token: &SecretHash,
        subject: &Subject,
        codes: &[SecretHash],
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Person>, PeopleStoreError> {
        self.inner
            .accept_invitation(token, subject, codes, session, now)
            .await
    }

    async fn redeem_recovery_code(
        &self,
        code: &SecretHash,
        session: &SessionStart,
        attempt: &AttemptKey,
        now: i64,
    ) -> Result<Option<Subject>, PeopleStoreError> {
        self.inner
            .redeem_recovery_code(code, session, attempt, now)
            .await
    }

    async fn start_session(
        &self,
        subject: &Subject,
        session: &SessionStart,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.inner.start_session(subject, session, now).await
    }

    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError> {
        self.inner.replace_recovery_codes(subject, codes).await
    }

    async fn session(
        &self,
        token: &SecretHash,
        now: i64,
    ) -> Result<Option<(Session, Person)>, PeopleStoreError> {
        let read = self.inner.session(token, now).await?;
        if read
            .as_ref()
            .is_some_and(|(_, person)| person.subject == subject(9))
            && !self.slipped.swap(true, Ordering::SeqCst)
        {
            assert_eq!(
                self.inner.suspend(&subject(8), &subject(9)).await,
                Ok(StandingChange::Made)
            );
        }
        Ok(read)
    }

    async fn end_session(&self, token: &SecretHash) -> Result<(), PeopleStoreError> {
        self.inner.end_session(token).await
    }

    async fn suspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        self.inner.suspend(by, subject).await
    }

    async fn unsuspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        self.inner.unsuspend(by, subject).await
    }

    async fn admit_attempt(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.inner.admit_attempt(key, limit, now).await
    }

    async fn withdraw_attempt(
        &self,
        key: &AttemptKey,
        admitted_at: i64,
    ) -> Result<(), PeopleStoreError> {
        self.inner.withdraw_attempt(key, admitted_at).await
    }
}
