//! People through the use cases (ADR 0108, step 2): invitations, recovery codes, sessions, a
//! signed-in person's decision on a device authorization, each with its limits, and an admin's
//! suspension of a person.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use common::{
    ADMIN_CODE, CHALLENGE, INTROSPECTION, NOW, REDIRECT_URI, VERIFIER, here, people, people_over,
    people_where_the_admin_is_suspended_on_reading, source, subject,
};
use login::domain::people::attempt::{AttemptKey, AttemptLimit};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::Person;
use login::domain::people::session::{Session, SessionStart};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::{PeopleStore, PeopleStoreError, StandingChange};
use login::port::driven::provider::directory::Directory;
use login::port::driving::people::accounts::{People, PeopleError};
use login::port::driving::provider::authorization_flow::{AuthorizationFlow, AuthorizationRequest};
use login::port::driving::provider::device_flow::DeviceFlow;
use login::port::driving::provider::introspection::{Introspected, Introspection};
use login::port::driving::provider::tokens::{TokenError, TokenRequest, Tokens};
use login::use_case::people::{PeopleSettings, invite_admin_as_operator};

/// A week, the default lifetime of an invitation.
const WEEK: i64 = 7 * 24 * 3_600;

/// The admin's session, signed in with the admin's recovery code from `source` at `now`.
#[cfg(test)]
async fn admin(accounts: &impl People, source: &str, now: i64) -> String {
    accounts
        .recover(ADMIN_CODE, common::source(source), None, now)
        .await
        .unwrap()
        .as_str()
        .to_owned()
}

#[tokio::test]
async fn an_admins_invitation_is_accepted_once_by_a_new_signed_in_person() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();

    let accepted = accounts.accept(invitation.as_str(), NOW + 1).await.unwrap();
    assert_eq!(accepted.person.name.as_str(), "Ada");
    assert!(!accepted.person.admin);
    assert_eq!(accepted.person.created_at, NOW + 1);
    assert_eq!(accepted.recovery_codes.len(), 10);
    assert_eq!(
        accounts
            .signed_in(accepted.session.as_str(), NOW + 2)
            .await
            .unwrap()
            .map(|signed_in| (signed_in.person, signed_in.session.authenticated_at)),
        Some((accepted.person.clone(), Some(NOW + 1)))
    );

    assert_eq!(
        accounts.accept(invitation.as_str(), NOW + 2).await,
        Err(PeopleError::UnknownInvitation)
    );
    let made_admin = accounts.invite(&admin, "Grace", true, NOW).await.unwrap();
    let grace = accounts.accept(made_admin.as_str(), NOW + 3).await.unwrap();
    assert!(grace.person.admin);
    assert_ne!(grace.person.subject, accepted.person.subject);
}

#[tokio::test]
async fn only_a_signed_in_admin_invites_and_only_under_a_valid_name() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();
    let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();

    assert_eq!(
        accounts
            .invite(ada.session.as_str(), "Bob", false, NOW)
            .await,
        Err(PeopleError::NotAdmin)
    );
    assert_eq!(
        accounts.invite("no-such-session", "Bob", false, NOW).await,
        Err(PeopleError::NotSignedIn)
    );
    assert!(matches!(
        accounts.invite(&admin, " Bob", false, NOW).await,
        Err(PeopleError::InvalidName(_))
    ));
}

