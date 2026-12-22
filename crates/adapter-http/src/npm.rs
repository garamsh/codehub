//! The npm registry of each organisation at `/v1/npm/<org>/` (ADR 0097, ADR 0109): the routes the
//! npm client calls to read, install and publish packages and to change their dist-tags. A version
//! once published is not changed, so unpublishing and deprecating are refused.

use std::sync::Arc;

use app::domain::access::principal::Caller;
use app::domain::registry::package::{DistTag, PackageName, PackageVersion, TarballDigest};
use app::domain::tenancy::name::OrganisationName;
use app::domain::tenancy::timestamp::rfc3339;
use app::port::driven::registry::package_index::PackageIndexError;
use app::port::driven::registry::package_tarballs::PackageTarballsError;
use app::port::driving::registry::packages::{Packages, PackagesError, Packument, Publication};
use axum::Json;
use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::ApiState;
use crate::extract::{Authenticated, Params};
use crate::overload::InFlight;
use crate::problem::Problem;

/// An organisation's npm registry, as the router serves it.
pub struct NpmRegistry {
    /// The registries.
    pub packages: Arc<dyn Packages>,
    /// The URL clients reach this server at, without a `/` at its end: the base of every tarball
    /// URL the registry writes.
    pub public_url: String,
    /// The largest publication read, in bytes.
    pub publish_limit: usize,
    /// The publications read at once; one more is answered 503 before its body is
    /// read.
    pub publishing: InFlight,
}

/// The registry and the caller a request is made by.
pub struct Npm {
    registry: Arc<NpmRegistry>,
    caller: Caller,
}

impl FromRequestParts<Arc<ApiState>> for Npm {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, ports: &Arc<ApiState>) -> Result<Self, Problem> {
        let Authenticated(caller) = Authenticated::from_request_parts(parts, ports)
            .await
            .map_err(Problem::for_npm)?;
        let registry = ports
            .npm
            .clone()
            .ok_or_else(|| Problem::not_found("this server serves no npm registry").for_npm())?;
        Ok(Self { registry, caller })
    }
}

/// The organisation named by the path; one that is no organisation's name serves nothing.
fn organisation(text: &str) -> Result<OrganisationName, Problem> {
    text.parse()
        .map_err(|_| Problem::not_found("no such package").for_npm())
}

/// The package named by the path.
fn package(text: &str) -> Result<PackageName, Problem> {
    text.parse()
        .map_err(|_| Problem::not_found("no such package").for_npm())
}

fn problem(error: PackagesError) -> Problem {
    let detail = error.to_string();
    let problem = match error {
        PackagesError::NotFound | PackagesError::NoVersion => Problem::not_found(detail),
        PackagesError::OtherScope
        | PackagesError::NoRepository(_)
        | PackagesError::RepositoryUrl(..)
        | PackagesError::RepositoryOfOtherOrganisation
        | PackagesError::NoIntegrity
        | PackagesError::IntegrityMismatch
        | PackagesError::Latest => Problem::bad_request(detail),
        PackagesError::PublishDenied | PackagesError::NameTaken(_) | PackagesError::Denied => {
            Problem::forbidden(detail)
        }
        PackagesError::VersionExists => Problem::conflict(detail),
        PackagesError::Directory(error) => error.into(),
        PackagesError::Authorisation(error) => error.into(),
        PackagesError::Index(
            error @ (PackageIndexError::BoundElsewhere(_)
            | PackageIndexError::VersionExists
            | PackageIndexError::NoVersion
            | PackageIndexError::Backend(_)),
        ) => {
            tracing::error!(%error, "the npm registry failed");
            Problem::internal()
        }
        PackagesError::Tarballs(
            error @ (PackageTarballsError::NotFound | PackageTarballsError::Backend(_)),
        ) => {
            tracing::error!(%error, "the npm registry failed");
            Problem::internal()
        }
    };
    problem.for_npm()
}

