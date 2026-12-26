# ADR 0127: The web screens are a static app served by a `web` role that signs in by OIDC code with PKCE, keeps the tokens in one sealed cookie and forwards to `/v1`

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub has two first-class interfaces, `ch` and the HTTP API (ADR 0026). Moving an organisation's repositories off GitHub needs screens a person opens in a browser at `codehub.garam.sh`: a repository's files, its changes and its checks (issue #446, the web rows; drawings on the branch `design/web-ui`). Issue #591 is the first of them: the role that serves the screens, signing in, and the top bar every later screen stands on.

The lead decided on issue #591:

1. The screens are a static React and TypeScript app built with Vite, in `web/`, not drawn by the server. Colours, fonts and the bots' faces take the values of `lib/design` in the public `garamsh/garam`, copied into `web/` as far as needed with the commit they came from, so that codehub's build does not depend on another repository.
2. A new role `web` of the `codehub` binary serves the static files and signs people in, from the one server image. `all` runs it too and it is off where its settings are not given. It is only a guest of the public `/v1` and knows neither the database nor `app`.
3. Signing in is the standard OIDC authorisation code flow with PKCE (`S256`), `state` and `nonce`, naming no provider in code. It asks for codehub's audience with `resource` (RFC 8707), whose value is a setting and which is not sent where it is empty, and **uses only an access token whose audience is codehub's from the start.** It holds no session token that can do other things at the issuer, and does no RFC 8693 exchange on the web. A new access token comes from a refresh token; without one, signing in again at expiry. A token is not assumed to name an organisation: the organisation always comes from the request's path.
4. **No token reaches the browser.** The session is one cookie the server seals (`__Host-`, `HttpOnly`, `Secure`, `SameSite=Lax`), with no new store on the server. The sealing key comes by the two existing ways, Transit and a key file. Several tabs refreshing at once do not sign the person out, an issuer that takes each refresh token once included, and the method with several servers and its limits are written here.
5. The screens call `/web/api/*`, which the `web` role forwards to `/v1/*` with the token attached. A request that changes something is taken only where its `Origin` is the role's own. `/v1/runner`, `/v1/job`, `/v1/registry` and `/v1/npm` are not forwarded.
6. A file's content is fetched from the object store by the `web` role and handed on, up to 2 MiB to view, as `text/plain` with `nosniff`, so the store's CORS stays closed. Downloading keeps the signed URL of today. The role fetches only a URL `/v1` gave it; the browser cannot name one.
7. The CSP allows the role's own origin alone, and a repository's text (a README and the like) is never put into the page as HTML.

Signing in with a garam account waits on a change on garam's side, after garam's release; the role is built and tested against Dex and does not wait for it.

The lead then took the choices below as proposed on issue #591 (lead decision of 2026-12-27) and changed six of them: Node's line is 26, the current LTS since 2026-10-28, not 24, which has been in maintenance since 2026-10-20 (nodejs/Release, `schedule.json`); the session's lifetime is a setting named with its unit; signing out takes the same lock as refreshing; the limit that the server cannot revoke a sealed cookie is written here; the role fetches file content at the store's public address; and the chart refuses to render the role without a metrics port.

What this ADR adds to those decisions, and the alternatives not taken:

- **Refreshing under several tabs.** A refresh token that the issuer takes once is lost to the second of two refreshes sent with it, and an issuer that detects reuse revokes the token the first one received. A store shared by the servers would let them agree; decision 4 excludes it. So the browser sends one refresh at a time (below), and each server keeps, for a short while, what it last received for a refresh token. Not taken: refreshing inside a forwarded request, where two tabs' requests reach two servers with the same token; a lock in PostgreSQL, which is the store decision 4 excludes.
- **Opening the cookie under Transit.** Transit never hands out its key, so every request would open the cookie by a call to OpenBao. A server keeps the sessions it opened in memory, by the cookie's digest and no longer than its access token lives, so OpenBao is called once per new cookie per server. Not taken: a data key unwrapped by Transit at start and held in memory, which puts the key in the process ADR 0111 keeps it out of.
- **Authenticating the role to the issuer.** ADR 0124 removed the shared secrets codehub held, so the role takes no client secret. It authenticates by `private_key_jwt` (RFC 7523) through ADR 0068's signer where the issuer offers it, and as a public client, PKCE alone, where it does not; Dex, the tested issuer, offers no `private_key_jwt`.
- **Reading the access token.** An opaque token cannot be shown to be codehub's alone. The role takes a JWT access token only, verified against the issuer's keys from its discovery document; an install verifying by introspection (ADR 0029) runs no `web` role until a need is shown.
- **Embedding the app in the binary.** `cargo build` would then need Node and the app's build; the image copies the built app beside the binary instead, and the role reads it from a directory.

## Decision

### The app

- **`web/` holds the app**: React and TypeScript, built by Vite into static files with content-hashed names under `assets/` and one `index.html`. Design values copied from `garamsh/garam`'s `lib/design` name the commit they came from.
- **Its toolchain** is Node's LTS line named in `web/.node-version`, 26 to start; npm with a committed `package-lock.json`, installed by `npm ci`; Vitest for its tests; `tsc --noEmit` for types; Biome for format and lint; Playwright with Chromium for the browser tests. `make web` builds it and runs format, types and tests, and `make ci` runs `make web`.
- **The browser tests** sign in against Dex through the role and run beside `make e2e` as `make e2e-web`.
- **The app reads only `/auth/*`, `/web/api/*` and `/web/content/*`** of its own origin, and shows a repository's text as text.

### The role

- **`codehub web` serves the app and signs in**, on its own address, `--web-listen` (`CODEHUB_WEB_LISTEN`); `all` runs it on that address where `--web-public-url` is given and not otherwise. It opens no database and calls the API at `--web-api-url` (`CODEHUB_WEB_API_URL`), the base under which `/v1` is served. It is not held back by the schema's version (ADR 0052): it has none.
- **Its public origin** is `--web-public-url` (`CODEHUB_WEB_PUBLIC_URL`), `https` except on a loopback host, with no path. The redirect URI it registers is that origin's `/auth/callback`.
- **Its probes and `/metrics` are on its metrics address alone** (`--metrics-listen`, ADR 0125), which the role requires, since the routes send `/` to it and a probe there would be public (ADR 0060). This narrows ADR 0045 for this role.
- **Its static files** are read from `--web-root` (`CODEHUB_WEB_ROOT`), `/usr/share/codehub/web` in the server image. `/assets/*` is answered with `Cache-Control: public, max-age=31536000, immutable`; any other path not under `/auth/`, `/web/api/` or `/web/content/` is answered with `index.html` and `Cache-Control: no-cache`, so the app draws the screen the path names.

### Signing in

- **The issuer is a setting**, `--web-issuer`, read through its discovery document at start and again while the role runs; the role is not ready until it has read it once. The client is `--web-client-id`, the scope `--web-scope` (`openid offline_access` by default), the resource `--web-resource`, sent where given, and codehub's audience `--web-audience`.
- **The client authenticates by `private_key_jwt`** through the signer of ADR 0068 where `--web-client-auth private-key-jwt` is given, and as a public client where it is `none`, the default. There is no client secret.
- **`GET /auth/login?return_to=<path>`** makes a `state`, a `nonce` and a PKCE verifier, each of 32 random bytes, seals them with the return path into the cookie `__Host-codehub-login` for 10 minutes, and redirects to the issuer's authorisation endpoint with `code_challenge_method=S256`. A return path is kept only where it starts with one `/`, followed by neither `/` nor `\`, and holds no control character; otherwise it is `/`.
- **`GET /auth/callback`** clears `__Host-codehub-login` in every answer. It refuses, with 400 and a page that signs nobody in, a callback without that cookie, one whose `state` differs, an error from the issuer, and a code the token endpoint refuses. A code used twice is refused by the issuer and, since the first callback cleared the cookie, before the issuer is asked.
- **The token response is taken only where**: the ID token's signature verifies against the issuer's keys, its `iss` is the issuer, its `aud` holds the client and its `nonce` is the one sealed; the access token is a JWT whose signature verifies against the same keys, whose `iss` is the issuer and whose `aud` is codehub's audience alone, a string or a one-element array; and `GET /v1/principal` accepts the access token. Anything else is refused with 400 and nothing is kept. The ID token is not kept.

### The session

- **The session is the cookie `__Host-codehub`**, `Path=/`, `HttpOnly`, `Secure`, `SameSite=Lax`, holding the access token, its expiry, the refresh token where one was given, the person's name to show (the ID token's `name`, else `preferred_username`, else `email`, else `sub`) and the session's end. The session ends at `--web-session-lifetime-seconds` (`CODEHUB_WEB_SESSION_LIFETIME_SECONDS`, 43200 by default, 12 hours) after signing in, named with its unit as `CODEHUB_JOB_TOKEN_LIFETIME_SECONDS` and `CODEHUB_GRANT_EXPIRY_SECONDS` are, or, without a refresh token, when the access token expires.
- **The cookie is sealed by `--web-sealer`**: `file`, a 256-bit key whose standard base64 form is in `--web-key-file`, with AES-256-GCM, a random nonce per cookie and the cookie's name as associated data; or `transit`, the Transit key `--web-transit-key` (`codehub-web` by default, type `aes256-gcm96`) over ADR 0068's Transit session, with the cookie's name encrypted ahead of the content. Its first byte names its form, as ADR 0111's values do. There is no unsealed mode: the role does not start without a sealer.
- **A server keeps the sessions it opened under Transit** in memory, by the SHA-256 of the cookie, until the access token's expiry, at most 10,000 of them. It is a cache: a server that restarts opens each cookie again.
- **A cookie that does not open, has ended, or was sealed under another key** is no session: the role clears it, answers `/web/api/*` and `/web/content/*` with 401, and the app sends the person to `/auth/login`.
- **A sealed cookie larger than 4096 bytes** is not set: signing in fails with 502 naming the size, and the issuer's tokens are too large for this role.
- **All servers of the role use the same key**, so any of them opens a cookie another sealed. Changing the key file signs everyone out; Transit keeps its earlier versions, so rotating its key does not.
- **`GET /auth/session`** answers the name to show, the session's end and the garam link, `--web-garam-url` where given, or 401. It is what the top bar reads.
- **`POST /auth/logout`**, with the role's own `Origin`, clears the cookie, forgets what the server keeps for the cookie's refresh token (below), and revokes that refresh token, the one in the cookie the request carries, at the issuer's `revocation_endpoint` (RFC 7009) where the discovery document names one.
- **The app signs out under the lock it refreshes under**, `codehub-refresh` (below), so a refresh another tab started ends before the logout is sent: its answer cannot set the session cookie again after the logout cleared it, and the refresh token the logout revokes is the newest one, not the one that refresh replaced.
- **The server cannot revoke a sealed cookie.** A copy of the cookie taken before signing out stays usable until its access token expires, and where the issuer takes no revocation, its refresh token keeps refreshing until the session's end. This is the cost of decision 4's keeping no store on the server; a store of revoked sessions is what would remove it.