#[tokio::test]
async fn an_invitation_is_accepted_only_before_it_expires() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let late = accounts.invite(&admin, "Late", false, NOW).await.unwrap();
    let on_time = accounts
        .invite(&admin, "On time", false, NOW)
        .await
        .unwrap();

    assert_eq!(
        accounts.accept(late.as_str(), NOW + WEEK).await,
        Err(PeopleError::UnknownInvitation)
    );
    assert!(
        accounts
            .accept(on_time.as_str(), NOW + WEEK - 1)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_recovery_code_signs_in_once_and_new_codes_replace_the_old() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();
    let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();
    let [first, second, ..] = ada.recovery_codes.as_slice() else {
        panic!("ten codes were handed out");
    };

    let session = accounts
        .recover(first.as_str(), source("10.0.0.2"), None, NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts
            .signed_in(session.as_str(), NOW)
            .await
            .unwrap()
            .map(|signed_in| (signed_in.person, signed_in.session.authenticated_at)),
        Some((ada.person.clone(), Some(NOW)))
    );
    assert_eq!(
        accounts
            .recover(first.as_str(), source("10.0.0.2"), None, NOW)
            .await,
        Err(PeopleError::UnknownCode)
    );

    let replaced = accounts
        .replace_recovery_codes(session.as_str(), NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts
            .recover(second.as_str(), source("10.0.0.2"), None, NOW)
            .await,
        Err(PeopleError::UnknownCode)
    );
    let typed = replaced[0].as_str().to_lowercase().replace('-', " ");
    assert!(
        accounts
            .recover(&typed, source("10.0.0.2"), None, NOW)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn recovery_attempts_are_limited_per_source_until_the_window_passes() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let window = i64::from(PeopleSettings::default().recovery_attempts.window);

    for _ in 0..5 {
        assert_eq!(
            accounts
                .recover("0000-0000-0000-0000", source("10.0.0.3"), None, NOW)
                .await,
            Err(PeopleError::UnknownCode)
        );
    }
    assert_eq!(
        accounts
            .recover(ADMIN_CODE, source("10.0.0.3"), None, NOW + 1)
            .await,
        Err(PeopleError::TooManyAttempts)
    );
    assert!(
        accounts
            .recover(ADMIN_CODE, source("10.0.0.4"), None, NOW + 1)
            .await
            .is_ok()
    );
    assert_eq!(
        accounts
            .recover(
                "0000-0000-0000-0000",
                source("10.0.0.3"),
                None,
                NOW + window
            )
            .await,
        Err(PeopleError::UnknownCode)
    );
}

#[tokio::test]
async fn addresses_in_one_ipv6_64_share_a_recovery_limit() {
    let harness = people().await;
    let accounts = &harness.accounts;

    for host in 1..=5 {
        assert_eq!(
            accounts
                .recover(
                    "0000-0000-0000-0000",
                    source(&format!("2001:db8:1:2::{host}")),
                    None,
                    NOW
                )
                .await,
            Err(PeopleError::UnknownCode)
        );
    }
    assert_eq!(
        accounts
            .recover(ADMIN_CODE, source("2001:db8:1:2:ffff::1"), None, NOW + 1)
            .await,
        Err(PeopleError::TooManyAttempts)
    );
    // The control: the next /64 is a source of its own.
    assert!(
        accounts
            .recover(ADMIN_CODE, source("2001:db8:1:3::1"), None, NOW + 1)
            .await
            .is_ok()
    );
}

/// A store whose withdrawals of attempts fail, and that otherwise is the one it wraps.
struct FailingWithdrawals(Arc<dyn PeopleStore>);

#[async_trait::async_trait]
impl PeopleStore for FailingWithdrawals {
    async fn person(&self, subject: &Subject) -> Result<Option<Person>, PeopleStoreError> {
        self.0.person(subject).await
    }

    async fn people(&self) -> Result<Vec<Person>, PeopleStoreError> {
        self.0.people().await
    }

    async fn put_invitation(
        &self,
        invitation: &Invitation,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.0.put_invitation(invitation, now).await
    }

    async fn accept_invitation(
        &self,
        token: &SecretHash,
        subject: &Subject,
        codes: &[SecretHash],
        session: &SessionStart,
        now: i64,
    ) -> Result<Option<Person>, PeopleStoreError> {
        self.0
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
        self.0
            .redeem_recovery_code(code, session, attempt, now)
            .await
    }

    async fn start_session(
        &self,
        subject: &Subject,
        session: &SessionStart,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.0.start_session(subject, session, now).await
    }

    async fn replace_recovery_codes(
        &self,
        subject: &Subject,
        codes: &[SecretHash],
    ) -> Result<(), PeopleStoreError> {
        self.0.replace_recovery_codes(subject, codes).await
    }

    async fn session(
        &self,
        token: &SecretHash,
        now: i64,
    ) -> Result<Option<(Session, Person)>, PeopleStoreError> {
        self.0.session(token, now).await
    }

    async fn end_session(&self, token: &SecretHash) -> Result<(), PeopleStoreError> {
        self.0.end_session(token).await
    }

    async fn suspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        self.0.suspend(by, subject).await
    }

    async fn unsuspend(
        &self,
        by: &Subject,
        subject: &Subject,
    ) -> Result<StandingChange, PeopleStoreError> {
        self.0.unsuspend(by, subject).await
    }

    async fn admit_attempt(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, PeopleStoreError> {
        self.0.admit_attempt(key, limit, now).await
    }

    async fn withdraw_attempt(
        &self,
        _key: &AttemptKey,
        _admitted_at: i64,
    ) -> Result<(), PeopleStoreError> {
        Err(PeopleStoreError::Unavailable("withdrawals fail".to_owned()))
    }
}

#[tokio::test]
async fn a_recovery_answers_its_session_where_a_withdrawal_would_fail() {
    let harness = people_over(|store| Arc::new(FailingWithdrawals(store))).await;
    let accounts = &harness.accounts;

    let session = accounts
        .recover(ADMIN_CODE, source("10.0.0.7"), None, NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts
            .signed_in(session.as_str(), NOW + 1)
            .await
            .unwrap()
            .map(|signed_in| signed_in.person.subject),
        Some(subject(9))
    );
}

#[tokio::test]
async fn a_device_decision_is_answered_as_made_where_a_withdrawal_would_fail() {
    let harness = people_over(|store| Arc::new(FailingWithdrawals(store))).await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let started = harness
        .provider
        .start("ch", None, here(), NOW)
        .await
        .unwrap();
    let user_code = started.user_code.to_string();

    assert_eq!(
        accounts.decide_device(&admin, &user_code, true, NOW).await,
        Ok(())
    );
    // The approval was recorded: the code is no longer pending.
    assert_eq!(
        accounts.decide_device(&admin, &user_code, true, NOW).await,
        Err(PeopleError::UnknownCode)
    );
}

#[tokio::test]
async fn a_session_ends_when_it_expires_or_its_person_signs_out() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let lifetime = i64::from(PeopleSettings::default().session_lifetime);
    let session = admin(accounts, "10.0.0.1", NOW).await;
    let codes = accounts
        .replace_recovery_codes(&session, NOW)
        .await
        .unwrap();
    let other = accounts
        .recover(codes[0].as_str(), source("10.0.0.1"), None, NOW)
        .await
        .unwrap();
    let other = other.as_str();

    assert!(
        accounts
            .signed_in(&session, NOW + lifetime - 1)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(accounts.signed_in(&session, NOW + lifetime).await, Ok(None));

    accounts.sign_out(other).await.unwrap();
    assert_eq!(accounts.signed_in(other, NOW).await, Ok(None));
    assert!(accounts.signed_in(&session, NOW).await.unwrap().is_some());
}

#[tokio::test]
async fn a_signed_in_person_approves_a_user_code_for_tokens_that_name_them() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let provider = &harness.provider;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();
    let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();
    let approved = provider.start("ch", None, here(), NOW).await.unwrap();
    let denied = provider.start("ch", None, here(), NOW).await.unwrap();

    accounts
        .decide_device(
            ada.session.as_str(),
            &approved.user_code.to_string(),
            true,
            NOW,
        )
        .await
        .unwrap();
    accounts
        .decide_device(
            ada.session.as_str(),
            &denied.user_code.to_string(),
            false,
            NOW,
        )
        .await
        .unwrap();
    assert_eq!(
        accounts
            .decide_device("no-such-session", &denied.user_code.to_string(), true, NOW)
            .await,
        Err(PeopleError::NotSignedIn)
    );

    let poll = |device_code: String| async move {
        provider
            .exchange(
                TokenRequest::DeviceCode {
                    client_id: Some("ch"),
                    device_code: Some(&device_code),
                },
                NOW + 10,
            )
            .await
    };
    assert!(poll(approved.device_code.as_str().to_owned()).await.is_ok());
    assert_eq!(
        poll(denied.device_code.as_str().to_owned()).await,
        Err(TokenError::AccessDenied)
    );
}