/// The path of the tarball of `version` of `name` below the server's URL.
fn tarball_path(name: &PackageName, version: &PackageVersion) -> String {
    let unscoped = name.unscoped();
    format!(
        "/v1/npm/{organisation}/@{organisation}/{unscoped}/-/{unscoped}-{version}.tgz",
        organisation = name.organisation()
    )
}

/// The `integrity` npm reads, `sha512-` and the digest's base64.
fn integrity(digest: &TarballDigest) -> String {
    format!("sha512-{}", STANDARD.encode(digest.as_bytes()))
}

/// The packument npm reads: the package, its dist-tags, and each version's manifest with the
/// `dist` that names its tarball.
fn packument(registry: &NpmRegistry, packument: &Packument) -> Value {
    let name = packument.name.to_string();
    let mut versions = Map::new();
    let mut times = Map::new();
    for published in &packument.versions {
        let mut manifest = match serde_json::from_str(&published.manifest) {
            Ok(Value::Object(manifest)) => manifest,
            Ok(_) | Err(_) => Map::new(),
        };
        manifest.insert(
            "dist".to_owned(),
            json!({
                "tarball": format!(
                    "{}{}",
                    registry.public_url,
                    tarball_path(&packument.name, &published.version)
                ),
                "integrity": integrity(&published.digest),
            }),
        );
        let version = published.version.to_string();
        times.insert(version.clone(), json!(rfc3339(published.published_at)));
        versions.insert(version, Value::Object(manifest));
    }
    let published: Vec<i64> = packument
        .versions
        .iter()
        .map(|published| published.published_at)
        .collect();
    if let (Some(first), Some(last)) = (published.iter().min(), published.iter().max()) {
        times.insert("created".to_owned(), json!(rfc3339(*first)));
        times.insert("modified".to_owned(), json!(rfc3339(*last)));
    }
    json!({
        "_id": name,
        "name": name,
        "dist-tags": tags(&packument.tags),
        "versions": versions,
        "time": times,
    })
}

fn tags(tags: &[(DistTag, PackageVersion)]) -> Value {
    Value::Object(
        tags.iter()
            .map(|(tag, version)| (tag.to_string(), json!(version.to_string())))
            .collect(),
    )
}

/// The organisation and the package of a route.
#[derive(Deserialize)]
pub struct Named {
    org: String,
    package: String,
}

/// `GET /v1/npm/{org}/{package}`: the packument, as `npm install` and `npm view` read it.
pub async fn read(
    npm: Npm,
    Params(Named { org, package: name }): Params<Named>,
) -> Result<Json<Value>, Problem> {
    let (organisation, name) = (organisation(&org)?, package(&name)?);
    let read = npm
        .registry
        .packages
        .packument(&npm.caller, &organisation, &name)
        .await
        .map_err(problem)?;
    Ok(Json(packument(&npm.registry, &read)))
}

/// The organisation, scope, name and file of a tarball's route.
#[derive(Deserialize)]
pub struct File {
    org: String,
    package: String,
    name: String,
    file: String,
}

/// `GET /v1/npm/{org}/{package}/{name}/-/{file}`: a version's tarball, where `{package}` is the
/// scope and `{file}` is `<name>-<version>.tgz`.
pub async fn tarball(
    npm: Npm,
    Params(File {
        org,
        package: scope,
        name,
        file,
    }): Params<File>,
) -> Result<Response, Problem> {
    let missing = || Problem::not_found("no such package").for_npm();
    let organisation = organisation(&org)?;
    let package = package(&format!("{scope}/{name}"))?;
    let version: PackageVersion = file
        .strip_prefix(&format!("{name}-"))
        .and_then(|rest| rest.strip_suffix(".tgz"))
        .and_then(|version| version.parse().ok())
        .ok_or_else(missing)?;
    let bytes = npm
        .registry
        .packages
        .tarball(&npm.caller, &organisation, &package, &version)
        .await
        .map_err(problem)?;
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(response)
}