### Refreshing

- **Only `POST /auth/refresh` refreshes**, with the role's own `Origin`. Where the access token has more than 60 seconds left, it answers 204 and asks nothing; otherwise it uses the refresh token once, seals the new tokens into a new cookie and answers 204. A refused refresh clears the cookie and answers 401. A forwarded request never refreshes.
- **The app sends one refresh at a time per browser**: it takes the Web Locks API lock `codehub-refresh`, shared by the browser's tabs, before calling `/auth/refresh`, 60 to 90 seconds before the access token's expiry and on a 401 from `/web/api/*`, which it then sends again once. A tab that waited for the lock finds a cookie the first one already renewed, and its refresh asks nothing.
- **A server keeps for 60 seconds what a refresh token gave it**, by the token's SHA-256, and answers a second refresh with that token with the cookie it already made, without asking the issuer again; two refreshes with one token on one server are made one. This covers a browser without the lock and requests the app did not make.
- **With several servers** the lock is what keeps one refresh token from being sent twice: no server knows what another received. The limits: a browser without the Web Locks API whose tabs reach two servers within the same second may use a refresh token twice, and a person signed in on two browsers holds two sessions, each refreshed apart; a refresh whose answer is lost after the issuer took the token signs that browser out.

### Forwarding

- **`/web/api/<path>` is forwarded to `<api url>/v1/<path>`** with its query, method and body, the body limited as the API limits it (ADR 0055), with `Authorization: Bearer` and the request's `Accept`, `Content-Type`, `If-Match` and `If-None-Match`, and nothing else the browser sent. The answer is handed back with its status, body, `Content-Type`, `ETag`, `Location`, `Retry-After` and `Cache-Control`, and nothing else; `Set-Cookie` and `WWW-Authenticate` never.
- **A path is forwarded only in normal form**: one with an empty segment, `.` or `..`, or a percent-encoded `/`, `\` or `.`, is 404. **`runner`, `job`, `registry` and `npm` as the first segment are 404** and never reach `/v1`.
- **A request other than `GET` and `HEAD`** is taken only where its `Origin` header is the role's public origin exactly; otherwise 403, before the cookie is opened. A request without a session is 401 and reaches nothing.

### File content

- **`GET /web/content/orgs/{org}/repos/{repo}/files/{*path}`**, with the query `/v1`'s file route takes, asks `/v1/orgs/{org}/repos/{repo}/files/{*path}` and fetches the download URL that answer gives, with a 2 MiB limit on what it reads. It answers the bytes with `Content-Type: text/plain; charset=utf-8`, `X-Content-Type-Options: nosniff` and `Cache-Control: private, no-store`; a file larger than 2 MiB, or one kept as chunks, is 413, and the app offers the download URL of `/v1`'s answer instead.
- **The only URL fetched is the one in `/v1`'s answer.** The route takes no URL, and the role follows no redirect from the store.

### What every answer carries

- `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'`, `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`.
- **No token, cookie, code, `state` or verifier is written** to an answer's body, a log line, a span or a URL the role makes, the redirect to the issuer's authorisation endpoint apart, which carries the `state` and the PKCE challenge it is for.