#[tokio::test]
async fn a_success_at_a_user_code_leaves_the_failures_before_it_counted() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let provider = &harness.provider;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let first = provider.start("ch", None, here(), NOW).await.unwrap();
    let second = provider.start("ch", None, here(), NOW).await.unwrap();

    for _ in 0..4 {
        assert_eq!(
            accounts.decide_device(&admin, "BCDF-GHJK", true, NOW).await,
            Err(PeopleError::UnknownCode)
        );
    }
    accounts
        .decide_device(&admin, &first.user_code.to_string(), true, NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts.decide_device(&admin, "BCDF-GHJK", true, NOW).await,
        Err(PeopleError::UnknownCode)
    );
    assert_eq!(
        accounts
            .decide_device(&admin, &second.user_code.to_string(), true, NOW)
            .await,
        Err(PeopleError::TooManyAttempts)
    );
}

#[tokio::test]
async fn a_success_at_a_recovery_code_leaves_its_sources_failures_counted() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let session = admin(accounts, "10.0.0.5", NOW).await;
    let codes = accounts
        .replace_recovery_codes(&session, NOW)
        .await
        .unwrap();
    let wrong = || accounts.recover("0000-0000-0000-0000", source("10.0.0.6"), None, NOW);

    for _ in 0..4 {
        assert_eq!(wrong().await, Err(PeopleError::UnknownCode));
    }
    assert!(
        accounts
            .recover(codes[0].as_str(), source("10.0.0.6"), None, NOW)
            .await
            .is_ok()
    );
    assert_eq!(wrong().await, Err(PeopleError::UnknownCode));
    assert_eq!(
        accounts
            .recover(codes[1].as_str(), source("10.0.0.6"), None, NOW)
            .await,
        Err(PeopleError::TooManyAttempts)
    );
}

