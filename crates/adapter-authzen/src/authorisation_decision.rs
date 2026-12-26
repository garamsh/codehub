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

/// Authorisation by an AuthZEN 1.0 decision point in the plain profile: the application's terms
/// as ADR 0030 names them, sent through an [`AuthzenClient`].
pub struct AuthzenAuthorisationDecision {
    client: AuthzenClient,
}

impl AuthzenAuthorisationDecision {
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
    /// otherwise, which is the default. Enable it only for a decision point that decides each
    /// evaluation by its own resource properties (ADR 0041).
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
        let action = json!({"name": action_name(action)});
        let asked = resources
            .iter()
            .map(|resource| {
                evaluation(resource, subject.actor()).map(|evaluation| Asked {
                    organisation: organisation_of(resource),
                    evaluation,
                })
            })
            .collect();
        let allowed = self
            .client
            .decide(&subject_value(subject), &action, asked, batch)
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
impl AuthorisationDecision for AuthzenAuthorisationDecision {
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

/// The subject: the identity the principal is known by, as before principals had ids. What an
/// AuthZEN subject's id is, now that principals have ids, is open on issue #437, so the id is not
/// sent yet.
fn subject_value(subject: &Caller) -> Value {
    let identity = subject.principal().identity();
    json!({
        "type": "principal",
        "id": identity.subject(),
        "properties": {"issuer": identity.issuer()},
    })
}

/// The name of `action` (ADR 0030).
const fn action_name(action: Action) -> &'static str {
    match action {
        Action::CreateOrganisation => "create_organisation",
        Action::CreateRepository => "create_repository",
        Action::AdministerMembers => "administer_members",
        Action::AdministerRunners => "administer_runners",
        Action::Read => "read",
        Action::Write => "write",
        Action::Run => "run",
        Action::ImagePull => "image_pull",
        Action::ImagePush => "image_push",
        Action::DeleteOrganisation => "delete_organisation",
        Action::DeleteRepository => "delete_repository",
        Action::Release => "release",
        Action::Propose => "propose",
        Action::Secrets => "secrets",
    }
}

/// What to ask of `resource`, or `None` where its path is not valid UTF-8 (ADR 0043) or it is a
/// repository's whole contents, whose form the profile does not name yet (ADR 0123, issue #530);
/// either is denied without asking. The party acting for the subject goes as `context.actor`
/// (ADR 0102).
fn evaluation(resource: &Resource, actor: Option<&Actor>) -> Option<Evaluation> {
    let path = match resource {
        Resource::Path { path, .. } => Some(utf8_path(path)?),
        Resource::Contents { .. } => return None,
        Resource::Organisation(_) | Resource::Repository { .. } => None,
    };
    Some(Evaluation {
        resource: resource_value(resource, path),
        context: actor
            .map(|actor| json!({"actor": authzen_client::actor(actor.subject(), actor.issuer())})),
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

fn resource_value(resource: &Resource, path: Option<String>) -> Value {
    match resource {
        Resource::Organisation(organisation) => {
            json!({"type": "organisation", "id": organisation.as_str()})
        }
        Resource::Repository {
            organisation, name, ..
        }
        | Resource::Path {
            organisation, name, ..
        }
        | Resource::Contents {
            organisation, name, ..
        } => {
            let mut properties = json!({
                "organisation": organisation.as_str(),
                "repository": name.as_str(),
            });
            if let (Some(path), Some(members)) = (path, properties.as_object_mut()) {
                members.insert("path".to_owned(), Value::String(path));
            }
            json!({
                "type": "repository",
                "id": format!("{organisation}/{name}"),
                "properties": properties,
            })
        }
    }
}
