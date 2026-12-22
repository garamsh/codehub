# Interfaces

The ways clients reach the system, which are the `ch` CLI and the HTTP API behind it, what each may and may not do, and the events the system tells others.

## Current decisions

- **Two first-class interfaces** (ADR 0010, ADR 0026): a minimal CLI named `ch`, and the HTTP API described by OpenAPI. codehub builds no MCP server; anyone may build one outside codehub over the API.
- **Both are driving adapters** under `structure.md`. Each translates between its protocol and the application's driving ports, and holds no subject matter of its own. An operation is added to a port first; an interface then exposes it.
- **Complex work is server-side.** An interface hands a request to the server and reports the outcome. It does not orchestrate multi-step work, and it does not retry or compensate around the server's own steps. The server-side landing automation is described in `source-control.md`.
- **The client is kept to a few verbs.** GitHub's workflow and CLI grew too complex and this project does not carry that over. The verbs are listed in §`ch` verbs; a draft is named with `--draft <name>`, default `default`. Further verbs are open (ADR 0025). No verb of `ch` prompts, `login` excepted.
- **`ch` exits with a code that tells the failure apart:** 0 success, 1 any other failure, 2 usage, 3 not logged in or 401, 4 landing rejected (409 or 403 on `land`), a write refused because a precondition it carried no longer held (409 on a stage or a snapshot with `if`, ADR 0103), or `checks --wait` ended with a blocking check that did not pass, or timed out, 5 denied or not found on any other operation (403 or 404). Code 4 is read by the verb that ran: `land` for a rejected landing, `checks --wait` for checks that did not pass, and `edit` for a failed precondition. `ch run` alone exits otherwise, since codes 2 to 5 would be read as its command's (ADR 0051): the command's own code; 122 when its changes were not written back because a write was denied; 123 when they were not because the workspace moved or its instance closed; 124 when the run timed out or was cancelled; 125 when `ch` or the server failed before the command ran, a refusal included; 126 when something failed after the command started. `--json` tells a command's own code in that range from these. `ch --help` lists them.
- **A run is started and waited for over the API** (ADR 0051): `POST drafts/{draft}/runs` starts one; `GET runs/{id}` answers it, and with `wait=<seconds>`, at most 60, holds until it ends; `GET drafts/{draft}/runs/latest` answers the workspace's latest ended run; `GET runs/{id}/files` lists its output tree with a download grant each; `POST runs/{id}/cancel` cancels it. Every `runs/{id}` route answers only the run's principal and 404 to any other caller. `ch run` waits for the end, prints the output and then `exit <code>`, with no streaming, and an interrupt cancels the run. After a write-back it writes into the view only the files the view has not changed since it last recorded them, and names the others.
- **`ch` is released as an image, `codehub/ch`** (ADR 0086): `scratch` holding a statically linked `ch` at `/usr/local/bin/ch`, linux/amd64, tagged and pushed with the server and runner images, for other images to copy by digest.
- **Converting GitHub Actions workflows is not a verb of `ch`** (ADR 0104): the converter is its own binary, `actions-to-checks`, shipped beside `ch` in the `codehub/ch` image; it calls no server, prints the file on standard output and what it left out on standard error, or both as JSON with `--json`, and exits 0 when it printed a file, 1 when a workflow cannot be read and 2 on a usage error.
- **The CLI is named `ch`.** `hub` was rejected because Debian ships a package of that name, GitHub's old CLI.
- **The server API is HTTP with JSON, described by OpenAPI** (ADR 0015). `ch` and any other client call it; its bodies carry metadata, not object bytes.
- **Runners call the same HTTP JSON API** under `/v1/runner/`, as principals (ADR 0034, `runner.md`), and a job's agent calls the job API under `/v1/job/` with its job token (ADR 0090).
- **Object bytes move by presigned URL** (ADR 0015). The API issues a short-lived presigned URL and the client uploads or downloads the bytes directly to or from the S3-compatible object store, as runners already fetch images (`execution.md`, ADR 0008).
- **`ch` keeps one object cache per user** in `$XDG_CACHE_HOME/ch/objects/`, by address, bounded by `CH_CACHE_MAX_BYTES` (4 GiB by default, `0` for none) with the least recently used evicted; an object enters it only when its bytes hash to its address, and `ch open` copies each file from it, by reflink where the filesystem offers one, downloading only what it lacks (ADR 0084).
- **A view is a disposable directory of one workspace** (ADR 0048):
  - `ch open <dir>` writes the workspace's base with its changes applied into an empty or absent directory, so reopening a workspace elsewhere restores the work; `--prefix <path>` limits the view, and its snapshots, to the files under that path;
  - `status`, `diff`, `describe`, `restore`, `land` and `run` (ADR 0051) run in a view first snapshot it, sending every file changed since the last snapshot in one request, and no other command snapshots;
  - paths matched by `.codehub/ignore` in the repository, in gitignore syntax, are not snapshotted unless the base holds them;
  - a symbolic link is snapshotted as a link whose content is its target and laid out as one, never followed; a link whose target leaves the repository is refused, and no file is written through a link standing where a directory should be (ADR 0107);
  - the view keeps its own state in `.ch/` at its root, which is never snapshotted;
  - `land` in a view takes the description when `--message` is absent, closes the view, and a later command in it is refused and names `ch open`;
  - `discard` in a view closes the workspace and the view without sending the view's edits, and a view remembers its workspace's instance, so one whose workspace expired or was closed elsewhere is refused the same way (ADR 0075).