#[tokio::test]
async fn a_suspended_person_is_refused_sessions_codes_device_decisions_invitations_and_tokens() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let provider = &harness.provider;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", true, NOW).await.unwrap();
    let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();
    let by_ada = accounts
        .invite(ada.session.as_str(), "Bob", false, NOW)
        .await
        .unwrap();
    let device = provider
        .start("ch", Some("openid offline_access"), here(), NOW)
        .await
        .unwrap();
    accounts
        .decide_device(
            ada.session.as_str(),
            &device.user_code.to_string(),
            true,
            NOW,
        )
        .await
        .unwrap();
    let tokens = provider
        .exchange(
            TokenRequest::DeviceCode {
                client_id: Some("ch"),
                device_code: Some(device.device_code.as_str()),
            },
            NOW + 10,
        )
        .await
        .unwrap();
    let access_token = tokens.access_token.as_str();
    let is_active = |now: i64| async move {
        matches!(
            provider
                .introspect(INTROSPECTION.0, INTROSPECTION.1, access_token, now)
                .await,
            Ok(Introspected::Active(_))
        )
    };
    assert!(is_active(NOW + 11).await);
    let refresh_token = tokens.refresh_token.as_ref().unwrap().as_str();
    let refresh = || {
        provider.exchange(
            TokenRequest::RefreshToken {
                client_id: Some("ch"),
                refresh_token: Some(refresh_token),
                scope: None,
            },
            NOW + 31,
        )
    };
    let later = provider.start("ch", None, here(), NOW).await.unwrap();

    accounts
        .suspend(&admin, &ada.person.subject, NOW + 20)
        .await
        .unwrap();

    assert_eq!(
        accounts.signed_in(ada.session.as_str(), NOW + 20).await,
        Ok(None)
    );
    assert_eq!(
        accounts
            .recover(
                ada.recovery_codes[0].as_str(),
                source("10.0.0.2"),
                None,
                NOW + 20
            )
            .await,
        Err(PeopleError::UnknownCode)
    );
    assert_eq!(
        accounts
            .decide_device(
                ada.session.as_str(),
                &later.user_code.to_string(),
                true,
                NOW + 20,
            )
            .await,
        Err(PeopleError::NotSignedIn)
    );
    assert_eq!(
        accounts.accept(by_ada.as_str(), NOW + 20).await,
        Err(PeopleError::UnknownInvitation)
    );
    assert!(!is_active(NOW + 20).await);

    accounts
        .unsuspend(&admin, &ada.person.subject, NOW + 30)
        .await
        .unwrap();
    assert_eq!(
        accounts.signed_in(ada.session.as_str(), NOW + 30).await,
        Ok(None)
    );
    assert!(
        accounts
            .recover(
                ada.recovery_codes[0].as_str(),
                source("10.0.0.2"),
                None,
                NOW + 30
            )
            .await
            .is_ok()
    );
    assert!(!is_active(NOW + 30).await);
    assert_eq!(refresh().await, Err(TokenError::InvalidGrant));
}

