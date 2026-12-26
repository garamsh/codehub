//! A client of the OpenID AuthZEN Authorization API 1.0: it sends Access Evaluation requests,
//! and Access Evaluations requests where it is enabled for them and the decision point offers
//! them (ADR 0038, ADR 0041), with the bearer tokens of an [`oauth_client::TokenClient`] (ADR 0030,
//! ADR 0042). It speaks JSON and no profile: what names the subject, the action and each resource
//! is the adapter's that uses it, so that the AuthZEN adapter's plain profile and garam's `grn`
//! profile share one client (ADR 0106).
//!
//! An evaluation is `POST <base>/access/v1/evaluation`, JSON, authenticated with
//! `Authorization: Bearer <token>`, answered with `{"decision": <bool>, ...}`. Only where
//! [`AuthzenClient::with_access_evaluations`] enables it, on the first decision on many resources
//! the client reads `GET <base>/.well-known/authzen-configuration`; where it names
//! `access_evaluations_endpoint`, the decisions are one `POST` there, with the shared `subject`
//! and `action` at the top level and `"evaluations": [{"resource": ..., "context": ...}]`,
//! answered with `{"evaluations": [{"decision": <bool>}, ...]}` in the same order; otherwise one
//! evaluation each. A failed read of the metadata is read again on the next call, and an answer
//! with a different number of decisions than resources is a failure.
//!
//! Where the token client holds one token per organisation, the resources of a call are grouped
//! by the organisation each is asked for, each group is decided with its organisation's token,
//! the groups are sent one after another, and the answers keep the order of the call. A token the
//! decision point rejects with 401 is obtained again once. Where the token endpoint refuses an
//! organisation's client as `unauthorized_client`, every resource of that organisation is denied;
//! every other failure is an error, which names the action asked and what failed: the endpoint and
//! the status it answered, or why the request did not reach it. Decisions are never cached.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oauth_client::{PinnedCa, TokenClient, TokenError, http_client};
use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// A client of one AuthZEN decision point. A decision is one evaluation request, and decisions
/// on many resources are one evaluations request where the client is enabled for it and the
/// decision point's metadata advertises it, read on first use (ADR 0041); the bearer token is
/// held by the token client, the decision never.
pub struct AuthzenClient {
    http: reqwest::Client,
    metadata_endpoint: String,
    evaluation_endpoint: String,
    /// `access_evaluations_endpoint` of the metadata once it has been read successfully, `None`
    /// inside where the metadata does not advertise it.
    evaluations_endpoint: Mutex<Option<Option<String>>>,
    /// Whether decisions on many resources may be one evaluations request (ADR 0041).
    access_evaluations: bool,
    tokens: Arc<TokenClient>,
}

/// What is asked of one resource: the resource as the profile names it, and the context that goes
/// with it.
pub struct Evaluation {
    /// The AuthZEN resource.
    pub resource: Value,
    /// The AuthZEN context, where the profile sends one.
    pub context: Option<Value>,
}

/// The party acting for the subject as both profiles send it in an evaluation's context, under
/// `actor`: `{"type": "bot", "id": <subject>, "properties": {"iss": <issuer>}}`, the actor's
/// subject and issuer as its token's outermost `act` names them (ADR 0102).
#[must_use]
pub fn actor(subject: &str, issuer: &str) -> Value {
    json!({"type": "bot", "id": subject, "properties": {"iss": issuer}})
}

/// One resource of a call: the organisation whose token asks for it, and what is asked. Where
/// the token client holds one token for every organisation, the organisation is not read.
pub struct Asked<'a> {
    /// The organisation the resource is in.
    pub organisation: &'a str,
    /// What is asked of it.
    pub evaluation: Evaluation,
}

/// The member of an evaluation response (AuthZEN 1.0 §6.2) the client reads.
#[derive(Deserialize)]
struct Evaluated {
    decision: bool,
}

/// The member of an evaluations response (AuthZEN 1.0 §7.2) the client reads.
#[derive(Deserialize)]
struct Evaluations {
    evaluations: Vec<Evaluated>,
}

/// The member of the decision point's metadata (AuthZEN 1.0 §9) the client reads.
#[derive(Deserialize)]
struct Metadata {
    access_evaluations_endpoint: Option<String>,
}

/// What the decision point answered one request.
enum Answer<T> {
    Decided(T),
    Unauthorised,
}

