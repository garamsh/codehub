//! The client of the HTTP API (ADR 0024) and of the presigned URLs it hands out (ADR 0023).

use std::fmt::Write;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::failure::{Failure, Operation};
use crate::state::RepositoryRef;
use crate::wire::{
    Access, Blame, Checks, Created, Deleted, Description, Diff, File, Files, Grant, History,
    Landed, Landing, ListedRef, Member, NewName, NewPool, NewRunner, Plan, Pool, PoolRules, Pools,
    Principal, PutReleaseRef, Ref, RefList, Repository, RepositoryPage, Run, RunFiles, Runner,
    Runners, Snapshot, StagedFile, StartRun, TransferGrant, TransferMethod, UploadAcceptance,
    UploadGrants, Workspace,
};
use crate::wire::{DraftAcceptance, DraftFileRegistration, DraftUploads, RegisteredFile};

/// Percent-encodes `text` for use as a URL path segment or a form value.
#[must_use]
pub fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            // Writing to a String does not fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// `path`'s segments, each encoded.
fn encode_path(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

/// How many times a request is sent where the server or the object store answers that it is busy.
pub const BUSY_TRIES: u32 = 5;

/// The longest wait between two of those tries, in milliseconds.
const MAX_BUSY_WAIT: u64 = 30_000;

/// The API of one server, called with one token.
pub struct Api<'a> {
    http: &'a Client,
    server: &'a str,
    token: &'a str,
}

impl<'a> Api<'a> {
    /// The API at `server`, called with `token`.
    #[must_use]
    pub const fn new(http: &'a Client, server: &'a str, token: &'a str) -> Self {
        Self {
            http,
            server,
            token,
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}/v1/{path}", self.server))
            .bearer_auth(self.token)
    }

    async fn send(request: RequestBuilder, operation: Operation) -> Result<Response, Failure> {
        Self::accept(request.send().await?, operation).await
    }