#[tokio::test]
async fn a_suspended_persons_approvals_issue_no_token_even_once_the_suspension_ends() {
    for ends in [false, true] {
        let harness = people().await;
        let accounts = &harness.accounts;
        let provider = &harness.provider;
        let admin = admin(accounts, "10.0.0.1", NOW).await;
        let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();
        let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();
        let subject = ada.person.subject;
        let device = provider.start("ch", None, here(), NOW).await.unwrap();
        accounts
            .decide_device(
                ada.session.as_str(),
                &device.user_code.to_string(),
                true,
                NOW,
            )
            .await
            .unwrap();
        let approve = || {
            let checked = provider
                .check(&AuthorizationRequest {
                    response_type: Some("code"),
                    client_id: Some("web"),
                    redirect_uri: Some(REDIRECT_URI),
                    scope: Some("openid"),
                    state: None,
                    code_challenge: Some(CHALLENGE),
                    code_challenge_method: Some("S256"),
                    ..AuthorizationRequest::default()
                })
                .unwrap();
            provider.approve(checked, subject, None, NOW)
        };
        let before = approve().await.unwrap();

        accounts.suspend(&admin, &subject, NOW + 1).await.unwrap();
        // Approved by a person whose session was read just before the suspension.
        let beside = approve().await.unwrap();
        if ends {
            accounts.unsuspend(&admin, &subject, NOW + 2).await.unwrap();
        }

        let device_code = TokenRequest::DeviceCode {
            client_id: Some("ch"),
            device_code: Some(device.device_code.as_str()),
        };
        let code = |code| TokenRequest::AuthorizationCode {
            client_id: Some("web"),
            code: Some(code),
            redirect_uri: Some(REDIRECT_URI),
            code_verifier: Some(VERIFIER),
        };
        for (name, request) in [
            ("device code", device_code),
            ("code approved before", code(before.code.as_str())),
            ("code approved beside", code(beside.code.as_str())),
        ] {
            assert_eq!(
                provider.exchange(request, NOW + 10).await,
                Err(TokenError::InvalidGrant),
                "{name}, ended: {ends}"
            );
        }
    }
}

#[tokio::test]
async fn an_admin_suspended_since_their_session_was_read_suspends_and_unsuspends_nobody() {
    let harness = people_where_the_admin_is_suspended_on_reading().await;
    let accounts = &harness.accounts;
    let session = admin(accounts, "10.0.0.1", NOW).await;

    assert_eq!(
        accounts.unsuspend(&session, &subject(9), NOW).await,
        Err(PeopleError::NotSignedIn)
    );
    assert_eq!(harness.people.suspended(&subject(9)).await, Ok(true));

    let harness = people_where_the_admin_is_suspended_on_reading().await;
    let accounts = &harness.accounts;
    let session = admin(accounts, "10.0.0.1", NOW).await;

    assert_eq!(
        accounts.suspend(&session, &subject(8), NOW).await,
        Err(PeopleError::NotSignedIn)
    );
    assert_eq!(harness.people.suspended(&subject(8)).await, Ok(false));
}

#[tokio::test]
async fn only_a_signed_in_admin_suspends_or_unsuspends_and_only_a_kept_person() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let invitation = accounts.invite(&admin, "Ada", false, NOW).await.unwrap();
    let ada = accounts.accept(invitation.as_str(), NOW).await.unwrap();
    let admin_subject = accounts
        .signed_in(&admin, NOW)
        .await
        .unwrap()
        .unwrap()
        .person
        .subject;

    assert_eq!(
        accounts
            .suspend(ada.session.as_str(), &admin_subject, NOW)
            .await,
        Err(PeopleError::NotAdmin)
    );
    assert_eq!(
        accounts
            .unsuspend(ada.session.as_str(), &admin_subject, NOW)
            .await,
        Err(PeopleError::NotAdmin)
    );
    assert_eq!(
        accounts
            .suspend("no-such-session", &ada.person.subject, NOW)
            .await,
        Err(PeopleError::NotSignedIn)
    );
    assert_eq!(
        accounts.suspend(&admin, &subject(77), NOW).await,
        Err(PeopleError::UnknownPerson)
    );
    assert_eq!(
        accounts.unsuspend(&admin, &subject(77), NOW).await,
        Err(PeopleError::UnknownPerson)
    );
    assert!(accounts.signed_in(&admin, NOW).await.unwrap().is_some());
    assert!(
        accounts
            .signed_in(ada.session.as_str(), NOW)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_device_request_names_the_client_and_scope_of_a_pending_code_alone() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let started = harness
        .provider
        .start("ch", Some("openid offline_access"), here(), NOW)
        .await
        .unwrap();
    let typed = started.user_code.to_string().to_lowercase();

    let request = accounts.device_request(&admin, &typed, NOW).await.unwrap();
    assert_eq!(request.user_code, started.user_code);
    assert_eq!(request.client_id.as_str(), "ch");
    assert_eq!(request.scope.to_string(), "openid offline_access");
    assert_eq!(
        accounts
            .device_request("no-such-session", &typed, NOW)
            .await,
        Err(PeopleError::NotSignedIn)
    );

    // Once decided, or past its lifetime, a code names no request.
    let expiring = harness
        .provider
        .start("ch", None, here(), NOW)
        .await
        .unwrap();
    accounts
        .decide_device(&admin, &typed, false, NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts.device_request(&admin, &typed, NOW).await,
        Err(PeopleError::UnknownCode)
    );
    assert_eq!(
        accounts
            .device_request(
                &admin,
                &expiring.user_code.to_string(),
                NOW + i64::from(expiring.expires_in)
            )
            .await,
        Err(PeopleError::UnknownCode)
    );
}

