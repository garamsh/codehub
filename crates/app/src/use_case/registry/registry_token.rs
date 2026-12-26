//! The registry token driving port, served by the directory, the authorisation decision and the
//! token issuance it is given (ADR 0053).

use std::sync::Arc;

use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::timestamp::rfc3339;
use crate::domain::registry::image::{ImageAction, Scope};
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Decision, Resource,
};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driven::registry::registry_token_issuance::{GrantedEntry, RegistryTokenIssuance};
use crate::port::driving::registry::registry_token::{
    MAX_SCOPES, RegistryToken, RegistryTokenError, RegistryTokenGrant, RegistryTokenRequest,
};
use crate::use_case::organisation::decide_all;

/// How long a token lasts, in seconds.
const LIFETIME: i64 = 300;

/// The driven ports the registry token is built over.
pub struct RegistryTokenAdapters {
    /// Looks repositories up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Signs the token.
    pub issuance: Arc<dyn RegistryTokenIssuance>,
}

/// The token service of one registry: grants a caller what the authorisation decision allows it
/// on the images of the repositories its scopes name.
pub struct RegistryTokenService {
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    issuance: Arc<dyn RegistryTokenIssuance>,
    service: String,
    now: fn() -> i64,
}

impl RegistryTokenService {
    /// The token service of the registry named `service`, over `adapters`, reading the time in
    /// seconds since 1970-01-01T00:00:00Z from `now`.
    pub fn new(adapters: RegistryTokenAdapters, service: String, now: fn() -> i64) -> Self {
        let RegistryTokenAdapters {
            directory,
            authorisation,
            issuance,
        } = adapters;
        Self {
            directory,
            authorisation,
            issuance,
            service,
            now,
        }
    }

    /// The repository `scope` names, where the name is an image's and the directory holds it.
    async fn resource(&self, scope: &Scope) -> Result<Option<Resource>, DirectoryError> {
        let Some(image) = scope.image() else {
            return Ok(None);
        };
        match self
            .directory
            .find_repository(image.organisation(), image.repository())
            .await
        {
            Ok(repository) => Ok(Some(Resource::Repository {
                organisation: image.organisation().clone(),
                name: image.repository().clone(),
                repository,
            })),
            Err(
                DirectoryError::OrganisationNotFound(_) | DirectoryError::RepositoryNotFound(..),
            ) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The decisions of `caller` on `action` over `resources`; none where there is no resource.
    async fn decisions(
        &self,
        caller: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, RegistryTokenError> {
        if resources.is_empty() {
            return Ok(Vec::new());
        }
        decide_all(&*self.authorisation, caller, action, resources)
            .await
            .map_err(RegistryTokenError::Authorisation)
    }
}

#[async_trait::async_trait]
impl RegistryToken for RegistryTokenService {
    async fn issue(
        &self,
        caller: &Caller,
        request: &RegistryTokenRequest,
    ) -> Result<RegistryTokenGrant, RegistryTokenError> {
        if request.service != self.service {
            return Err(RegistryTokenError::WrongService);
        }
        if request.scopes.len() > MAX_SCOPES {
            return Err(RegistryTokenError::TooManyScopes);
        }
        let scopes: Vec<Scope> = request
            .scopes
            .iter()
            .filter_map(|text| Scope::parse(text))
            .collect();
        let mut resources = Vec::new();
        let mut named = Vec::with_capacity(scopes.len());
        for scope in &scopes {
            let resource = self
                .resource(scope)
                .await
                .map_err(RegistryTokenError::Directory)?;
            named.push(resource.map(|resource| {
                resources.push(resource);
                resources.len() - 1
            }));
        }
        let pull = self
            .decisions(caller, Action::ImagePull, &resources)
            .await?;
        let push = self
            .decisions(caller, Action::ImagePush, &resources)
            .await?;
        let allowed =
            |decisions: &[Decision], at: usize| decisions.get(at) == Some(&Decision::Allow);
        let entries: Vec<GrantedEntry> = scopes
            .iter()
            .zip(&named)
            .map(|(scope, at)| {
                let mut actions = Vec::new();
                if let Some(at) = *at {
                    if scope.asks(ImageAction::Pull) && allowed(&pull, at) {
                        actions.push(ImageAction::Pull);
                    }
                    // Deleting is allowed where pushing is (ADR 0073).
                    for action in [ImageAction::Push, ImageAction::Delete] {
                        if scope.asks(action) && allowed(&push, at) {
                            actions.push(action);
                        }
                    }
                }
                GrantedEntry {
                    kind: scope.kind.clone(),
                    name: scope.name.clone(),
                    actions,
                }
            })
            .collect();
        let issued_at = (self.now)();
        // A token issued on a bot's call lives no longer than the bot's token has left (ADR 0102).
        let expires_at = caller
            .act()
            .and_then(|act| act.delegation())
            .and_then(|delegation| i64::try_from(delegation.expires_at()).ok())
            .map_or(issued_at + LIFETIME, |bots| bots.min(issued_at + LIFETIME));
        let issued = self
            .issuance
            .issue(
                caller.principal().identity().subject(),
                &self.service,
                &entries,
                issued_at,
                expires_at,
            )
            .await
            .map_err(RegistryTokenError::Issuance)?;
        Ok(RegistryTokenGrant {
            token: issued.token,
            expires_in: issued.expires_in,
            issued_at: rfc3339(issued_at),
        })
    }
}