    /// The response where it succeeded, and otherwise the failure its problem means.
    async fn accept(response: Response, operation: Operation) -> Result<Response, Failure> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let body = response.bytes().await.unwrap_or_default();
        Err(refused(status, &body, operation))
    }

    fn build<B: Serialize + Sync>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> RequestBuilder {
        let request = self.request(method, path);
        match body {
            Some(body) => request.json(body),
            None => request,
        }
    }

    async fn call<B: Serialize + Sync, R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        operation: Operation,
    ) -> Result<R, Failure> {
        let request = self.build(method, path, body);
        Ok(Self::send(request, operation).await?.json().await?)
    }

    async fn call_empty<B: Serialize + Sync>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<(), Failure> {
        let request = self.build(method, path, body);
        Self::send(request, Operation::Other).await.map(|_| ())
    }

    /// A DELETE that names its target in the query string; DELETE carries no body (ADR 0032).
    async fn delete_with_query(&self, path: &str, query: &[(&str, &str)]) -> Result<(), Failure> {
        let query: Vec<String> = query
            .iter()
            .map(|(name, value)| format!("{name}={}", encode(value)))
            .collect();
        let request = self.request(Method::DELETE, &format!("{path}?{}", query.join("&")));
        Self::send(request, Operation::Other).await.map(|_| ())
    }

    /// The principal the server verifies the token to be (ADR 0085).
    ///
    /// # Errors
    ///
    /// Fails where the server cannot be reached or does not accept the token.
    pub async fn principal(&self) -> Result<Principal, Failure> {
        self.call(Method::GET, "principal", None::<&()>, Operation::Other)
            .await
    }

    /// Creates an organisation.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn create_organisation(&self, name: &str) -> Result<Created, Failure> {
        let body = NewName {
            name: name.to_owned(),
        };
        self.call(Method::POST, "orgs", Some(&body), Operation::Other)
            .await
    }

    /// Creates a repository.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn create_repository(
        &self,
        repository: &RepositoryRef,
    ) -> Result<Repository, Failure> {
        let body = NewName {
            name: repository.repository.clone(),
        };
        let path = format!("orgs/{}/repos", encode(&repository.organisation));
        self.call(Method::POST, &path, Some(&body), Operation::Other)
            .await
    }

    /// A page of the repositories of `organisation` the caller may read, of up to 100, starting
    /// at `cursor`, a page's `next`, or at the first where it is `None`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn repositories(
        &self,
        organisation: &str,
        cursor: Option<&str>,
    ) -> Result<RepositoryPage, Failure> {
        let mut path = format!("orgs/{}/repos?limit=100", encode(organisation));
        if let Some(cursor) = cursor {
            path.push_str("&cursor=");
            path.push_str(&encode(cursor));
        }
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The repository, with its identity.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn repository(&self, repository: &RepositoryRef) -> Result<Repository, Failure> {
        let path = repo_path(repository);
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Deletes an organisation and its repositories.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn delete_organisation(&self, name: &str) -> Result<Deleted, Failure> {
        let path = format!("orgs/{}", encode(name));
        self.call(Method::DELETE, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Undeletes an organisation.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn undelete_organisation(&self, name: &str) -> Result<Created, Failure> {
        let path = format!("orgs/{}/undelete", encode(name));
        self.call(Method::POST, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Deletes a repository.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn delete_repository(&self, repository: &RepositoryRef) -> Result<Deleted, Failure> {
        let path = repo_path(repository);
        self.call(Method::DELETE, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Undeletes a repository.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn undelete_repository(
        &self,
        repository: &RepositoryRef,
    ) -> Result<Repository, Failure> {
        let path = format!("{}/undelete", repo_path(repository));
        self.call(Method::POST, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Sets a member's role in an organisation.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn put_member(&self, organisation: &str, member: &Member) -> Result<(), Failure> {
        let path = format!("orgs/{}/members", encode(organisation));
        self.call_empty(Method::PUT, &path, Some(member)).await
    }

    /// Removes a member and its grants.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn delete_member(&self, organisation: &str, principal: &str) -> Result<(), Failure> {
        let path = format!("orgs/{}/members", encode(organisation));
        self.delete_with_query(&path, &[("principal", principal)])
            .await
    }

    /// Adds (`add`) or removes a grant on a repository.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn change_grant(
        &self,
        repository: &RepositoryRef,
        grant: &Grant,
        add: bool,
    ) -> Result<(), Failure> {
        let path = format!("{}/grants", repo_path(repository));
        if add {
            self.call_empty(Method::PUT, &path, Some(grant)).await
        } else {
            let access = match grant.access {
                Access::Read => "read",
                Access::Write => "write",
                Access::Run => "run",
                Access::ImagePull => "image_pull",
                Access::ImagePush => "image_push",
                Access::Release => "release",
                Access::Propose => "propose",
                Access::Secrets => "secrets",
            };
            let query = [
                ("principal", grant.principal.as_str()),
                ("prefix", &grant.prefix),
                ("access", access),
            ];
            self.delete_with_query(&path, &query).await
        }
    }

    /// Asks for grants to upload `uploads` for its draft (ADR 0113).
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn request_uploads(
        &self,
        repository: &RepositoryRef,
        uploads: &DraftUploads,
    ) -> Result<UploadGrants, Failure> {
        let path = format!("{}/uploads", repo_path(repository));
        self.call(Method::POST, &path, Some(uploads), Operation::Other)
            .await
    }

    /// Has the server accept `acceptance`'s uploads for its draft (ADR 0113). An answer of 429 or
    /// 503 is asked again as [`send_when_free`] says.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn accept_uploads(
        &self,
        repository: &RepositoryRef,
        acceptance: &DraftAcceptance,
    ) -> Result<UploadAcceptance, Failure> {
        let path = format!("{}/uploads/accept", repo_path(repository));
        self.post_when_free(&path, acceptance).await
    }

    /// Registers `registration`'s file above 8 MiB for its draft, for the server to name (ADR
    /// 0126). An answer of 429 or 503 is asked again as an acceptance is.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn register_file(
        &self,
        repository: &RepositoryRef,
        registration: &DraftFileRegistration,
    ) -> Result<RegisteredFile, Failure> {
        let path = format!("{}/uploads/files", repo_path(repository));
        self.post_when_free(&path, registration).await
    }

    /// Where the file `id` the caller registered stands, the server holding the read up to `wait`
    /// seconds while it is pending.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn registered_file(
        &self,
        repository: &RepositoryRef,
        id: &str,
        wait: u64,
    ) -> Result<RegisteredFile, Failure> {
        let path = format!(
            "{}/uploads/files/{}?wait={wait}",
            repo_path(repository),
            encode(id)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// POSTs `body` to `path`; an answer of 429 or 503 is asked again as [`send_when_free`] says.
    async fn post_when_free<B: Serialize + Sync, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<R, Failure> {
        let (response, _) = send_when_free(|| self.build(Method::POST, path, Some(body))).await?;
        Ok(Self::accept(response, Operation::Other)
            .await?
            .json()
            .await?)
    }

    /// Stages `file` at `path` in `draft`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn stage(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        path: &str,
        file: &StagedFile,
    ) -> Result<(), Failure> {
        let path = draft_file(repository, draft, path);
        let operation = if file.preconditions.is_empty() {
            Operation::Other
        } else {
            Operation::ConditionalWrite
        };
        let request = self.build(Method::PUT, &path, Some(file));
        Self::send(request, operation).await.map(|_| ())
    }

    /// Stages the deletion of `path` in `draft`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn stage_deletion(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        path: &str,
    ) -> Result<(), Failure> {
        let path = draft_file(repository, draft, path);
        self.call_empty(Method::DELETE, &path, None::<&()>).await
    }

    /// Lands `draft`, as one attempt with an id of its own. Where the connection breaks once the
    /// request may have reached the server, and on an answer of 429 or 503, the same attempt is
    /// asked again, which answers what became of it and lands nothing twice. A server older than
    /// attempts answers one that landed as missing, so where the first answer was lost a 404 says
    /// nothing of what became of it.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails, and with
    /// [`Failure::LandingRejected`] where the landing is rejected.
    pub async fn land(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        message: &str,
    ) -> Result<Landed, Failure> {
        let path = format!("{}/drafts/{}/land", repo_path(repository), encode(draft));
        let body = Landing {
            message: message.to_owned(),
            attempt: new_attempt(),
        };
        let mut sent = false;
        let mut tries = 1;
        loop {
            let answered = async {
                let (response, asked) =
                    send_when_free(|| self.build(Method::POST, &path, Some(&body))).await?;
                let status = response.status();
                Ok::<_, reqwest::Error>((status, asked, response.bytes().await?))
            }
            .await;
            match answered {
                Ok((StatusCode::NOT_FOUND, asked, _)) if sent || asked > 1 => {
                    return Err(not_known(
                        draft,
                        "the server answers that there is no such draft, as one that landed is \
                         answered by a server older than this `ch`",
                    ));
                }
                Ok((status, _, bytes)) => return landing_answer(status, &bytes),
                // Nothing was asked of a server that never answered at all.
                Err(error) if !sent && error.is_connect() => return Err(error.into()),
                Err(error) if tries >= BUSY_TRIES => {
                    return Err(not_known(
                        draft,
                        &format!(
                            "the connection broke while landing: {}",
                            error.without_url()
                        ),
                    ));
                }
                Err(_) => sent = true,
            }
            let wait = busy_wait(tries, None, jitter());
            tokio::time::sleep(Duration::from_millis(wait)).await;
            tries += 1;
        }
    }

    /// The file at `path`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn file(&self, repository: &RepositoryRef, path: &str) -> Result<File, Failure> {
        let path = format!("{}/files/{}", repo_path(repository), encode_path(path));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Opens `draft` as a workspace, creating it on `main` where it does not exist.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn open_workspace(
        &self,
        repository: &RepositoryRef,
        draft: &str,
    ) -> Result<Workspace, Failure> {
        let path = draft_path(repository, draft);
        self.call(Method::PUT, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The workspace `draft`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn workspace(
        &self,
        repository: &RepositoryRef,
        draft: &str,
    ) -> Result<Workspace, Failure> {
        let path = draft_path(repository, draft);
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The workspace `draft`; `None` where the server answers that there is none.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn find_workspace(
        &self,
        repository: &RepositoryRef,
        draft: &str,
    ) -> Result<Option<Workspace>, Failure> {
        let path = draft_path(repository, draft);
        let response = self.request(Method::GET, &path).send().await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(
            Self::accept(response, Operation::Other)
                .await?
                .json()
                .await?,
        ))
    }

    /// Closes `draft` without landing it, where it is at `version`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails, as where the workspace moved.
    pub async fn discard(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        version: u64,
    ) -> Result<(), Failure> {
        let path = draft_path(repository, draft);
        self.delete_with_query(&path, &[("version", &version.to_string())])
            .await
    }

    /// Sets the description of `draft`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn describe(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        description: &str,
    ) -> Result<(), Failure> {
        let path = format!("{}/description", draft_path(repository, draft));
        let body = Description {
            description: description.to_owned(),
        };
        self.call_empty(Method::PUT, &path, Some(&body)).await
    }

    /// Records `snapshot` in `draft`, all of it or none.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn snapshot(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        snapshot: &Snapshot,
    ) -> Result<(), Failure> {
        let path = format!("{}/snapshot", draft_path(repository, draft));
        self.call_empty(Method::POST, &path, Some(snapshot)).await
    }

    /// Removes the change `draft` holds at `path`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn restore(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        path: &str,
    ) -> Result<(), Failure> {
        let path = format!(
            "{}/changes/{}",
            draft_path(repository, draft),
            encode_path(path)
        );
        self.call_empty(Method::DELETE, &path, None::<&()>).await
    }

    /// The differences of `draft` against its base, of `path` alone where one is given.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn diff(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        path: Option<&str>,
    ) -> Result<Diff, Failure> {
        let mut path_and_query = format!("{}/diff", draft_path(repository, draft));
        if let Some(path) = path {
            path_and_query.push_str("?path=");
            path_and_query.push_str(&encode(path));
        }
        self.call(Method::GET, &path_and_query, None::<&()>, Operation::Other)
            .await
    }

    /// The files of `changeset` under `prefix`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn files(
        &self,
        repository: &RepositoryRef,
        changeset: &str,
        prefix: &str,
    ) -> Result<Files, Failure> {
        let path = format!(
            "{}/changesets/{}/files?prefix={}",
            repo_path(repository),
            encode(changeset),
            encode(prefix)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Starts a run in `draft` and returns it queued.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn start_run(
        &self,
        repository: &RepositoryRef,
        draft: &str,
        request: &StartRun,
    ) -> Result<Run, Failure> {
        let path = format!("{}/runs", draft_path(repository, draft));
        self.call(Method::POST, &path, Some(request), Operation::Other)
            .await
    }

    /// The run `id`, held up to `wait` seconds for it to end.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn run(
        &self,
        repository: &RepositoryRef,
        id: u64,
        wait: u64,
    ) -> Result<Run, Failure> {
        let path = format!("{}/runs/{id}?wait={wait}", repo_path(repository));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Cancels the run `id` and returns it.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails; a run that has ended is answered
    /// 409.
    pub async fn cancel_run(&self, repository: &RepositoryRef, id: u64) -> Result<Run, Failure> {
        let path = format!("{}/runs/{id}/cancel", repo_path(repository));
        self.call(Method::POST, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The latest run of `draft` that has ended.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn latest_run(
        &self,
        repository: &RepositoryRef,
        draft: &str,
    ) -> Result<Run, Failure> {
        let path = format!("{}/runs/latest", draft_path(repository, draft));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The files of the output tree of the run `id` under `prefix`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn run_files(
        &self,
        repository: &RepositoryRef,
        id: u64,
        prefix: &str,
    ) -> Result<RunFiles, Failure> {
        let path = format!(
            "{}/runs/{id}/files?prefix={}",
            repo_path(repository),
            encode(prefix)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Registers a runner in `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn register_runner(
        &self,
        organisation: &str,
        runner: &NewRunner,
    ) -> Result<Runner, Failure> {
        let path = format!("orgs/{}/runners", encode(organisation));
        self.call(Method::POST, &path, Some(runner), Operation::Other)
            .await
    }

    /// The runners registered in `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn runners(&self, organisation: &str) -> Result<Runners, Failure> {
        let path = format!("orgs/{}/runners", encode(organisation));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Removes the registration `id` from `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn remove_runner(&self, organisation: &str, id: u64) -> Result<(), Failure> {
        let path = format!("orgs/{}/runners/{id}", encode(organisation));
        self.call_empty(Method::DELETE, &path, None::<&()>).await
    }

    /// Makes a runner pool in `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn create_pool(&self, organisation: &str, pool: &NewPool) -> Result<Pool, Failure> {
        let path = format!("orgs/{}/pools", encode(organisation));
        self.call(Method::POST, &path, Some(pool), Operation::Other)
            .await
    }

    /// Replaces what the pool `name` of `organisation` admits.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn change_pool(
        &self,
        organisation: &str,
        name: &str,
        rules: &PoolRules,
    ) -> Result<Pool, Failure> {
        let path = format!("orgs/{}/pools/{}", encode(organisation), encode(name));
        self.call(Method::PUT, &path, Some(rules), Operation::Other)
            .await
    }

    /// The runner pools of `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn pools(&self, organisation: &str) -> Result<Pools, Failure> {
        let path = format!("orgs/{}/pools", encode(organisation));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Removes the pool `name` from `organisation`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn remove_pool(&self, organisation: &str, name: &str) -> Result<(), Failure> {
        let path = format!("orgs/{}/pools/{}", encode(organisation), encode(name));
        self.call_empty(Method::DELETE, &path, None::<&()>).await
    }

    /// The checks of `changeset`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn checks(
        &self,
        repository: &RepositoryRef,
        changeset: &str,
    ) -> Result<Checks, Failure> {
        let path = format!(
            "{}/changesets/{}/checks",
            repo_path(repository),
            encode(changeset)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The plan of the draft `draft` of `repository`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn plan(&self, repository: &RepositoryRef, draft: &str) -> Result<Plan, Failure> {
        let path = format!(
            "{}/drafts/{}/checks/plan",
            repo_path(repository),
            encode(draft)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The changeset the ref `name`, `main` or `last-green`, points at.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails, and with [`Failure::Denied`] where
    /// the ref is not set.
    pub async fn reference(&self, repository: &RepositoryRef, name: &str) -> Result<Ref, Failure> {
        let path = format!("{}/refs/{}", repo_path(repository), encode(name));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// The refs of `repository` the caller may read.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn refs(&self, repository: &RepositoryRef) -> Result<RefList, Failure> {
        let path = format!("{}/refs", repo_path(repository));
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Creates or moves the release ref `name`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn put_release_ref(
        &self,
        repository: &RepositoryRef,
        name: &str,
        body: &PutReleaseRef,
    ) -> Result<ListedRef, Failure> {
        let path = release_path(repository, name);
        self.call(Method::PUT, &path, Some(body), Operation::Other)
            .await
    }

    /// Deletes the release ref `name` where it points at `expected`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn delete_release_ref(
        &self,
        repository: &RepositoryRef,
        name: &str,
        expected: &str,
    ) -> Result<(), Failure> {
        self.delete_with_query(&release_path(repository, name), &[("expected", expected)])
            .await
    }

    /// The versions of the file at `path`, following only each version's first previous version
    /// where `first_parent` is set.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn history(
        &self,
        repository: &RepositoryRef,
        path: &str,
        first_parent: bool,
    ) -> Result<History, Failure> {
        let query = if first_parent {
            "?first_parent=true"
        } else {
            ""
        };
        let path = format!(
            "{}/history/{}{query}",
            repo_path(repository),
            encode_path(path)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }

    /// Which changeset introduced each line of the file at `path` as of the changeset `at`.
    ///
    /// # Errors
    ///
    /// Fails where the request or the server's answer fails.
    pub async fn blame(
        &self,
        repository: &RepositoryRef,
        at: &str,
        path: &str,
    ) -> Result<Blame, Failure> {
        let path = format!(
            "{}/changesets/{}/blame/{}",
            repo_path(repository),
            encode(at),
            encode_path(path)
        );
        self.call(Method::GET, &path, None::<&()>, Operation::Other)
            .await
    }
}

fn repo_path(repository: &RepositoryRef) -> String {
    format!(
        "orgs/{}/repos/{}",
        encode(&repository.organisation),
        encode(&repository.repository)
    )
}

fn release_path(repository: &RepositoryRef, name: &str) -> String {
    format!(
        "{}/refs/release/{}",
        repo_path(repository),
        encode_path(name)
    )
}

fn draft_path(repository: &RepositoryRef, draft: &str) -> String {
    format!("{}/drafts/{}", repo_path(repository), encode(draft))
}

fn draft_file(repository: &RepositoryRef, draft: &str, path: &str) -> String {
    format!(
        "{}/drafts/{}/files/{}",
        repo_path(repository),
        encode(draft),
        encode_path(path)
    )
}

/// Sends what `request` builds until the answer is neither 429 nor 503, or [`BUSY_TRIES`]
/// answers have come, waiting before each new try as [`busy_wait`] says. Returns the last answer
/// and how many tries it took.
async fn send_when_free(
    request: impl Fn() -> RequestBuilder,
) -> Result<(Response, u32), reqwest::Error> {
    let mut tries = 1;
    loop {
        let response = request().send().await?;
        let busy = matches!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        );
        if !busy || tries == BUSY_TRIES {
            return Ok((response, tries));
        }
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let wait = busy_wait(tries, retry_after, jitter());
        tokio::time::sleep(Duration::from_millis(wait)).await;
        tries += 1;
    }
}

/// The failure the answer `status` with `body` means for `operation`.
fn refused(status: StatusCode, body: &[u8], operation: Operation) -> Failure {
    let problem = serde_json::from_slice(body).unwrap_or_else(|_| crate::wire::Problem {
        kind: "about:blank".to_owned(),
        title: String::new(),
        status: status.as_u16(),
        detail: format!("the server answered {status}"),
        paths: Vec::new(),
        answer: None,
        attempt: None,
    });
    Failure::from_problem(operation, status.as_u16(), &problem)
}

/// The failure of a landing of `draft` nobody can say the outcome of, because of `cause`.
fn not_known(draft: &str, cause: &str) -> Failure {
    Failure::Other(format!(
        "whether `{draft}` landed is not known; `ch log` shows what is on main: {cause}"
    ))
}

/// What the answer `status` with `body` says of a landing.
fn landing_answer(status: StatusCode, body: &[u8]) -> Result<Landed, Failure> {
    if !status.is_success() {
        return Err(refused(status, body, Operation::Land));
    }
    serde_json::from_slice(body)
        .map_err(|error| Failure::Other(format!("the server's answer to a landing: {error}")))
}

/// Bits no other call gives, from the keys the standard library draws from the system for its
/// hash maps. They keep callers apart and are no secret.
fn jitter() -> u64 {
    RandomState::new().build_hasher().finish()
}

/// The id of a new attempt: a UUIDv7, which only has to be one its caller never used.
fn new_attempt() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let (high, low) = (jitter(), jitter());
    format!(
        "{:08x}-{:04x}-7{:03x}-{:04x}-{:012x}",
        (millis >> 16) & 0xffff_ffff,
        millis & 0xffff,
        high & 0xfff,
        0x8000 | (high >> 12) & 0x3fff,
        low & 0xffff_ffff_ffff
    )
}

/// How many milliseconds to wait after the busy answer to try `tries`: the `Retry-After` it named,
/// in seconds, and without one 1 second doubled with each try, plus up to a quarter of that taken
/// from `jitter`; never more than [`MAX_BUSY_WAIT`].
fn busy_wait(tries: u32, retry_after: Option<u64>, jitter: u64) -> u64 {
    let wait = match retry_after {
        Some(seconds) => seconds.saturating_mul(1000),
        None => {
            let base = 2_u64
                .saturating_pow(tries.saturating_sub(1))
                .saturating_mul(1000);
            base.saturating_add(jitter % (base / 4 + 1))
        }
    };
    wait.min(MAX_BUSY_WAIT)
}

/// Moves bytes the way `grant` says: its method, its URL and exactly its headers, with no token.
/// `body` is what an upload sends; the answer's bytes are what a download returns. An answer of
/// 429 or 503 is asked again as [`send_when_free`] says.
///
/// # Errors
///
/// Fails where the transfer fails or the store answers with a failure status; the message names
/// the status and how many tries were made, and never the grant's URL.
pub async fn transfer(
    http: &Client,
    grant: &TransferGrant,
    body: Vec<u8>,
) -> Result<Vec<u8>, Failure> {
    let method = match grant.method {
        TransferMethod::Get => Method::GET,
        TransferMethod::Put => Method::PUT,
    };
    let (response, tries) = send_when_free(|| {
        let mut request = http.request(method.clone(), &grant.url);
        for header in &grant.headers {
            request = request.header(&header.name, &header.value);
        }
        match grant.method {
            TransferMethod::Put => request.body(body.clone()),
            TransferMethod::Get => request,
        }
    })
    .await?;
    if !response.status().is_success() {
        return Err(Failure::Other(format!(
            "the object store answered {} (tries: {tries})",
            response.status()
        )));
    }
    Ok(response.bytes().await?.to_vec())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{StatusCode as Status, header};
    use axum::response::{IntoResponse, Response as Answer};
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// An object store that answers `busy`'s status to its first `busy.0` requests and `status`
    /// after them, with how many times it was asked and the last body put to it.
    struct Store {
        grant: TransferGrant,
        asked: Arc<AtomicU32>,
        put: Arc<Mutex<Vec<u8>>>,
    }

    async fn store(busy: (u32, Status), status: Status, method: TransferMethod) -> Store {
        let asked = Arc::new(AtomicU32::new(0));
        let put = Arc::new(Mutex::new(Vec::new()));
        let answer = {
            let asked = Arc::clone(&asked);
            move |body: &'static str| -> Answer {
                if asked.fetch_add(1, Ordering::SeqCst) < busy.0 {
                    (busy.1, [(header::RETRY_AFTER, "0")]).into_response()
                } else {
                    (status, body).into_response()
                }
            }
        };
        let on_get = answer.clone();
        let on_put = {
            let put = Arc::clone(&put);
            move |body: Bytes| {
                *put.lock().unwrap() = body.to_vec();
                std::future::ready(answer(""))
            }
        };
        let router = Router::new().route(
            "/object",
            get(move || std::future::ready(on_get("content"))).put(on_put),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/object?X-Amz-Signature=signed",
            listener.local_addr().unwrap()
        );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Store {
            grant: TransferGrant {
                method,
                url,
                headers: Vec::new(),
                expires_at: 0,
            },
            asked,
            put,
        }
    }

    #[tokio::test]
    async fn an_upload_and_a_download_succeed_where_the_store_answers_503_or_429_twice_first() {
        let http = Client::new();
        let upload = store(
            (2, Status::SERVICE_UNAVAILABLE),
            Status::OK,
            TransferMethod::Put,
        )
        .await;
        transfer(&http, &upload.grant, b"uploaded".to_vec())
            .await
            .unwrap();
        assert_eq!(upload.asked.load(Ordering::SeqCst), 3);
        assert_eq!(*upload.put.lock().unwrap(), b"uploaded");
        let download = store(
            (2, Status::SERVICE_UNAVAILABLE),
            Status::OK,
            TransferMethod::Get,
        )
        .await;
        let bytes = transfer(&http, &download.grant, Vec::new()).await.unwrap();
        assert_eq!(download.asked.load(Ordering::SeqCst), 3);
        assert_eq!(bytes, b"content");
        let limited = store(
            (2, Status::TOO_MANY_REQUESTS),
            Status::OK,
            TransferMethod::Get,
        )
        .await;
        let bytes = transfer(&http, &limited.grant, Vec::new()).await.unwrap();
        assert_eq!(limited.asked.load(Ordering::SeqCst), 3);
        assert_eq!(bytes, b"content");
    }

    #[tokio::test]
    async fn a_store_that_stays_busy_fails_after_the_tries_and_a_403_fails_at_once() {
        let http = Client::new();
        let busy = store(
            (u32::MAX, Status::SERVICE_UNAVAILABLE),
            Status::OK,
            TransferMethod::Get,
        )
        .await;
        let failure = transfer(&http, &busy.grant, Vec::new()).await.unwrap_err();
        assert_eq!(busy.asked.load(Ordering::SeqCst), BUSY_TRIES);
        let message = failure.to_string();
        assert!(
            message.contains("503") && message.contains("tries: 5"),
            "{message}"
        );
        assert!(!message.contains("signed"), "{message}");
        let expired = store((0, Status::OK), Status::FORBIDDEN, TransferMethod::Put).await;
        let failure = transfer(&http, &expired.grant, b"x".to_vec())
            .await
            .unwrap_err();
        assert_eq!(expired.asked.load(Ordering::SeqCst), 1);
        let message = failure.to_string();
        assert!(
            message.contains("403") && message.contains("tries: 1"),
            "{message}"
        );
    }

    /// A server that breaks each connection it reads a request from for which `answers` has none,
    /// and answers the others; with the attempt each request named.
    async fn landings(
        answers: Vec<Option<(u16, &'static str)>>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::clone(&attempts);
        tokio::spawn(async move {
            for answer in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"}") {
                    assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
                }
                let request = String::from_utf8(request).unwrap();
                let (_, body) = request.split_once("\r\n\r\n").unwrap();
                let landing: Landing = serde_json::from_str(body).unwrap();
                asked.lock().unwrap().push(landing.attempt);
                if let Some((status, body)) = answer {
                    let answer = format!(
                        "HTTP/1.1 {status} X\r\nretry-after: 0\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(answer.as_bytes()).await.unwrap();
                }
            }
        });
        (url, attempts)
    }

    /// Lands through the server at `url`.
    async fn land_at(url: &str) -> Result<Landed, Failure> {
        let http = Client::new();
        let repository = "o/r".parse().unwrap();
        Api::new(&http, url, "t").land(&repository, "d", "m").await
    }

    const LANDED: &str = r#"{"changeset":"c","position":1,"change":1,"version":1,"attempt":"a"}"#;

    #[tokio::test]
    async fn a_landing_whose_answer_is_lost_asks_again_with_the_same_attempt() {
        let unknown =
            r#"{"type":"about:blank","title":"","status":503,"detail":"d","answer":"unknown"}"#;
        let (url, attempts) = landings(vec![None, Some((503, unknown)), Some((200, LANDED))]).await;
        assert_eq!(land_at(&url).await.unwrap().changeset, "c");
        let first = attempts.lock().unwrap().clone();
        assert_eq!(first.len(), 3);
        assert!(
            first.iter().all(|attempt| *attempt == first[0]),
            "{first:?}"
        );
        // The control: another landing is another attempt, and one that is refused asks no more.
        let refused =
            r#"{"type":"about:blank","title":"","status":409,"detail":"moved","answer":"changed"}"#;
        let (url, attempts) = landings(vec![Some((409, refused)), Some((200, LANDED))]).await;
        let failure = land_at(&url).await.unwrap_err();
        assert_eq!(failure, Failure::LandingRejected("moved".to_owned()));
        let second = attempts.lock().unwrap().clone();
        assert_eq!(second.len(), 1);
        assert_ne!(second[0], first[0]);
    }

    /// Whether what `land_at` answers says that the outcome is not known.
    async fn outcome_unknown(answers: Vec<Option<(u16, &'static str)>>) -> bool {
        let (url, _) = landings(answers).await;
        match land_at(&url).await.unwrap_err() {
            Failure::Other(message) => {
                assert!(message.contains("is not known"), "{message}");
                true
            }
            failure => {
                assert_eq!(failure, Failure::Denied("no draft d".to_owned()));
                false
            }
        }
    }

    #[tokio::test]
    async fn a_draft_missing_once_a_landing_was_sent_leaves_its_outcome_unknown() {
        let missing = r#"{"type":"about:blank","title":"","status":404,"detail":"no draft d"}"#;
        let busy = r#"{"type":"about:blank","title":"","status":503,"detail":"busy"}"#;
        assert!(outcome_unknown(vec![None, Some((404, missing))]).await);
        assert!(outcome_unknown(vec![Some((503, busy)), Some((404, missing))]).await);
        // The control: a draft missing the first time never was there to land.
        assert!(!outcome_unknown(vec![Some((404, missing))]).await);
    }

    #[test]
    fn an_attempt_is_a_uuid_of_version_7_no_other_has() {
        let made: std::collections::BTreeSet<String> = (0..1000).map(|_| new_attempt()).collect();
        assert_eq!(made.len(), 1000);
        for attempt in made {
            let id: ledger::domain::field::Id = attempt.parse().unwrap();
            assert_eq!(id.to_string(), attempt);
        }
    }

    #[test]
    fn waits_the_retry_after_named_and_otherwise_doubles_from_one_second_within_the_bound() {
        assert_eq!(busy_wait(1, Some(3), u64::MAX), 3000);
        assert_eq!(busy_wait(1, Some(0), u64::MAX), 0);
        assert_eq!(busy_wait(1, Some(120), 0), MAX_BUSY_WAIT);
        assert_eq!(busy_wait(1, None, 0), 1000);
        assert_eq!(busy_wait(2, None, 0), 2000);
        assert_eq!(busy_wait(4, None, 0), 8000);
        assert_eq!(busy_wait(1, None, 250), 1250);
        assert_eq!(busy_wait(1, None, 251), 1000);
        assert_eq!(busy_wait(4, None, 2000), 10_000);
        assert_eq!(busy_wait(9, None, 0), MAX_BUSY_WAIT);
        assert_eq!(busy_wait(56, None, 0), MAX_BUSY_WAIT);
        assert_eq!(busy_wait(70, None, 0), MAX_BUSY_WAIT);
    }

    #[test]
    fn leaves_unreserved_characters_and_encodes_the_rest() {
        assert_eq!(encode("a-b.c_d~E9"), "a-b.c_d~E9");
        assert_eq!(encode("a b/c?d#é"), "a%20b%2Fc%3Fd%23%C3%A9");
    }

    #[test]
    fn keeps_the_slashes_between_path_segments() {
        assert_eq!(encode_path("src/a b.txt"), "src/a%20b.txt");
    }
}
