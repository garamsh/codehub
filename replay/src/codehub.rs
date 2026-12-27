//! The codehub side, called through the public API of one repository with the load harness's
//! client.

use std::collections::BTreeMap;

use loadtest::api::{Api, Grant, Session, address, succeeded};
use reqwest::{Method, RequestBuilder, Response, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::Stop;

/// Why a request was turned down: an answer that asking again does not change.
#[derive(Debug)]
pub struct Refusal {
    /// The HTTP status.
    pub status: u16,
    /// What the server said.
    pub detail: String,
    /// The paths a 403 or a 409 is about.
    pub paths: Vec<String>,
}

/// An answer of codehub's, or its refusal.
pub type Answer<T> = Result<Result<T, Refusal>, Stop>;

/// A file of a changeset as codehub lists it.
#[derive(Deserialize)]
pub struct Listed {
    /// The path.
    pub path: String,
    /// `regular`, `executable` or `symlink`.
    pub kind: String,
    /// The `sha256:` address of the content.
    pub content: String,
    /// Where the content is downloaded from.
    pub download: Grant,
    /// Whether the content is stored as chunks, which the replay does not write or read.
    pub chunked: bool,
}

#[derive(Deserialize)]
struct Files {
    files: Vec<Listed>,
}

/// An opened draft.
#[derive(Deserialize)]
pub struct Workspace {
    /// 0 where nothing has been recorded into it.
    pub version: u64,
    /// The changeset it is based on; none where `main` is unset.
    pub base: Option<String>,
}

/// A check of a changeset.
#[derive(Deserialize)]
pub struct Check {
    /// The check's id.
    pub name: String,
    /// Whether its failure reverts the landing.
    pub blocking: bool,
    /// What the command exited with.
    pub exit_code: Option<i64>,
    /// The end of what it printed.
    pub output_tail: Option<String>,
    /// Its state, as the API names it.
    pub state: String,
    /// What reverting the changeset did, where the check made it revert.
    pub revert: Option<Value>,
}

impl Check {
    /// Whether the state is one the check does not leave.
    pub fn ended(&self) -> bool {
        !matches!(self.state.as_str(), "waiting" | "queued" | "running")
    }
}

/// The checks of a changeset as codehub answers them.
#[derive(Default, Deserialize)]
pub struct Checks {
    /// The checks so far.
    pub checks: Vec<Check>,
    /// Whether they are all the changeset gets. False until codehub has planned them, the list
    /// then saying nothing yet; none from a server that plans them as it lands.
    pub planned: Option<bool>,
}

#[derive(Deserialize)]
struct Grants {
    grants: Vec<UploadGrant>,
}

#[derive(Deserialize)]
struct UploadGrant {
    address: String,
    upload: String,
    grant: Grant,
}

#[derive(Deserialize)]
struct Acceptance {
    accepted: Vec<String>,
}

#[derive(Deserialize)]
struct Landed {
    changeset: String,
}

#[derive(Deserialize)]
struct Ref {
    changeset: String,
}

#[derive(Deserialize)]
struct History {
    versions: Vec<HistoryVersion>,
}

#[derive(Deserialize)]
struct HistoryVersion {
    changeset: String,
    message: String,
}

#[derive(Default, Deserialize)]
struct Problem {
    detail: String,
    #[serde(default)]
    paths: Vec<String>,
    /// What a landing that was not made was answered with (ADR 0115, "Answers").
    #[serde(default)]
    answer: Option<String>,
}

impl Problem {
    /// Whether asking again may change the answer `status` came with. A 401 is asked again
    /// because the token is read anew for each try; of the 409s, a landing answered `changed` or
    /// `expired`, which codehub asks to have asked again.
    fn asks_again(&self, status: u16) -> bool {
        matches!(status, 401 | 408 | 429 | 500..=599)
            || (status == 409 && matches!(self.answer.as_deref(), Some("changed" | "expired")))
    }
}

/// The repository the replay writes.
pub struct Codehub {
    api: Api,
    base: String,
    organisation: String,
    repository: String,
}

/// The most contents one request for upload grants names.
const UPLOADS: usize = 100;

impl Codehub {
    /// The repository `repository` of `organisation` on the server at `base`.
    pub fn new(base: String, organisation: String, repository: String) -> Self {
        Self {
            api: Api::new(),
            base,
            organisation,
            repository,
        }
    }

    /// The repository called with `token`.
    pub fn caller(&self, token: String) -> Caller<'_> {
        Caller(
            self.api
                .session(&self.base, token, &self.organisation, &self.repository),
        )
    }
}