/// What a request to publish carries that names one version: npm sends the version's manifest,
/// the dist-tags to point at it, and its tarball as the one attachment.
fn publication(name: &PackageName, body: &Value) -> Result<Publication, Problem> {
    let bad = |detail: &str| Problem::bad_request(detail).for_npm();
    if body.get("name").and_then(Value::as_str) != Some(name.to_string().as_str()) {
        return Err(bad("the body names another package than the path"));
    }
    let attachments = body
        .get("_attachments")
        .and_then(Value::as_object)
        .filter(|attachments| !attachments.is_empty())
        .ok_or_else(|| {
            Problem::method_not_allowed(
                "a published version is not changed: this registry neither deprecates nor \
                 unpublishes; publish a new version",
            )
            .for_npm()
        })?;
    let mut versions = body
        .get("versions")
        .and_then(Value::as_object)
        .map(|versions| versions.iter())
        .into_iter()
        .flatten();
    let (Some((version, manifest)), None) = (versions.next(), versions.next()) else {
        return Err(bad("a publication carries one version"));
    };
    let version: PackageVersion = version
        .parse()
        .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())?;
    let mut manifest = manifest
        .as_object()
        .cloned()
        .ok_or_else(|| bad("the version's manifest is not an object"))?;
    if manifest.get("name") != body.get("name")
        || manifest.get("version").and_then(Value::as_str) != Some(version.as_str())
    {
        return Err(bad("the manifest names another package or version"));
    }
    let mut attached = attachments.values();
    let (Some(attachment), None) = (attached.next(), attached.next()) else {
        return Err(bad("a publication carries one tarball"));
    };
    let tarball = attachment
        .get("data")
        .and_then(Value::as_str)
        .and_then(|data| STANDARD.decode(data).ok())
        .ok_or_else(|| bad("the tarball is not base64"))?;
    let stated_length = attachment.get("length").and_then(Value::as_u64);
    if stated_length.is_some_and(|length| u64::try_from(tarball.len()).ok() != Some(length)) {
        return Err(bad("the tarball is not as long as the publication states"));
    }
    let dist = manifest.remove("dist");
    let integrity = dist
        .as_ref()
        .and_then(|dist| dist.get("integrity"))
        .and_then(Value::as_str)
        .and_then(|integrity| {
            integrity
                .split_whitespace()
                .find_map(|hash| hash.strip_prefix("sha512-"))
        })
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
        .map(TarballDigest::from_bytes);
    let repository_url = match manifest.get("repository") {
        Some(Value::String(url)) => Some(url.clone()),
        Some(Value::Object(repository)) => repository
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned),
        Some(_) | None => None,
    };
    let mut tags = Vec::new();
    for (tag, pointed) in body
        .get("dist-tags")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if pointed.as_str() == Some(version.as_str()) {
            let tag: DistTag = tag
                .parse()
                .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())?;
            tags.push(tag);
        }
    }
    Ok(Publication {
        name: name.clone(),
        version,
        manifest: Value::Object(manifest).to_string(),
        repository_url,
        tags,
        integrity,
        tarball,
    })
}

