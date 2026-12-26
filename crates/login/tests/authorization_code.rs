//! The authorization code grant with PKCE (RFC 6749, section 4.1; RFC 7636), through the
//! provider's ports: the request's check, the approval and the code's redemption.

#[cfg(test)]
pub mod common;

use common::{
    CHALLENGE, INTROSPECTION, NOW, REDIRECT_URI, Slip, VERIFIER, harness, harness_with, subject,
};
use login::port::driving::provider::authorization_flow::{
    AuthorizationError, AuthorizationFlow, AuthorizationRequest, RedirectError,
};
use login::port::driving::provider::introspection::{Introspected, Introspection};
use login::port::driving::provider::tokens::{TokenError, TokenRequest, Tokens};
use login::use_case::provider::Provider;

/// A valid request of `web` asking for `openid`, with state `xyz`.
#[cfg(test)]
fn request() -> AuthorizationRequest<'static> {
    AuthorizationRequest {
        response_type: Some("code"),
        client_id: Some("web"),
        redirect_uri: Some(REDIRECT_URI),
        scope: Some("openid"),
        state: Some("xyz"),
        code_challenge: Some(CHALLENGE),
        code_challenge_method: Some("S256"),
    }
}

/// The code `provider` sends `web` once `request()` is approved for subject 1 at [`NOW`].
#[cfg(test)]
async fn approved_code(provider: &Provider) -> String {
    let checked = provider.check(&request()).unwrap();
    let approved = provider.approve(checked, subject(1), NOW).await.unwrap();
    assert_eq!(approved.redirect_uri.as_str(), REDIRECT_URI);
    assert_eq!(approved.state.as_deref(), Some("xyz"));
    approved.code.as_str().to_owned()
}

/// The token request of `client_id` redeeming `code` with `verifier` at `redirect_uri`.
#[cfg(test)]
fn redeem<'a>(
    client_id: &'a str,
    code: &'a str,
    redirect_uri: &'a str,
    verifier: &'a str,
) -> TokenRequest<'a> {
    TokenRequest::AuthorizationCode {
        client_id: Some(client_id),
        code: Some(code),
        redirect_uri: Some(redirect_uri),
        code_verifier: Some(verifier),
    }
}

#[tokio::test]
async fn an_approved_code_is_redeemed_once_for_a_token_naming_the_subject() {
    let harness = harness();
    let provider = &harness.provider;
    let code = approved_code(provider).await;

    let answer = provider
        .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW + 1)
        .await
        .unwrap();
    assert_eq!(answer.scope.to_string(), "openid");
    let signed = harness.signing.signed();
    assert_eq!(signed.len(), 1);
    assert!(
        signed
            .iter()
            .all(|claims| claims.subject == subject(1) && claims.client_id.as_str() == "web")
    );

    assert_eq!(
        provider
            .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW + 2)
            .await,
        Err(TokenError::InvalidGrant)
    );
}

/// Whether `token` introspects as active at `now`.
#[cfg(test)]
async fn is_active(provider: &Provider, token: &str, now: i64) -> bool {
    let introspected = provider
        .introspect(INTROSPECTION.0, INTROSPECTION.1, token, now)
        .await
        .unwrap();
    matches!(introspected, Introspected::Active(_))
}

#[tokio::test]
async fn a_code_presented_again_revokes_the_grant_it_was_redeemed_for() {
    let harness = harness();
    let provider = &harness.provider;
    let code = approved_code(provider).await;
    let answer = provider
        .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW + 1)
        .await
        .unwrap();
    assert!(is_active(provider, &answer.access_token, NOW + 1).await);

    assert_eq!(
        provider
            .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW + 2)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(!is_active(provider, &answer.access_token, NOW + 2).await);
}

#[tokio::test]
async fn a_code_presented_again_while_it_is_being_redeemed_issues_nothing() {
    let harness = harness_with(Slip::CodePresentedAgain);
    let provider = &harness.provider;
    let code = approved_code(provider).await;

    assert_eq!(
        provider
            .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW + 1)
            .await,
        Err(TokenError::InvalidGrant)
    );
}

