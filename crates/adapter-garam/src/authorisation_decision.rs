//! The authorisation decision port in garam's `grn` profile of AuthZEN: see the crate
//! documentation for the names on the wire.

use std::sync::Arc;
use std::time::Duration;

use app::domain::organisation::actor::Actor;
use app::domain::organisation::principal::Caller;
use app::domain::store::path::Path;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use authzen_client::{Asked, AuthzenClient, Evaluation};
use oauth_client::{PinnedCa, TokenClient};
use serde_json::{Value, json};

/// Authorisation by garam's decision point: AuthZEN 1.0 in the `grn` profile (ADR 0043), sent
/// through an [`AuthzenClient`].
pub struct GrnAuthorisationDecision {
    client: AuthzenClient,
}

impl GrnAuthorisationDecision {
    /// An adapter that evaluates at `<base_url>/access/v1/evaluation` and reads the decision
    /// point's metadata at `<base_url>/.well-known/authzen-configuration`, with the bearer tokens
    /// of `tokens`, trusting only `ca` where given.
    ///
    /// # Errors
    ///
    /// [`AuthorisationError::Backend`] where the HTTP client cannot be built.
    pub fn new(
        base_url: &str,
        tokens: Arc<TokenClient>,
        ca: Option<&PinnedCa>,
        timeout: Duration,
    ) -> Result<Self, AuthorisationError> {
        AuthzenClient::new(base_url, tokens, ca, timeout)
            .map(|client| Self { client })
            .map_err(AuthorisationError::Backend)
    }

    /// The adapter, sending decisions on many resources as one evaluations request where
    /// `enabled` and the decision point's metadata advertises it, and one evaluation per resource
    /// otherwise, which is the default (ADR 0041).
    #[must_use]
    pub fn with_access_evaluations(self, enabled: bool) -> Self {
        Self {
            client: self.client.with_access_evaluations(enabled),
        }
    }

    /// The decisions on `resources`, in order. A resource denied without asking, or whose
    /// organisation's token is refused as `unauthorized_client`, is denied.
    async fn decide_resources(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
        batch: bool,
    ) -> Result<Vec<Decision>, AuthorisationError> {
        let action_value = json!({"name": action_name(action)?});
        let asked = resources
            .iter()
            .map(|resource| {
                evaluation(action, resource, subject.actor()).map(|evaluation| Asked {
                    organisation: organisation_of(resource),
                    evaluation,
                })
            })
            .collect();
        let allowed = self
            .client
            .decide(&subject_value(subject), &action_value, asked, batch)
            .await
            .map_err(AuthorisationError::Backend)?;
        Ok(allowed
            .into_iter()
            .map(|allowed| {
                if allowed {
                    Decision::Allow
                } else {
                    Decision::Deny
                }
            })
            .collect())
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for GrnAuthorisationDecision {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        let decisions = self
            .decide_resources(subject, action, std::slice::from_ref(resource), false)
            .await?;
        Ok(decisions.first().copied().unwrap_or(Decision::Deny))
    }

    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        self.decide_resources(subject, action, resources, true)
            .await
    }
}

/// The subject: the GRN in the token's `sub`, which garam decides for (ADR 0043). What the
/// profile sends for the principal's id is open on issue #437, so the id is not sent yet.
fn subject_value(subject: &Caller) -> Value {
    json!({"type": "grn", "id": subject.principal().identity().subject()})
}

/// The name of `action`; the profile has none for administering members, which external mode
/// never asks (ADR 0030, ADR 0043).
fn action_name(action: Action) -> Result<&'static str, AuthorisationError> {
    action.scope_name().ok_or_else(|| {
        AuthorisationError::Backend(
            "the grn profile has no action for administering members".to_owned(),
        )
    })
}

/// What to ask for `action` on `resource`, or `None` where the path is not valid UTF-8 (ADR 0043)
/// or the resource is a repository's whole contents, whose form the profile does not name yet
/// (ADR 0123, issue #530); either is denied without asking. A path goes as `context.path`, with a read or a write only,
/// and the party acting for the subject as `context.actor` (ADR 0102).
fn evaluation(action: Action, resource: &Resource, actor: Option<&Actor>) -> Option<Evaluation> {
    let path = match resource {
        Resource::Path { path, .. } => Some(utf8_path(path)?),
        Resource::Contents { .. } => return None,
        Resource::Organisation(_) | Resource::Repository { .. } => None,
    };
    let mut context = serde_json::Map::new();
    if let Some(path) = path.filter(|_| matches!(action, Action::Read | Action::Write)) {
        context.insert("path".to_owned(), Value::String(path));
    }
    if let Some(actor) = actor {
        context.insert(
            "actor".to_owned(),
            authzen_client::actor(actor.subject(), actor.issuer()),
        );
    }
    Some(Evaluation {
        resource: resource_value(resource),
        context: (!context.is_empty()).then_some(Value::Object(context)),
    })
}

/// The organisation a resource is in, by whose token it is asked about.
fn organisation_of(resource: &Resource) -> &str {
    match resource {
        Resource::Organisation(organisation)
        | Resource::Repository { organisation, .. }
        | Resource::Path { organisation, .. }
        | Resource::Contents { organisation, .. } => organisation.as_str(),
    }
}

/// The path's components joined by `/`, or `None` where one is not valid UTF-8.
fn utf8_path(path: &Path) -> Option<String> {
    let components = path
        .components()
        .iter()
        .map(|component| std::str::from_utf8(component.as_bytes()).ok())
        .collect::<Option<Vec<_>>>()?;
    Some(components.join("/"))
}

/// An organisation as `grn:root/iam/org/<o>`, and a repository, a path in one or its whole
/// contents, as `grn:<organisation>/codehub/repo/<id>` by its never-reused id.
fn resource_value(resource: &Resource) -> Value {
    let id = match resource {
        Resource::Organisation(organisation) => format!("grn:root/iam/org/{organisation}"),
        Resource::Repository {
            organisation,
            repository,
            ..
        }
        | Resource::Path {
            organisation,
            repository,
            ..
        }
        | Resource::Contents {
            organisation,
            repository,
            ..
        } => format!("grn:{organisation}/codehub/repo/{repository}"),
    };
    json!({"type": "grn", "id": id})
}