- **The CLI keeps three items of local state**: the server URL, the token and the selected `<org>/<repo>`, in `$XDG_CONFIG_HOME/ch/` with mode 0600 (ADR 0025), and a fourth item, a view's state, in the view (ADR 0048). Its object cache is not state (ADR 0084). Its output is human text by default and JSON with `--json`. It holds no PostgreSQL or S3 driver and moves object bytes with plain HTTP to presigned URLs (ADR 0025).
- **The server tells a caller who it is** (ADR 0085): `GET /v1/principal` answers the caller's principal `id` (ADR 0091) beside the `issuer` and `subject` the server verified the bearer token to be, and the `actor`, its `issuer` and `subject`, where the token names a bot that acts for the principal (ADR 0101); `ch` then shows the caller as the principal's bot. `ch` reads no token: `login` asks this before it saves anything, so a login the server does not accept stores nothing, and prints the id. The member API, `member add` and `member remove`, runner registration and `runner register` name a principal by its id.
- **The API is versioned in the path and described by OpenAPI 3.1** (ADR 0024). Its prefix is `/v1`, resources are under `/v1/orgs/{org}/repos/{repo}/…`, errors are RFC 9457 problem details, and callers present bearer tokens, except on the two probes and the metrics route below and the registry token endpoint, which also takes Basic.
- **Two probes sit outside `/v1` and need no token** (ADR 0045): `GET /healthz`, 200 while the process serves, and `GET /readyz`, 200 where PostgreSQL answers with a schema at least as new as the binary's latest migration and, in a role that holds one, the object store answers, each within 2 seconds, and otherwise 503 as a problem detail naming the dependency or the schema (ADR 0052). Every role that serves answers both, the worker included. Both are in the OpenAPI document.
- **`GET /metrics` sits outside `/v1` and needs no token** (ADR 0056): the Prometheus text format of the request, landing gate, outbound call, queue and database pool metrics, on every role that serves, the worker included. Routes are labelled by template, never by path. It is in the OpenAPI document.
- **Access failures are told apart by status** (ADR 0024): 401 without a valid token; 404 when the caller may not read the repository, so its existence is not disclosed; 403 when it may read but not perform the action; 409 for a landing conflict, a lost compare-and-swap or a failed precondition (ADR 0103), naming the paths. A process that protects itself answers too (ADR 0055): 413 when a body exceeds the limit; 429 with `Retry-After` past a principal's rate, on user routes only; 503 with `Retry-After` at the in-flight cap, and 503 without it for a request that timed out.
- **A repository's refs are `GET /v1/orgs/{org}/repos/{repo}/refs`** (ADR 0074). A release ref is created or moved by `PUT …/refs/release/{name}`, whose body names the target and either the expected changeset, to move, or optionally a folder, to create; it is removed by `DELETE` on the same path, with the expected changeset in the query (ADR 0032). A release ref bound to a folder is listed only to callers who may read that folder. A proposal ref is created or moved by `PUT …/refs/proposal/{name}`, whose body names the caller's draft, optionally the expected changeset, to move, and a message, and answers the changeset made of the draft; it is removed by `DELETE` on the same path, with the expected changeset in the query (ADR 0105).
- **Deleting a repository or an organisation** is `DELETE /v1/orgs/{org}/repos/{repo}` or `DELETE /v1/orgs/{org}`, answered 200 with when the purge is due, and is undone by `POST …/undelete` on the same path until then; a deleted repository answers 404 everywhere else, and creating one under a held name is 409 (ADR 0072).
- **Creating a repository answers its id beside its name** (ADR 0043). The id is the repository's never-reused identity, and the AuthZEN `grn` profile names the repository by it.
- **Teams and public repositories are administered beside members** (ADR 0105): `PUT` and `DELETE` on `/v1/orgs/{org}/teams/{team}`, `…/teams/{team}/members` and `/v1/orgs/{org}/repos/{repo}/teams/{team}/grants`, and on `/v1/orgs/{org}/repos/{repo}/public`, each by an admin of the organisation; the deletes name the principal, the prefix and the access in the query (ADR 0032).
- **In external authorisation mode every member endpoint answers 403** (ADR 0030, ADR 0024), the team and public ones included: no caller may administer members through codehub, and the problem detail says members are administered outside codehub, so a client tells it from a denied grant. A request without a valid token is still 401.
- **The registry token endpoint** is `GET /v1/registry/token` (ADR 0053), under the Distribution token authentication specification, and is the one route that also accepts HTTP Basic, whose password is the access token. It takes `service`, which must be present and the configured one (otherwise 400), and up to 16 `scope` parameters (otherwise 400), none meaning a token that grants nothing. It answers 200 with `token`, `access_token`, `expires_in` and `issued_at`, 401 with `WWW-Authenticate: Basic` without a valid credential, 405 with `Allow: GET` to `POST`, and 404 while the registry is not configured. Denied, unknown and malformed scopes are left out of the token alike.
- **The API documents are committed in `crates/api-spec`**, the published specification the server, the runner and a job agent share (ADR 0090): `openapi.json`, the codehub API, served at `/v1/openapi.json`, where a test asserts the served document equals it; and `job.json`, the job API under `/v1/job/`, versioned apart from it and not served. A test asserts every route is in exactly one of them. Landing is a synchronous request in M2.
- **No operation of the API takes a request body on DELETE** (ADR 0032). What identifies the target goes in the path or the query, with the field names the body would have had, and a missing or malformed query parameter is a 400 problem detail.
- **The server binary is `codehub`**, bound to `127.0.0.1` unless configured otherwise (ADR 0024). It runs as one role named by a subcommand: `api` (`/v1` except `/v1/runner/` and `/v1/job/`, the registry token endpoint `/v1/registry/token` among them), `runner-api` (`/v1/runner/` and `/v1/job/`), `worker` (the directory outbox and the owed checks), `migrate` (applies the migrations and exits), `bundle export` and `bundle import` (an operator's command that runs once and exits, ADR 0071) or `all`, which is also what no subcommand means; each role takes only its own options, and the roles share only PostgreSQL and the object store (ADR 0052).
- **`ch` takes its token from a file path or an environment variable naming it, and may exchange it by RFC 8693** at a configured token endpoint for a configured audience; the exchanged token is held in memory only. With a source `ch` reads the token on every invocation, does no login, and neither reads nor writes a token in its state file; `--server` (`CH_SERVER`) overrides the stored server. Device-grant login stays for standalone mode (ADR 0031).
- **`ch` authenticates at the token endpoint of its exchange as a client, by HTTP Basic, where given a client identifier and secret.** Both are optional and go together. Keycloak, the first issuer the exchange ran against, refuses an exchange from an unauthenticated caller, so a subject token alone is not enough there; an issuer that wants none is served by giving none.
- **Events are CloudEvents 1.0 in structured content mode** (ADR 0099), typed `codehub.<resource>.<action>.v1`. An event says what happened and where, carries no content and is no command; a receiver reads the rest through the API with its own permissions. The first release fixes one, `codehub.release.created.v1`, when a release ref is created, naming the organisation, the repository, the release ref and its changeset. Other events, and JUnit and SARIF results, are issue #435's.
- **Credentials are not decided here.** What the server accepts is in `access.md`; interfaces carry what it defines.

### `ch` verbs

The verbs as `crates/ch/src/cli.rs` defines them. Every verb also takes `--json` and the token-source options of ADR 0031: `--token-file`, `--token-env`, `--server`, `--exchange-endpoint`, `--exchange-audience`, `--exchange-client-id` and `--exchange-client-secret`.

| Verb | What it does | Decided by |
|---|---|---|
| `login <server> --issuer <url> [--client-id <id>]` | Logs in through the issuer's Device Authorization Grant, as the client `ch` unless `--client-id` names another, and stores the server and the token once `GET /v1/principal` accepts it | ADR 0025, ADR 0085 |
| `use <org>/<repo>` | Selects the repository later verbs act on | ADR 0025 |
| `put <path> <file> [--executable] [--draft <name>]` | Stages a file in a draft, with the executable bit where `--executable` is given; refused inside a view with exit 2 | ADR 0025, ADR 0048 |
| `put --delete <path> [--draft <name>]` | Stages a path's deletion in a draft; refused inside a view with exit 2 | ADR 0025, ADR 0048 |
| `land [--message <text>] [--draft <name>]` | Lands a draft, `-m` short for `--message`; in a view, lands the view's workspace, takes the description when `--message` is absent, and closes the view | ADR 0025, ADR 0048 |
| `discard [--draft <name>]` | Closes the workspace without landing it; in a view, closes the view too | ADR 0075 |
| `find [<pattern>] [--prefix <path>]` | Lists the paths of `main` matching a gitignore-syntax pattern, one per line; `--json` carries the changeset and each file's kind and content address; no match is exit 0 with nothing printed, an unset `main` exit 5 | ADR 0062 |
| `edit <path> --old <text> --new <text> [--all] [--draft <name>]` | Replaces exact text in the draft's file and stages the result; refused inside a view with exit 2; text that is absent, or occurs more than once without `--all`, is exit 1; a file the draft does not hold is exit 5; a change recorded to the file between its read and its stage refuses the stage with exit 4, naming the path | ADR 0062, ADR 0103 |
| `open <dir> [--draft <name>] [--prefix <path>]` | Writes the workspace as a view into an empty or absent directory | ADR 0048 |
| `status` | Lists the paths the view's workspace changes | ADR 0048 |
| `diff [<path>]` | Shows the view's changes against its base, as the server computes them | ADR 0048 |
| `describe <message>` | Sets the description of the view's workspace | ADR 0048 |
| `restore <path>` | Returns a path to the base's content, in the workspace and in the view | ADR 0048 |
| `log <path> [--first-parent]` | Lists the versions of a file, newest first, each line a changeset's content address and the first line of the landing message the server answers with; `--json` carries the whole message; `--first-parent` follows only the first version each was made from | ADR 0025, ADR 0081 |
| `blame <path> [--at <changeset>]` | Names the changeset, time and author that introduced each line of a file, at `main` where `--at` is absent | ADR 0081 |
| `read <path>` | Writes a file's bytes to standard output | ADR 0025 |
| `org create <org>` | Creates an organisation | ADR 0025 |
| `org delete <org>` | Deletes an organisation and its repositories, undeletable until the purge is due | ADR 0072 |
| `org undelete <org>` | Undeletes an organisation and the repositories deleted with it | ADR 0072 |
| `repo create <org>/<repo>` | Creates a repository | ADR 0025 |
| `repo delete <org>/<repo>` | Deletes a repository, undeletable until the purge is due | ADR 0072 |
| `repo undelete <org>/<repo>` | Undeletes a repository | ADR 0072 |
| `member add <subject> [--issuer <issuer>] [--role <role>] [--read <prefix>]... [--write <prefix>]... [--run] [--image-pull] [--image-push] [--release] [--propose]` | Makes a principal a member of the selected repository's organisation, as `admin` or `member` (the default), and grants it access to the repository; `--issuer` defaults to the caller's own | ADR 0025, ADR 0051, ADR 0053, ADR 0074, ADR 0105 |
| `member remove <subject> [--issuer <issuer>] [--read <prefix>]... [--write <prefix>]...` | Removes a member, or only the grants named | ADR 0025 |
| `runner register <principal id> [--label <label>]... [--repo <repo> \| --pool <pool>]` | Registers a principal as a runner of the organisation: into the pool `--pool` names, the pool `repository-<id>` of one repository with `--repo`, or the pool `default`; prints the registration's id | ADR 0034, ADR 0080, ADR 0091 |
| `runner list` | Lists the organisation's runners: id, `pool:<name>`, principal id and labels | ADR 0034, ADR 0080 |
| `runner remove <id>` | Removes a registration | ADR 0034 |
| `pool create <pool> --kinds <checks\|runs\|both> --isolation <none\|container\|vm> [--repo <repo>]...` | Makes a runner pool of the organisation, admitting the repositories named or, without any, all of them | ADR 0080 |
| `pool change <pool> --kinds <kinds> --isolation <isolation> [--repo <repo>]...` | Replaces what a pool admits | ADR 0080 |
| `pool list` | Lists the organisation's pools: name, kinds, least isolation and repository ids | ADR 0080 |
| `pool remove <pool>` | Removes a pool that has no registrations | ADR 0080 |
| `run [--draft <name>] [--prefix <path>] [--add <path>]... [--output <path>]... -- <command>...` | Runs a command on a runner against the workspace, writes its changes back and exits with its code | ADR 0051 |
| `fetch <path> [<dest>] [--draft <name>] [--run <id>]` | Downloads a file, or the files under a directory, of a run's output tree: the run `--run` names, or otherwise the workspace's latest ended run | ADR 0051 |
| `checks [<changeset>] [--wait] [--timeout <seconds>]` | Shows the check results of a changeset, the head of `main` by default, and `last-green`; `--wait` polls until every check has ended, giving up after `--timeout`, 600 by default | ADR 0035 |
| `checks plan [--draft <name>]` | Prints for the draft each check in `needs` order, whether it would run or is a cache hit, and why | ADR 0049 |
| `refs` | Lists the selected repository's refs: name, changeset and, where it names one, folder | ADR 0074 |
| `release <name> [<changeset>] [--folder <folder>]` | Creates or moves the release ref `release/<name>` to the changeset, or to `last-green` (that of the ref's folder) where it is absent; `--folder` names the folder whose `last-green` bounds a new ref | ADR 0074 |
| `release --delete <name>` | Deletes the release ref `release/<name>` | ADR 0074 |

## Built

- **`ch`**: the verbs above (`crates/ch/src/cli.rs`), their exit codes, `ch run`'s included, listed by `ch --help`; views (`crates/ch/src/view.rs`); the object cache (`crates/ch/src/cache.rs`); token sources and the RFC 8693 exchange (`crates/ch/src/token.rs`); the device grant (`crates/ch/src/login.rs`); `ch edit` sends the entry it read as a `path` precondition and exits 4 where it no longer holds (ADR 0103, `crates/ch/src/command/edit.rs`).
- **`ch` as a release image, `codehub/ch`** (ADR 0086): `deploy/ch.Dockerfile`, pushed by the release workflow `.github/workflows/release.yml` with the server and runner images; `docs/guide/deployment.md` says how another image copies it.
- **`actions-to-checks`** (ADR 0104): `crates/actions-to-checks`, at `/usr/local/bin/actions-to-checks` in the `codehub/ch` image beside `ch`.
- **The HTTP API**: the routes of `crates/adapter-http/src/lib.rs`, `/v1/registry/token`, `/healthz`, `/readyz`, `/metrics` and `/.well-known/jwks.json` among them, described by `crates/api-spec/openapi.json` and `crates/api-spec/job.json`.
- **`GET /v1/principal`** answers `id`, `issuer` and `subject` (`crates/adapter-http/src/principal.rs`); the member API, runner registration and the verbs `member` and `runner register` name a principal by its id (ADR 0091).
- **The server's roles** `api`, `runner-api`, `worker`, `migrate`, `bundle` and `all` (`crates/codehub/src/settings.rs`).

## Decided, not built

- **Events**: the CloudEvents envelope and `codehub.release.created.v1` (ADR 0099).
- **The `actor` in `GET /v1/principal`** and `ch` showing the caller as a principal's bot (ADR 0101).

## Rationale

- Why two first-class interfaces over server-side work: ADR 0010; why neither is an MCP server: ADR 0026.
- Why `ch` is released as an image to copy from: ADR 0086.
- The token sources and exchange of `ch`: ADR 0031.
- Why `ch` learns who it is from the server and not from a token: ADR 0085. Why the answer and the member API carry the principal's id: ADR 0091. Why it names the acting bot beside the principal and not as a principal: ADR 0101.
- Why `find` matches paths in the client and `edit` replaces exact text: ADR 0062.
- Why the probes sit outside `/v1` and need no token: ADR 0045.
- Why interfaces are adapters over shared ports: ADR 0001 and `structure.md`.
- Why HTTP with JSON and presigned URLs for object bytes, and what would show it wrong: ADR 0015. It was decided before authentication on the API and the runner-to-server transport were settled, although this document's earlier open question tied the choice to them; ADR 0015 names a second transport added on the same endpoint for either of them as a sign the decision was wrong.
- Why an agent works in a disposable view snapshotted by each `ch` command, with no staging, and the alternatives not taken: ADR 0048.
- Why `ch run` waits rather than streams, and why it has exit codes of its own: ADR 0051.
- Proposal refs, teams and public repositories in the API, and `member add --propose`: ADR 0105. Release refs and `ch release`: ADR 0074. Discarding a workspace: ADR 0075. History through merges and blame: ADR 0081. The per-user object cache over none, one per repository and hard links into a view: ADR 0084.
- Events as structured CloudEvents with a versioned type and the release event first, over a format of codehub's own, binary mode and the whole catalogue now: ADR 0099.
- The M2 verbs, local state and output format, and the alternatives not taken: ADR 0025. The API's version, description and status codes: ADR 0024. The documents in `crates/api-spec` and the job API's own prefix and version: ADR 0090. Why DELETE carries no body: ADR 0032.

## Open questions

Each is settled in an ADR when the project takes a side (`docs/architecture/README.md` rule 4).

- **How an event is delivered, and its `source`** (ADR 0099, raised on issue #447). Options: HTTP POST to endpoints the operator configures, under the CloudEvents HTTP binding, from an outbox written in the release's transaction as repository changes are (ADR 0044); a feed a receiver polls; both. Recommendation: the outbox and configured endpoints, delivered at least once, with `source` the repository as `/<org>/<repo>` under the server's URL.
- **Further verbs of `ch`** beyond those in M2 (ADR 0025) and those ADRs 0048, 0049, 0051 and 0062 add. Options: a fixed small set; a small set plus an alias or plugin mechanism. Recommendation: a fixed small set.
- **Searching file content.** `find` matches paths only (ADR 0062). Options: a search the server answers; keep to opening a view and searching it with the caller's own tools. Recommendation: the view, until agents without one are seen to need content search.
- **A lazy view.** A view materialises every file of its base (ADR 0048). Options: keep materialising; a lazy filesystem view, FUSE-like, fetching files on first read behind the same verbs. Recommendation: the lazy view once materialising a view is measured to dominate an agent's time on a real repository.
- **Streaming and long-running operations**, such as reporting a landing and its post-land checks. Options: long-poll; server-sent events; a status resource the client polls. Recommendation: none yet; ADR 0010 counts repeated polling around one workflow as a sign of a wrong unit of work, so the choice is made per operation with that in view.