#[tokio::test]
async fn a_verifier_that_does_not_meet_the_challenge_redeems_nothing() {
    let harness = harness();
    let provider = &harness.provider;
    let wrong = approved_code(provider).await;
    let right = approved_code(provider).await;

    assert_eq!(
        provider
            .exchange(
                redeem(
                    "web",
                    &wrong,
                    REDIRECT_URI,
                    "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl"
                ),
                NOW
            )
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(
        provider
            .exchange(redeem("web", &right, REDIRECT_URI, VERIFIER), NOW)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_code_redeemed_by_another_client_at_another_uri_or_late_is_an_invalid_grant() {
    let harness = harness();
    let provider = &harness.provider;
    let by_other = approved_code(provider).await;
    let elsewhere = approved_code(provider).await;
    let late = approved_code(provider).await;
    let in_time = approved_code(provider).await;

    let refused = [
        provider
            .exchange(redeem("other-web", &by_other, REDIRECT_URI, VERIFIER), NOW)
            .await,
        provider
            .exchange(
                redeem("web", &elsewhere, "https://app.example.com/other", VERIFIER),
                NOW,
            )
            .await,
        provider
            .exchange(redeem("web", &late, REDIRECT_URI, VERIFIER), NOW + 60)
            .await,
    ];
    assert!(
        refused
            .iter()
            .all(|answer| *answer == Err(TokenError::InvalidGrant))
    );
    assert!(
        provider
            .exchange(redeem("web", &in_time, REDIRECT_URI, VERIFIER), NOW + 59)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_request_without_an_s256_challenge_is_refused_at_its_redirect_uri() {
    let harness = harness();
    let provider = &harness.provider;
    assert!(provider.check(&request()).is_ok());

    for (challenge, method, description) in [
        (None, Some("S256"), "code_challenge is required"),
        (
            Some(CHALLENGE),
            Some("plain"),
            "code_challenge_method must be S256",
        ),
        (Some(CHALLENGE), None, "code_challenge_method must be S256"),
    ] {
        let refused = provider.check(&AuthorizationRequest {
            code_challenge: challenge,
            code_challenge_method: method,
            ..request()
        });
        let Err(AuthorizationError::Redirect(redirected)) = refused else {
            panic!("refused at the redirect URI: {refused:?}");
        };
        assert_eq!(redirected.redirect_uri.as_str(), REDIRECT_URI);
        assert_eq!(redirected.state.as_deref(), Some("xyz"));
        assert_eq!(redirected.error, RedirectError::InvalidRequest(description));
    }
}

#[tokio::test]
async fn an_unknown_client_or_redirect_uri_is_never_redirected_to() {
    let harness = harness();
    let provider = &harness.provider;

    assert_eq!(
        provider.check(&AuthorizationRequest {
            client_id: Some("nobody"),
            ..request()
        }),
        Err(AuthorizationError::UnknownClient)
    );
    assert_eq!(
        provider.check(&AuthorizationRequest {
            redirect_uri: Some("https://evil.example.com/callback"),
            ..request()
        }),
        Err(AuthorizationError::InvalidRedirectUri)
    );
    assert_eq!(
        provider.check(&AuthorizationRequest {
            redirect_uri: None,
            ..request()
        }),
        Err(AuthorizationError::InvalidRedirectUri)
    );
    assert_eq!(
        provider.check(&AuthorizationRequest {
            client_id: Some("ch"),
            ..request()
        }),
        Err(AuthorizationError::InvalidRedirectUri)
    );
}

#[tokio::test]
async fn another_response_type_or_an_unknown_scope_is_refused_at_the_redirect_uri() {
    let harness = harness();
    let provider = &harness.provider;

    let refusal = |request: AuthorizationRequest<'_>| match provider.check(&request) {
        Err(AuthorizationError::Redirect(redirected)) => Some(redirected.error),
        _ => None,
    };
    assert_eq!(
        refusal(AuthorizationRequest {
            response_type: Some("token"),
            ..request()
        }),
        Some(RedirectError::UnsupportedResponseType)
    );
    assert_eq!(
        refusal(AuthorizationRequest {
            response_type: None,
            ..request()
        }),
        Some(RedirectError::InvalidRequest("response_type is required"))
    );
    assert_eq!(
        refusal(AuthorizationRequest {
            scope: Some("openid email"),
            ..request()
        }),
        Some(RedirectError::InvalidScope)
    );
    assert_eq!(refusal(request()), None);
}

#[tokio::test]
async fn a_token_request_missing_a_parameter_or_naming_an_unknown_client_is_refused() {
    let harness = harness();
    let provider = &harness.provider;
    let code = approved_code(provider).await;

    let missing_verifier = TokenRequest::AuthorizationCode {
        client_id: Some("web"),
        code: Some(&code),
        redirect_uri: Some(REDIRECT_URI),
        code_verifier: None,
    };
    assert_eq!(
        provider.exchange(missing_verifier, NOW).await,
        Err(TokenError::InvalidRequest("code_verifier is required"))
    );
    assert_eq!(
        provider
            .exchange(redeem("nobody", &code, REDIRECT_URI, VERIFIER), NOW)
            .await,
        Err(TokenError::InvalidClient)
    );
    assert_eq!(
        provider
            .exchange(redeem("ch", &code, REDIRECT_URI, VERIFIER), NOW)
            .await,
        Err(TokenError::UnauthorizedClient)
    );
    // None of the refusals above used the code up.
    assert!(
        provider
            .exchange(redeem("web", &code, REDIRECT_URI, VERIFIER), NOW)
            .await
            .is_ok()
    );
}
