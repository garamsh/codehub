//! People through the use cases (ADR 0108, step 2): invitations, recovery codes, sessions and a
//! signed-in person's decision on a device authorization, each with its limits.

#[cfg(test)]
pub mod common;

use common::{ADMIN_CODE, NOW, people};
use login::port::driving::people::accounts::{People, PeopleError};
use login::port::driving::provider::device_flow::DeviceFlow;
use login::port::driving::provider::tokens::{TokenError, TokenRequest, Tokens};
use login::use_case::people::PeopleSettings;

/// A week, the default lifetime of an invitation.
const WEEK: i64 = 7 * 24 * 3_600;

/// The admin's session, signed in with the admin's recovery code from `source` at `now`.
#[cfg(test)]
async fn admin(accounts: &impl People, source: &str, now: i64) -> String {
    accounts
        .recover(ADMIN_CODE, source, now)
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
            .unwrap(),
        Some(accepted.person.clone())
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
        .recover(first.as_str(), "10.0.0.2", NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts.signed_in(session.as_str(), NOW).await.unwrap(),
        Some(ada.person.clone())
    );
    assert_eq!(
        accounts.recover(first.as_str(), "10.0.0.2", NOW).await,
        Err(PeopleError::UnknownCode)
    );

    let replaced = accounts
        .replace_recovery_codes(session.as_str(), NOW)
        .await
        .unwrap();
    assert_eq!(
        accounts.recover(second.as_str(), "10.0.0.2", NOW).await,
        Err(PeopleError::UnknownCode)
    );
    let typed = replaced[0].as_str().to_lowercase().replace('-', " ");
    assert!(accounts.recover(&typed, "10.0.0.2", NOW).await.is_ok());
}

#[tokio::test]
async fn recovery_attempts_are_limited_per_source_until_the_window_passes() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let window = i64::from(PeopleSettings::default().recovery_attempts.window);

    for _ in 0..5 {
        assert_eq!(
            accounts
                .recover("0000-0000-0000-0000", "10.0.0.3", NOW)
                .await,
            Err(PeopleError::UnknownCode)
        );
    }
    assert_eq!(
        accounts.recover(ADMIN_CODE, "10.0.0.3", NOW + 1).await,
        Err(PeopleError::TooManyAttempts)
    );
    assert!(
        accounts
            .recover(ADMIN_CODE, "10.0.0.4", NOW + 1)
            .await
            .is_ok()
    );
    assert_eq!(
        accounts
            .recover("0000-0000-0000-0000", "10.0.0.3", NOW + window)
            .await,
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
        .recover(codes[0].as_str(), "10.0.0.1", NOW)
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
    let approved = provider.start("ch", None, NOW).await.unwrap();
    let denied = provider.start("ch", None, NOW).await.unwrap();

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
async fn user_code_attempts_are_limited_per_person_and_a_success_forgets_them() {
    let harness = people().await;
    let accounts = &harness.accounts;
    let provider = &harness.provider;
    let admin = admin(accounts, "10.0.0.1", NOW).await;
    let first = provider.start("ch", None, NOW).await.unwrap();
    let second = provider.start("ch", None, NOW).await.unwrap();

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
    for _ in 0..5 {
        assert_eq!(
            accounts.decide_device(&admin, "BCDF-GHJK", true, NOW).await,
            Err(PeopleError::UnknownCode)
        );
    }
    assert_eq!(
        accounts
            .decide_device(&admin, &second.user_code.to_string(), true, NOW)
            .await,
        Err(PeopleError::TooManyAttempts)
    );
}

#[tokio::test]
async fn a_recovery_that_succeeds_forgets_its_sources_failed_attempts() {
    let harness = people().await;
    let accounts = &harness.accounts;

    for _ in 0..4 {
        assert_eq!(
            accounts
                .recover("0000-0000-0000-0000", "10.0.0.6", NOW)
                .await,
            Err(PeopleError::UnknownCode)
        );
    }
    assert!(accounts.recover(ADMIN_CODE, "10.0.0.6", NOW).await.is_ok());
    for _ in 0..5 {
        assert_eq!(
            accounts
                .recover("0000-0000-0000-0000", "10.0.0.6", NOW)
                .await,
            Err(PeopleError::UnknownCode)
        );
    }
}