/// `PUT /v1/npm/{org}/{package}`: publishes the one version the body carries, as `npm publish`
/// sends it. A body that carries no tarball, as a deprecation does, is refused with 405.
pub async fn publish(
    npm: Npm,
    Params(Named { org, package: name }): Params<Named>,
    request: Request,
) -> Result<Response, Problem> {
    let organisation = organisation(&org)?;
    let name: PackageName = name
        .parse()
        .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())?;
    // Who may not publish the name whatever the body says is refused before it is read, and a
    // body is read only with a permit, so that publications refused or in excess never hold
    // their size in memory.
    npm.registry
        .packages
        .may_publish(&npm.caller, &organisation, &name)
        .await
        .map_err(problem)?;
    let Some(_place) = npm.registry.publishing.enter() else {
        return Err(Problem::publishing(PUBLISH_AGAIN_SECONDS).for_npm());
    };
    let bytes = axum::body::to_bytes(request.into_body(), npm.registry.publish_limit)
        .await
        .map_err(|_| Problem::payload_too_large().for_npm())?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|error| {
        Problem::bad_request(format!("the body is not JSON: {error}")).for_npm()
    })?;
    // At most two copies of the publication are held at once: the bytes and their JSON, then
    // the JSON and the tarball it carries.
    drop(bytes);
    let publication = publication(&name, &body)?;
    drop(body);
    npm.registry
        .packages
        .publish(&npm.caller, &organisation, publication)
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(json!({ "ok": "created" }))).into_response())
}

/// How long a publication beyond the ones read at once is told to wait, in seconds.
const PUBLISH_AGAIN_SECONDS: u64 = 5;

/// `GET /v1/npm/{org}/-/package/{package}/dist-tags`: the dist-tags, by tag.
pub async fn dist_tags(
    npm: Npm,
    Params(Named { org, package: name }): Params<Named>,
) -> Result<Json<Value>, Problem> {
    let (organisation, name) = (organisation(&org)?, package(&name)?);
    let held = npm
        .registry
        .packages
        .dist_tags(&npm.caller, &organisation, &name)
        .await
        .map_err(problem)?;
    Ok(Json(tags(&held)))
}

/// The organisation, the package and the tag of a dist-tag's route.
#[derive(Deserialize)]
pub struct Tagged {
    org: String,
    package: String,
    tag: String,
}

fn tag(text: &str) -> Result<DistTag, Problem> {
    text.parse()
        .map_err(|error| Problem::bad_request(format!("{error}")).for_npm())
}

/// `PUT /v1/npm/{org}/-/package/{package}/dist-tags/{tag}`: points the tag at the version the body
/// names, a JSON string, as `npm dist-tag add` sends it.
pub async fn set_tag(
    npm: Npm,
    Params(Tagged {
        org,
        package: name,
        tag: tagged,
    }): Params<Tagged>,
    request: Request,
) -> Result<Json<Value>, Problem> {
    let (organisation, name, tagged) = (organisation(&org)?, package(&name)?, tag(&tagged)?);
    let bytes = axum::body::to_bytes(request.into_body(), 1024)
        .await
        .map_err(|_| Problem::payload_too_large().for_npm())?;
    let version: PackageVersion = serde_json::from_slice::<String>(&bytes)
        .ok()
        .and_then(|version| version.parse().ok())
        .ok_or_else(|| {
            Problem::bad_request("the body is not a version as a JSON string").for_npm()
        })?;
    npm.registry
        .packages
        .set_tag(&npm.caller, &organisation, &name, &tagged, &version)
        .await
        .map_err(problem)?;
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /v1/npm/{org}/-/package/{package}/dist-tags/{tag}`: removes the tag, as
/// `npm dist-tag rm` sends it.
pub async fn remove_tag(
    npm: Npm,
    Params(Tagged {
        org,
        package: name,
        tag: tagged,
    }): Params<Tagged>,
) -> Result<Json<Value>, Problem> {
    let (organisation, name, tagged) = (organisation(&org)?, package(&name)?, tag(&tagged)?);
    npm.registry
        .packages
        .remove_tag(&npm.caller, &organisation, &name, &tagged)
        .await
        .map_err(problem)?;
    Ok(Json(json!({ "ok": true })))
}

/// The routes of `npm unpublish` and of a deprecation's revision: refused, as a published version
/// is not changed.
pub async fn unchanged(_npm: Npm) -> Problem {
    Problem::method_not_allowed(
        "a published version is not changed: this registry neither deprecates nor unpublishes; \
         publish a new version",
    )
    .for_npm()
}