impl Evaluation {
    /// The body of an evaluation request (AuthZEN 1.0 §6.1).
    fn request(&self, subject: &Value, action: &Value) -> Value {
        let mut body = json!({"subject": subject, "action": action, "resource": self.resource});
        if let (Some(context), Some(members)) = (&self.context, body.as_object_mut()) {
            members.insert("context".to_owned(), context.clone());
        }
        body
    }

    /// An entry of an evaluations request (AuthZEN 1.0 §7.1), whose context is its own.
    fn entry(&self) -> Value {
        let mut entry = json!({"resource": self.resource});
        if let (Some(context), Some(members)) = (&self.context, entry.as_object_mut()) {
            members.insert("context".to_owned(), context.clone());
        }
        entry
    }
}

impl AuthzenClient {
    /// A client that evaluates at `<base_url>/access/v1/evaluation` and reads the decision
    /// point's metadata at `<base_url>/.well-known/authzen-configuration`, with the bearer tokens
    /// of `tokens`, trusting only `ca` where given, each request taking at most `timeout`.
    ///
    /// # Errors
    ///
    /// A description where the HTTP client cannot be built.
    pub fn new(
        base_url: &str,
        tokens: Arc<TokenClient>,
        ca: Option<&PinnedCa>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let http = http_client(ca, timeout)?;
        let base_url = base_url.trim_end_matches('/');
        Ok(Self {
            http,
            metadata_endpoint: format!("{base_url}/.well-known/authzen-configuration"),
            evaluation_endpoint: format!("{base_url}/access/v1/evaluation"),
            evaluations_endpoint: Mutex::new(None),
            access_evaluations: false,
            tokens,
        })
    }

    /// The client, sending decisions on many resources as one evaluations request where `enabled`
    /// and the decision point's metadata advertises it, and one evaluation per resource otherwise,
    /// which is the default. Enable it only for a decision point that decides each evaluation by
    /// its own resource properties (ADR 0041).
    #[must_use]
    pub const fn with_access_evaluations(mut self, enabled: bool) -> Self {
        self.access_evaluations = enabled;
        self
    }

    /// Whether `subject` may take `action` on each of `asked`, in order: `true` to allow. A
    /// resource given as `None` is denied without asking, as is each of an organisation whose
    /// client the token endpoint refuses as `unauthorized_client`. Where `batch`, the resources
    /// of one organisation are one evaluations request where the client is enabled for it and
    /// the decision point offers it.
    ///
    /// # Errors
    ///
    /// A description where a decision could not be made; no decision is returned then.
    pub async fn decide(
        &self,
        subject: &Value,
        action: &Value,
        asked: Vec<Option<Asked<'_>>>,
        batch: bool,
    ) -> Result<Vec<bool>, String> {
        let mut decisions = vec![false; asked.len()];
        // The resources to ask about, grouped by the organisation whose token asks for them, in
        // the order the organisations first appear; where one token serves all, one group.
        let mut groups: Vec<(&str, Vec<usize>, Vec<Evaluation>)> = Vec::new();
        for (index, one) in asked.into_iter().enumerate() {
            let Some(Asked {
                organisation,
                evaluation,
            }) = one
            else {
                continue;
            };
            let organisation = if self.tokens.binds_organisation() {
                organisation
            } else {
                ""
            };
            match groups.iter_mut().find(|(name, ..)| *name == organisation) {
                Some((_, indexes, evaluations)) => {
                    indexes.push(index);
                    evaluations.push(evaluation);
                }
                None => groups.push((organisation, vec![index], vec![evaluation])),
            }
        }
        for (organisation, indexes, evaluations) in groups {
            let answers = self
                .decide_group(subject, action, organisation, &evaluations, batch)
                .await
                .map_err(|error| format!("deciding {}: {error}", name_of(action)))?;
            for (index, answer) in indexes.into_iter().zip(answers.into_iter().flatten()) {
                if let Some(decision) = decisions.get_mut(index) {
                    *decision = answer;
                }
            }
        }
        Ok(decisions)
    }