### Deployment

- **The role fetches file content at the object store's public address.** The download URL `/v1` answers is signed for `CODEHUB_S3_PUBLIC_ENDPOINT` where that is given (the chart's `s3.publicEndpoint`), since SigV4 signs the host, so the role's pods must reach the store at that address, from inside the cluster too; `docs/guide/deployment.md` says so where it describes the role.
- **The server image holds the built app** at `/usr/share/codehub/web`, built from `web/` in a stage of `deploy/server.Dockerfile`.
- **The chart's `web` values**, off by default, deploy a Deployment and a Service for the role, and the `HTTPRoute` sends `/`, `/assets`, `/auth` and `/web/api` to it; `/v1/` and `/.well-known/` go where they go today. The chart renders as before while `web` is off, and refuses to render with `web` on and `metrics.port` empty, since the role does not start without its metrics address and the render is where that is seen before deploying. This adds those paths to ADR 0060's routes, as ADRs 0068 and 0122 added theirs.

## Consequences

- The role is the one part of codehub that is an OAuth client of the issuer; the core stays a resource server (ADR 0006), and the API learns nothing new: the role's requests are bearer requests like `ch`'s.
- An issuer serving the role must issue JWT access tokens whose `aud` is codehub's alone to the role's client, by `resource` or by its own means; Dex does it by a scope, which is a setting, so the code names no provider.
- An install with OpenBao needs the Transit key `codehub-web` and a role that may `update` its `encrypt` and `decrypt` paths, as ADR 0111's `codehub-secrets` needs.
- A token too large for one cookie cannot be used by this role; the failure names the size.
- Every forwarded request counts against the person's rate (ADR 0055) as their own, since it carries their token.
- Node and npm become build dependencies of the server image and of `make ci`; neither runs in the image.
- ADR 0026 stands: the screens add no operation the API lacks, and an operation is added to the API first.

## Signs the decision was wrong

- People are signed out while working in several tabs, which says one refresh token was used twice.
- OpenBao's load or latency rises with the screens' requests, which says the cache of opened sessions does not hold them.
- An issuer that codehub must serve gives no access token whose audience is codehub's alone, or only opaque ones.
- The screens need a URL of the store's in the browser, beyond the signed download URL.
- A session is used after its person signed out, from a copied cookie, which says the limit on revoking a sealed cookie costs more than a store would.

## Errata

- 2026-12-26: The Consequences say that Dex gives an access token whose `aud` is codehub's alone by a scope. It does not: Dex v2.46.1 (the image `compose.yaml` pins) answers a token asked for with `audience:server:client_id:codehub` with `aud` holding codehub and the asking client both, so only a token issued to the client whose id is codehub's audience carries it alone. The browser test therefore signs in as that client, `codehub`, a public client in `dev/dex/config.yaml`. The decision stands: the code still names no provider, and the role still takes only a token whose `aud` is codehub's alone.