/// The repository as one token calls it.
pub struct Caller<'a>(Session<'a>);

/// Sorts an answer: what asking again may change is [`Stop::Unavailable`], any other failure a
/// [`Refusal`].
async fn sort(answer: Option<Response>, what: &str) -> Answer<Response> {
    let Some(answer) = answer else {
        return Err(Stop::Unavailable(format!("{what}: no answer")));
    };
    let status = answer.status().as_u16();
    if succeeded(status) {
        return Ok(Ok(answer));
    }
    let problem = answer.json::<Problem>().await.unwrap_or_default();
    if problem.asks_again(status) {
        let detail = problem.detail;
        return Err(Stop::Unavailable(format!("{what}: {status} {detail}")));
    }
    let Problem { detail, paths, .. } = problem;
    Ok(Err(Refusal {
        status,
        detail: format!("{what}: {status} {detail}"),
        paths,
    }))
}

impl Caller<'_> {
    async fn send(&self, request: RequestBuilder, what: &str) -> Answer<Response> {
        sort(self.0.send(request).await, what).await
    }

    async fn read<T: DeserializeOwned>(&self, request: RequestBuilder, what: &str) -> Answer<T> {
        match self.send(request, what).await? {
            Err(refusal) => Ok(Err(refusal)),
            Ok(answer) => answer
                .json()
                .await
                .map(Ok)
                .map_err(|error| Stop::Unavailable(format!("{what}: {error}"))),
        }
    }

    fn url(&self, tail: &str) -> String {
        self.0.repository_url(tail)
    }

    fn get(&self, tail: &str) -> RequestBuilder {
        self.0.request(Method::GET, &self.url(tail))
    }

    fn post(&self, tail: &str, body: &Value) -> RequestBuilder {
        self.0.request(Method::POST, &self.url(tail)).json(body)
    }

    /// Fails unless the caller can read the repository.
    ///
    /// # Errors
    ///
    /// Fails where codehub does not answer or does not let the caller read.
    pub async fn check_access(&self) -> Result<(), Stop> {
        // The repository's own URL has no tail.
        let url = self.url("").trim_end_matches('/').to_owned();
        match self
            .send(self.0.request(Method::GET, &url), "reading the repository")
            .await?
        {
            Ok(_) => Ok(()),
            Err(refusal) => Err(Stop::Failed(refusal.detail)),
        }
    }

    /// Opens the draft `draft`, or answers it where it is open.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn open(&self, draft: &str) -> Answer<Workspace> {
        let request = self
            .0
            .request(Method::PUT, &self.url(&format!("drafts/{draft}")));
        self.read(request, "opening a draft").await
    }

    /// Discards the draft `draft` at `version`.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn discard(&self, draft: &str, version: u64) -> Answer<()> {
        let url = self.url(&format!("drafts/{draft}?version={version}"));
        let request = self.0.request(Method::DELETE, &url);
        Ok(self.send(request, "discarding a draft").await?.map(drop))
    }

    /// Uploads for the draft `draft` those of `contents` it does not hold, and has them accepted.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn upload(&self, draft: &str, contents: &[Vec<u8>]) -> Answer<()> {
        let by_address: BTreeMap<String, &Vec<u8>> = contents
            .iter()
            .map(|content| (address(content), content))
            .collect();
        let all: Vec<(&String, &&Vec<u8>)> = by_address.iter().collect();
        for batch in all.chunks(UPLOADS) {
            let named: Vec<Value> = batch
                .iter()
                .map(|(address, content)| json!({ "address": address, "size": content.len() }))
                .collect();
            let body = json!({ "draft": draft, "contents": named });
            let granted: Grants = match self
                .read(self.post("uploads", &body), "asking to upload")
                .await?
            {
                Ok(granted) => granted,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let mut uploads = Vec::new();
            for grant in granted.grants {
                let content = by_address
                    .get(&grant.address)
                    .ok_or_else(|| Stop::Failed("a grant for content not asked".to_owned()))?;
                self.0
                    .transfer(&grant.grant, content.to_vec())
                    .await
                    .map_err(|status| {
                        Stop::Unavailable(format!("uploading to the object store: {status}"))
                    })?;
                uploads.push(grant.upload);
            }
            if uploads.is_empty() {
                continue;
            }
            let body = json!({ "draft": draft, "uploads": uploads });
            let accepted: Acceptance = match self
                .read(self.post("uploads/accept", &body), "accepting uploads")
                .await?
            {
                Ok(accepted) => accepted,
                Err(refusal) => return Ok(Err(refusal)),
            };
            if uploads.iter().any(|one| !accepted.accepted.contains(one)) {
                return Err(Stop::Unavailable("an upload was not accepted".to_owned()));
            }
        }
        Ok(Ok(()))
    }

    /// Records `changes` into the draft `draft`, all or none.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn snapshot(&self, draft: &str, changes: &[Value]) -> Answer<()> {
        let body = json!({ "changes": changes });
        let request = self.post(&format!("drafts/{draft}/snapshot"), &body);
        Ok(self.send(request, "recording the changes").await?.map(drop))
    }

    /// Lands the draft `draft` with `message`, and answers the changeset.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn land(&self, draft: &str, message: &str) -> Answer<String> {
        let body = json!({ "message": message });
        let request = self.post(&format!("drafts/{draft}/land"), &body);
        let landed: Result<Landed, Refusal> = self.read(request, "landing").await?;
        Ok(landed.map(|landed| landed.changeset))
    }

    /// The files of `changeset`.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn files(&self, changeset: &str) -> Answer<Vec<Listed>> {
        let request = self.get(&format!("changesets/{changeset}/files"));
        let files: Result<Files, Refusal> = self.read(request, "listing a changeset").await?;
        Ok(files.map(|files| files.files))
    }

    /// The bytes of a listed file.
    ///
    /// # Errors
    ///
    /// Fails where the content cannot be read, is chunked or is not what its address names.
    pub async fn download(&self, file: &Listed) -> Result<Vec<u8>, Stop> {
        if file.chunked {
            return Err(Stop::Failed(format!(
                "{} is stored as chunks, which the replay does not read",
                file.path
            )));
        }
        let bytes = self
            .0
            .transfer(&file.download, Vec::new())
            .await
            .map_err(|status| Stop::Unavailable(format!("downloading {}: {status}", file.path)))?;
        if address(&bytes) != file.content {
            return Err(Stop::Failed(format!(
                "{} downloaded as other bytes than its address names",
                file.path
            )));
        }
        Ok(bytes)
    }

    /// The changeset `main` names.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn main(&self) -> Answer<String> {
        let head: Result<Ref, Refusal> = self.read(self.get("refs/main"), "reading main").await?;
        Ok(head.map(|head| head.changeset))
    }

    /// The changeset whose landing message holds `mark`, among those that made a version of the
    /// file at `path`.
    ///
    /// # Errors
    ///
    /// Fails where codehub does not answer or the server's URL is not one.
    pub async fn landing_of(&self, path: &str, mark: &str) -> Result<Option<String>, Stop> {
        let mut url: Url = self
            .url("history")
            .parse()
            .map_err(|_| Stop::Failed("the server's URL is not one".to_owned()))?;
        url.path_segments_mut()
            .map_err(|()| Stop::Failed("the server's URL has no path".to_owned()))?
            .extend(path.split('/'));
        let request = self.0.request(Method::GET, url.as_str());
        let history: Result<History, Refusal> = self.read(request, "reading a history").await?;
        Ok(history.ok().and_then(|history| {
            history
                .versions
                .into_iter()
                .find(|version| version.message.contains(mark))
                .map(|version| version.changeset)
        }))
    }

    /// The checks of `changeset`.
    ///
    /// # Errors
    ///
    /// Fails where codehub cannot answer now; a refusal is the inner error.
    pub async fn checks(&self, changeset: &str) -> Answer<Checks> {
        let request = self.get(&format!("changesets/{changeset}/checks"));
        self.read(request, "reading the checks").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_again_for_what_a_landing_answers_may_change() {
        let again = |status: u16, body: &str| {
            serde_json::from_str::<Problem>(body)
                .unwrap()
                .asks_again(status)
        };
        for answer in ["changed", "expired"] {
            let body = format!(r#"{{"detail":"land again","answer":"{answer}"}}"#);
            assert!(again(409, &body), "{answer}");
        }
        assert!(!again(409, r#"{"detail":"conflicts","answer":"conflict"}"#));
        assert!(!again(409, r#"{"detail":"main moved"}"#));
        assert!(again(503, r#"{"detail":"busy","answer":"busy"}"#));
    }
}
