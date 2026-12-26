//! What the handlers take from a request: the caller, the path parameters, the query and the
//! JSON body, each parsed at this boundary into the application's types.

use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;

use app::domain::checks::job_token::JobToken;
use app::domain::organisation::credential::{Credential, Presentation};
use app::domain::organisation::principal::{Caller, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::organisation::spiffe::SpiffeId;
use app::domain::store::path::{Path, Prefix};
use axum::body::{Bytes, HttpBody};
use axum::extract::{FromRequest, FromRequestParts, Query, Request};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use futures_util::StreamExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::problem::Problem;
use crate::{ApiState, dpop};

/// The caller the request's bearer token identifies, once the caller's rate limit admits the
/// request (ADR 0055).
pub struct Authenticated(pub Caller);

impl FromRequestParts<Arc<ApiState>> for Authenticated {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, ports: &Arc<ApiState>) -> Result<Self, Problem> {
        let caller = authenticate(parts, ports).await?;
        ports
            .limits
            .rate
            .admit(&caller.principal().id())
            .await
            .map_err(Problem::rate_limited)?;
        Ok(Self(caller))
    }
}

/// The SPIFFE ID of the X.509-SVID the request's connection presented, which the composition
/// site's mTLS listener verified and put in the request's extensions (ADR 0093). Only the
/// composition site puts it there: nothing a client sends does.
#[derive(Clone, Debug)]
pub struct Workload(pub SpiffeId);

/// The runner the request's connection or bearer token identifies: the workload its client
/// certificate names, where the mTLS listener marked it with one, and otherwise its bearer token,
/// unless the server takes runners over mTLS only (issue #436). A runner is not rate limited: the
/// server sets how often it calls (ADR 0055).
pub struct AuthenticatedRunner(pub Caller);

impl FromRequestParts<Arc<ApiState>> for AuthenticatedRunner {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, ports: &Arc<ApiState>) -> Result<Self, Problem> {
        if let Some(Workload(id)) = parts.extensions.get::<Workload>() {
            return Ok(Self(ports.authentication.authenticate_workload(id).await?));
        }
        if !ports.settings.bearer {
            return Err(Problem::unauthorised(
                "this server takes runners over SPIFFE mTLS only, on its mTLS port",
            ));
        }
        authenticate(parts, ports).await.map(Self)
    }
}

/// The job token the request presents, which only the job API's routes take. It identifies no
/// caller; whether it is good for the job is the application's to say. Not rate limited, as a
/// runner is not.
pub struct JobBearer(pub JobToken);

impl<S: Send + Sync> FromRequestParts<S> for JobBearer {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Problem> {
        bearer(parts).map(|token| Self(JobToken::presented(token)))
    }
}

/// The text of the request's bearer token, which only the job API's routes take.
fn bearer(parts: &Parts) -> Result<&str, Problem> {
    let header = parts
        .headers
        .get(header::AUTHORIZATION)
        .ok_or_else(|| Problem::unauthorised("a bearer token is required"))?;
    header
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token)
        .ok_or_else(|| Problem::unauthorised("the authorization header is not a bearer token"))
}

/// The credential the request presents: a bearer token, or a token sent under the `DPoP` scheme
/// with the one DPoP proof that goes with it, checked against the request (RFC 9449 §7.1).
fn presentation(parts: &Parts, ports: &ApiState) -> Result<Presentation, Problem> {
    let (scheme, token) = parts
        .headers
        .get(header::AUTHORIZATION)
        .ok_or_else(|| Problem::unauthorised("a bearer token is required"))?
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .ok_or_else(|| Problem::unauthorised("the authorization header is not a bearer token"))?;
    let bearer = scheme.eq_ignore_ascii_case("bearer");
    if !bearer && !scheme.eq_ignore_ascii_case("dpop") {
        return Err(Problem::unauthorised(
            "the authorization header is not a bearer token",
        ));
    }
    let credential: Credential = token
        .parse()
        .map_err(|_| Problem::unauthorised("the bearer token is empty"))?;
    if bearer {
        return Ok(Presentation::bearer(credential));
    }
    let mut proofs = parts.headers.get_all(DPOP).iter();
    let (Some(proof), None) = (proofs.next(), proofs.next()) else {
        return Err(Problem::unauthorised(
            "a token sent under DPoP goes with exactly one DPoP proof",
        ));
    };
    let target = dpop::Target {
        method: parts.method.as_str(),
        public_url: ports.public_url.as_deref(),
        path: parts.uri.path(),
    };
    let proof = proof
        .to_str()
        .ok()
        .and_then(|proof| dpop::check(proof, &target, credential.as_str()).ok())
        .ok_or_else(|| Problem::unauthorised("the DPoP proof is not valid for this request"))?;
    Ok(Presentation::dpop(credential, proof))
}