    /// The evaluations endpoint the metadata advertises, or none. The metadata is read on first
    /// use and kept once read; a failed read is tried again by the next call.
    async fn evaluations_endpoint(&self) -> Result<Option<String>, String> {
        let held = self
            .evaluations_endpoint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(endpoint) = held {
            return Ok(endpoint);
        }
        let metadata: Metadata = self
            .http
            .get(&self.metadata_endpoint)
            .send()
            .await
            .map_err(failure)?
            .error_for_status()
            .map_err(failure)?
            .json()
            .await
            .map_err(failure)?;
        *self
            .evaluations_endpoint
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some(metadata.access_evaluations_endpoint.clone());
        Ok(metadata.access_evaluations_endpoint)
    }

    async fn post<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        bearer: &str,
        body: &Value,
    ) -> Result<Answer<T>, String> {
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(bearer)
            .json(body)
            .send()
            .await
            .map_err(failure)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Ok(Answer::Unauthorised);
        }
        let answer = response
            .error_for_status()
            .map_err(failure)?
            .json()
            .await
            .map_err(failure)?;
        Ok(Answer::Decided(answer))
    }

    /// The answer to `body` posted to `endpoint` with `organisation`'s token; where the token is
    /// refused, another is obtained and the request is sent once more. `None` where the token
    /// endpoint refuses the client for the organisation, which denies (ADR 0043).
    async fn ask<T: DeserializeOwned>(
        &self,
        organisation: &str,
        endpoint: &str,
        body: &Value,
    ) -> Result<Option<T>, String> {
        let token = match self.tokens.token(organisation).await {
            Ok(token) => token,
            Err(error) => return self.refusal(error),
        };
        if let Answer::Decided(answer) = self.post(endpoint, token.as_str(), body).await? {
            return Ok(Some(answer));
        }
        let token = match self.tokens.renewed(organisation, &token).await {
            Ok(token) => token,
            Err(error) => return self.refusal(error),
        };
        match self.post(endpoint, token.as_str(), body).await? {
            Answer::Decided(answer) => Ok(Some(answer)),
            Answer::Unauthorised => {
                Err("the decision point refused a newly obtained bearer token".to_owned())
            }
        }
    }

    /// What a failure to obtain a token comes to: no answer where the endpoint refuses a client
    /// that is one per organisation as `unauthorized_client`, and a failure otherwise.
    fn refusal<T>(&self, error: TokenError) -> Result<Option<T>, String> {
        match error {
            TokenError::UnauthorizedClient if self.tokens.binds_organisation() => Ok(None),
            TokenError::UnauthorizedClient | TokenError::Failed(_) => Err(error.to_string()),
        }
    }

    /// The decisions on `evaluations`, all for `organisation`, in order: one evaluations request
    /// where `batch` and the decision point offers it, one evaluation request each otherwise.
    /// `None` where the token endpoint refuses the client for the organisation.
    async fn decide_group(
        &self,
        subject: &Value,
        action: &Value,
        organisation: &str,
        evaluations: &[Evaluation],
        batch: bool,
    ) -> Result<Option<Vec<bool>>, String> {
        let endpoint = if batch && self.access_evaluations {
            self.evaluations_endpoint().await?
        } else {
            None
        };
        let Some(endpoint) = endpoint else {
            let mut decisions = Vec::with_capacity(evaluations.len());
            for evaluation in evaluations {
                let body = evaluation.request(subject, action);
                let answer: Option<Evaluated> = self
                    .ask(organisation, &self.evaluation_endpoint, &body)
                    .await?;
                let Some(answer) = answer else {
                    return Ok(None);
                };
                decisions.push(answer.decision);
            }
            return Ok(Some(decisions));
        };
        let body = json!({
            "subject": subject,
            "action": action,
            "evaluations": evaluations.iter().map(Evaluation::entry).collect::<Vec<_>>(),
        });
        let answer: Option<Evaluations> = self.ask(organisation, &endpoint, &body).await?;
        let Some(answer) = answer else {
            return Ok(None);
        };
        if answer.evaluations.len() != evaluations.len() {
            return Err(format!(
                "the decision point answered {} decisions for {} resources",
                answer.evaluations.len(),
                evaluations.len()
            ));
        }
        Ok(Some(
            answer
                .evaluations
                .into_iter()
                .map(|evaluated| evaluated.decision)
                .collect(),
        ))
    }
}

/// The action's name, as the profile sends it, or the whole action where it has none.
fn name_of(action: &Value) -> String {
    action
        .get("name")
        .and_then(Value::as_str)
        .map_or_else(|| action.to_string(), ToOwned::to_owned)
}

/// `error` with its sources, which name why a request did not reach the decision point.
fn failure(error: reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}
