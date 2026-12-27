//! A repository's job secrets, set, replaced, removed and listed under the `secrets` action and
//! never answered back (ADR 0095, ADR 0111), and the job API's route that hands a trusted job its
//! repository's secrets.

use std::sync::Arc;

use app::domain::checks::job::JobId;
use app::domain::checks::secret::{SecretName, SecretValue};
use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, JobBearer, Params, Raw, find, parse};
use crate::problem::Problem;
use crate::source_control::now;

/// A secret's value as it is set. The body's parse error is not answered, since it could quote
/// the value.
#[derive(Deserialize)]
struct SetSecretBody {
    value: String,
}

/// A secret, as it is listed: by its name and when it was set, never its value.
#[derive(Serialize)]
pub struct ListedSecretBody {
    name: String,
    updated_at: Option<i64>,
}

#[derive(Serialize)]
pub struct SecretsBody {
    secrets: Vec<ListedSecretBody>,
}

/// A secret with its value, as the job API hands it to a trusted job.
#[derive(Serialize)]
pub struct JobSecretBody {
    name: String,
    value: String,
}

#[derive(Serialize)]
pub struct JobSecretsBody {
    secrets: Vec<JobSecretBody>,
}

pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<Json<SecretsBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let listed = ports.secrets.list(&caller, repository).await?;
    Ok(Json(SecretsBody {
        secrets: listed
            .into_iter()
            .map(|secret| ListedSecretBody {
                name: secret.name.to_string(),
                updated_at: secret.updated_at,
            })
            .collect(),
    }))
}

pub async fn put(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
    Raw(body): Raw,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: SecretName = parse("secret name", &name)?;
    let body: SetSecretBody = serde_json::from_slice(&body).map_err(|_| {
        Problem::bad_request("the body is not valid: it is a JSON object with a string `value`")
    })?;
    let value = SecretValue::new(body.value)
        .map_err(|error| Problem::bad_request(format!("not a secret's value: {error}")))?;
    ports.secrets.set(&caller, repository, &name, value).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: SecretName = parse("secret name", &name)?;
    ports.secrets.remove(&caller, repository, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Answers a trusted job its repository's secrets, kept by no cache.
pub async fn job_secrets(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
) -> Result<Response, Problem> {
    let secrets = ports
        .job_api
        .secrets(JobId::new(job), &token, now())
        .await?;
    let body = JobSecretsBody {
        secrets: secrets
            .into_iter()
            .map(|(name, value)| JobSecretBody {
                name: name.to_string(),
                value: value.expose().to_owned(),
            })
            .collect(),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}