/// The header a DPoP proof is sent in (RFC 9449 §4.1).
const DPOP: &str = "dpop";

async fn authenticate(parts: &Parts, ports: &ApiState) -> Result<Caller, Problem> {
    let presented = presentation(parts, ports)?;
    Ok(ports.authentication.authenticate(&presented).await?)
}

/// The path parameters, deserialised.
pub struct Params<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for Params<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Path(params)| Self(params))
            .map_err(|rejection| Problem::bad_request(rejection.body_text()))
    }
}

/// The query string, deserialised.
pub struct Queried<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Queried<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(query)| Self(query))
            .map_err(|rejection| Problem::bad_request(rejection.body_text()))
    }
}

/// The request body as bytes, no more than the server reads.
pub struct Raw(pub Bytes);

impl<S: Send + Sync> FromRequest<S> for Raw {
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> Result<Self, Problem> {
        Bytes::from_request(request, state)
            .await
            .map(Self)
            .map_err(|rejection| match rejection.status() {
                StatusCode::PAYLOAD_TOO_LARGE => Problem::payload_too_large(),
                _ => Problem::bad_request(rejection.body_text()),
            })
    }
}

/// The request body, parsed as JSON.
pub struct Body<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> Result<Self, Problem> {
        let Raw(bytes) = Raw::from_request(request, state).await?;
        serde_json::from_slice(&bytes)
            .map(Self)
            .map_err(|error| Problem::bad_request(format!("the body is not valid: {error}")))
    }
}

/// Parses `text` as a `what`.
pub fn parse<T>(what: &str, text: &str) -> Result<T, Problem>
where
    T: FromStr,
    T::Err: Display,
{
    text.parse()
        .map_err(|error| Problem::bad_request(format!("not a {what}: {error}")))
}

/// The repository `organisation`/`repository`, which `caller` may read.
pub async fn find(
    ports: &ApiState,
    caller: &Caller,
    organisation: &str,
    repository: &str,
) -> Result<RepositoryId, Problem> {
    Ok(ports
        .repositories
        .find_repository(
            caller,
            &parse("organisation name", organisation)?,
            &parse("repository name", repository)?,
        )
        .await?)
}

/// Parses a path prefix; the empty text is the whole repository.
pub fn parse_prefix(text: &str) -> Result<Prefix, Problem> {
    if text.is_empty() {
        Ok(Prefix::whole())
    } else {
        Ok(Prefix::from(parse::<Path>("path", text)?))
    }
}

/// A principal's id, as a request names a principal (ADR 0091).
#[derive(Deserialize)]
pub struct PrincipalBody {
    principal: String,
}

impl PrincipalBody {
    /// The principal named.
    pub fn principal(&self) -> Result<PrincipalId, Problem> {
        parse("principal id", &self.principal)
    }
}

/// The bytes of `body`, of at most `limit`, gathered into one buffer as they arrive: a body
/// collected in pieces and then joined is held twice while it is joined. For a route whose body
/// may be larger than the limit of the settings, which reads it once it has checked the caller.
///
/// # Errors
///
/// A 413 problem past `limit`, and a 400 one where the body could not be read.
pub(crate) async fn read_up_to(body: axum::body::Body, limit: usize) -> Result<Vec<u8>, Problem> {
    let declared = usize::try_from(body.size_hint().lower()).unwrap_or(usize::MAX);
    if declared > limit {
        return Err(Problem::payload_too_large());
    }
    let mut bytes = Vec::with_capacity(declared);
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| Problem::bad_request("the body could not be read"))?;
        if chunk.len() > limit - bytes.len() {
            return Err(Problem::payload_too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
