//! The authorization code grant: checking a request and approving it for a subject.

use crate::domain::provider::code_challenge::CodeChallenge;
use crate::domain::provider::grant::AuthorizationCode;
use crate::domain::provider::id::Subject;
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::Secret;
use crate::port::driving::provider::authorization_flow::{
    ApprovalError, Approved, AuthorizationError, AuthorizationFlow, AuthorizationRequest,
    CheckedAuthorization, RedirectError, RedirectedError,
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
        Ok(CheckedAuthorization {
            client_id: client.id().clone(),
            redirect_uri,
            scope,
            challenge,
            state,
        })
    }

    async fn approve(
        &self,
        authorization: CheckedAuthorization,
        subject: Subject,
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
