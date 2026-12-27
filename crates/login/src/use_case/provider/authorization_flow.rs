//! The authorization code grant: checking a request and approving it for a subject.

use crate::domain::provider::code_challenge::CodeChallenge;
use crate::domain::provider::grant::AuthorizationCode;
use crate::domain::provider::id::Subject;
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::Secret;
use crate::port::driving::provider::authorization_flow::{
    ApprovalError, Approved, AuthorizationError, AuthorizationFlow, AuthorizationRequest,
    CheckedAuthorization, Prompt, RedirectError, RedirectedError,
};
use crate::use_case::provider::{Provider, random};

#[async_trait::async_trait]
impl AuthorizationFlow for Provider {
    fn check(
        &self,
        request: &AuthorizationRequest<'_>,
    ) -> Result<CheckedAuthorization, AuthorizationError> {
        let client = request
            .client_id
            .and_then(|id| self.settings.clients.get(id))
            .ok_or(AuthorizationError::UnknownClient)?;
        let redirect_uri = request
            .redirect_uri
            .and_then(|uri| client.redirect_uri(uri))
            .ok_or(AuthorizationError::InvalidRedirectUri)?
            .clone();
        let state = request.state.map(str::to_owned);
        let refuse = |error| {
            AuthorizationError::Redirect(RedirectedError {
                redirect_uri: redirect_uri.clone(),
                state: state.clone(),
                error,
            })
        };
        if request.request.is_some() {
            return Err(refuse(RedirectError::RequestNotSupported));
        }
        if request.request_uri.is_some() {
            return Err(refuse(RedirectError::RequestUriNotSupported));
        }
        if request.response_mode.is_some_and(|mode| mode != "query") {
            return Err(refuse(RedirectError::InvalidRequest(
                "response_mode is query",
            )));
        }
        match request.response_type {
            Some("code") => {}
            Some(_) => return Err(refuse(RedirectError::UnsupportedResponseType)),
            None => {
                return Err(refuse(RedirectError::InvalidRequest(
                    "response_type is required",
                )));
            }
        }
        let scope: Scope = request
            .scope
            .unwrap_or_default()
            .parse()
            .map_err(|_| refuse(RedirectError::InvalidScope))?;
        let challenge =
            CodeChallenge::from_request(request.code_challenge, request.code_challenge_method)
                .map_err(|error| refuse(RedirectError::InvalidRequest(error.description())))?;
        // The store keeps the nonce as text, which holds no NUL.
        if request
            .nonce
            .is_some_and(|nonce| nonce.chars().any(char::is_control))
        {
            return Err(refuse(RedirectError::InvalidRequest(
                "nonce holds a control character",
            )));
        }
        let prompt = Prompt::from_request(request.prompt)
            .map_err(|description| refuse(RedirectError::InvalidRequest(description)))?;
        let max_age = request
            .max_age
            .map(str::parse)
            .transpose()
            .map_err(|_| refuse(RedirectError::InvalidRequest("max_age is seconds")))?;
        Ok(CheckedAuthorization {
            client_id: client.id().clone(),
            redirect_uri,
            scope,
            challenge,
            state,
            nonce: request.nonce.map(str::to_owned),
            prompt,
            max_age,
        })
    }

    async fn approve(
        &self,
        authorization: CheckedAuthorization,
        subject: Subject,
        authenticated_at: Option<i64>,
        now: i64,
    ) -> Result<Approved, ApprovalError> {
        let code = Secret::from_random(random().ok_or(ApprovalError::Entropy)?);
        let kept = AuthorizationCode {
            code: code.hash(),
            client_id: authorization.client_id,
            redirect_uri: authorization.redirect_uri.clone(),
            challenge: authorization.challenge,
            scope: authorization.scope,
            subject,
            nonce: authorization.nonce,
            authenticated_at,
            expires_at: now + i64::from(self.settings.lifetimes.authorization_code),
        };
        self.store
            .put_authorization_code(&kept, now)
            .await
            .map_err(ApprovalError::Store)?;
        Ok(Approved {
            redirect_uri: authorization.redirect_uri,
            code,
            state: authorization.state,
        })
    }
}