#[tokio::test]
async fn a_device_request_for_an_unknown_code_counts_against_the_persons_limit_and_a_known_one_does_not()
 {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let started = harness
        .provider
        .start("ch", None, here(), NOW)
        .await
        .unwrap();
    let code = started.user_code.to_string();

    for _ in 0..4 {
        assert_eq!(
            accounts.device_request(&admin, "BCDF-GHJK", NOW).await,
            Err(PeopleError::UnknownCode)
        );
    }
    for _ in 0..3 {
        assert!(accounts.device_request(&admin, &code, NOW).await.is_ok());
    }
    assert_eq!(
        accounts.device_request(&admin, "BCDF-GHJK", NOW).await,
        Err(PeopleError::UnknownCode)
    );

    assert_eq!(
        accounts.device_request(&admin, &code, NOW).await,
        Err(PeopleError::TooManyAttempts)
    );
}

#[tokio::test]
async fn the_operators_invitation_makes_an_admin_once_within_an_hour_beside_another_admin() {
    // The harness holds an admin already.
    let harness = people().await;
    let store = harness.people.as_ref();
    let used = invite_admin_as_operator(store, "Ada", NOW).await.unwrap();
    let late = invite_admin_as_operator(store, "Bob", NOW).await.unwrap();

    let accepted = harness
        .accounts
        .accept(used.as_str(), NOW + 3_599)
        .await
        .unwrap();
    assert!(accepted.person.admin);
    assert_eq!(accepted.person.name.as_str(), "Ada");
    for token in [&used, &late] {
        assert_eq!(
            harness.accounts.accept(token.as_str(), NOW + 3_600).await,
            Err(PeopleError::UnknownInvitation)
        );
    }
    assert!(matches!(
        invite_admin_as_operator(store, "", NOW).await,
        Err(PeopleError::InvalidName(_))
    ));
}

#[tokio::test]
async fn recovery_codes_are_replaced_only_within_ten_minutes_of_signing_in() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let session = admin(accounts, "10.0.0.1", NOW).await;

    assert_eq!(
        accounts.replace_recovery_codes(&session, NOW + 601).await,
        Err(PeopleError::NotRecent)
    );
    assert!(
        accounts
            .replace_recovery_codes(&session, NOW + 600)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_admin_alone_lists_the_people_by_name() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let mut accepted = Vec::new();
    for name in ["bob", "Zoe", "Ada"] {
        let invitation = accounts.invite(&admin, name, false, NOW).await.unwrap();
        accepted.push(accounts.accept(invitation.as_str(), NOW).await.unwrap());
    }
    accounts
        .suspend(&admin, &accepted[0].person.subject, NOW)
        .await
        .unwrap();

    let listed: Vec<_> = accounts
        .list(&admin, NOW)
        .await
        .unwrap()
        .into_iter()
        .map(|person| (person.name.as_str().to_owned(), person.suspended))
        .collect();

    let expected = [
        ("Ada", false),
        ("Admin", false),
        ("bob", true),
        ("Zoe", false),
    ]
    .map(|(name, suspended)| (name.to_owned(), suspended));
    assert_eq!(listed, expected);
    assert_eq!(
        accounts.list(accepted[1].session.as_str(), NOW).await,
        Err(PeopleError::NotAdmin)
    );
    assert_eq!(
        accounts.list("nobody's", NOW).await,
        Err(PeopleError::NotSignedIn)
    );
}
