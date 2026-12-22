# ADR 0108: The login module runs as a role of the `codehub` binary with its own crates and schema, names bots and devices under an organisation's slug or `root`, and accepts a cluster's ServiceAccount token or SVID

> Status: accepted
> Date: 2026-12-22

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0092 puts a login module, the `login` crate, in codehub's install. It meets the core only over OIDC, keeps its state behind a port of its own and starts with admin invitation, passkeys and recovery codes. ADR 0100 has it issue a bot's token by RFC 8693 exchange. Issue #470 (bundle E of issue #446) builds it and asks this ADR to settle three points first:

- **What it is built from and how it runs.** No component that has a separate paid edition is used (issue #437, the cupa proposal; issue #447 item 5 applies the same rule to MinIO). It runs either as a role of the `codehub` binary or as a process of its own. `access.md` holds this as an open question.
- **What `<scope>` holds** in `grn:<scope>/iam/bot/…` and `grn:<scope>/iam/device/…` for a person's, an organisation's and a team's bot. ADR 0100 leaves this to the change that builds the module.
- **How a cluster device authenticates.** Issue #446 (section 2, bundle E, decided 2026-12-21) accepts both a SPIFFE SVID and a projected Kubernetes ServiceAccount token. ADR 0100 names SPIFFE alone.

The organisation's bot identity standard (garamsh/codehub#447 item 21, comment 7900938716) is the spec `specs/bot-identity/` in garamsh/garam, at tag `specs/bot-identity/v0.1.0`. It settles two of these points:

- **§5.3, rule 4:** `grn-scope` is the slug of the organisation that owns the bot or device, and `root` for a personal bot or device outside any organisation. It never names a person, it is fixed when the id is assigned, and apps do not parse it.
- **§6.3 and §10.4:** a cluster is registered with exactly one attestation kind. `k8s-sa` is a projected ServiceAccount token verified by OIDC federation with the cluster's ServiceAccount issuer, and the spec recommends it as the default. `spiffe` is an SVID. An issuer that registers clusters supports at least one of the two.

It also limits who gets an organisation's tokens. §4.2 issues a token owned by an organisation or a team only for an audience recorded as level 2.

Issue #437 (lead decision, comment 7932469979, 2026-12-22) answers the second open question of ADR 0092: which issuers the core trusts. The core trusts one issuer per install (ADR 0029). Where the login module runs, the login module joins outside providers and stays that one issuer.

Issue #470 fixes the steps that follow this ADR:

1. An OIDC provider with discovery, a JWKS and access tokens for codehub's one audience. It calls no code of the core, and keeps its own port and tables in the same PostgreSQL.
2. People, through admin invitation, passkeys and recovery codes.
3. Outside OIDC providers, joined behind the one issuer.
4. Bots and devices: creation, owners (a person, an organisation or a team), device registration and RFC 8693 exchange. A token's `sub` is the owner and its `act` the bot. It has one `aud`, lives at most 10 minutes, carries a narrowed `scope` and requires a `cnf`. Three switches stop a bot: the owner suspended, the device disconnected, the bot switched off.

Ways to build and run it that were considered:

- **(a) A role of the `codehub` binary**, named `login` beside ADR 0052's roles, with the login module's code in crates of its own that name no crate of the core.
- **(b) A binary of its own**, a `codehub-login` package with its own image and release, in the way `codehub-runner` and `job-agent` are separate.
- **(c) An existing open-source identity provider without a paid edition**, run beside codehub. ADR 0092 rejected bundling a separate product. Also, the bot identity spec is the organisation's own draft, and its README at that tag lists no implementation that conforms. So any such product would need the spec's bot records, broker, exchange and switches added before it could serve step 4.
- **(d) The login module's use cases inside `crates/app`.** The core would then contain the login module's code, while ADR 0092 has the core call none of it.

## Decision

### How it is built

- **No component with a separate paid edition.** Each dependency of the login module's crates is open source, and its project sells no separate edition. The pull request that adds a dependency names it and says so.
- **The login module is a hexagon of its own**, under `structure.md`'s rules:
  - Its inside (domain, ports and use cases) is the `login` crate, `crates/login`.
  - Its adapters are crates named `login-adapter-<technology>`, for example `login-adapter-postgres` and `login-adapter-http`.
  - Its composition site is in the `codehub` package.
  - The login crates name neither `app` nor any core adapter, and neither of those names a login crate. Cargo's dependency lists enforce this.
  - The two sides share only libraries that hold no internal type of either side (issue #446, the bundle D principle), such as `jwt-signer` for its signing keys (ADR 0068).

### How it runs

- **It runs as the role `login` of the `codehub` binary** (option (a)), with its own options, its own listening address and its issuer URL as a setting, as ADR 0052's roles have. It talks to the core only as an OIDC issuer: the core reads its discovery document and JWKS, or introspects, over HTTP. It talks to PostgreSQL only in its own schema.
- **`all` runs the login role too** where the login role's settings are given. The core still reads the login module's discovery document and keys over HTTP, as it does any issuer's. With these settings removed, the core runs unchanged against an outside issuer.
- **The chart gets a `login` Deployment**, off by default, with the same probes and `/metrics` as the other serving roles (ADR 0056, ADR 0057).

### State

- **Its tables are in a PostgreSQL schema of its own, `login`, in the deployment's database**, with migrations and a migration history of their own. The core's migrations and its `_sqlx_migrations` table do not change.
  - `migrate` and `all` apply the login migrations where the login role is configured.
  - The `login` role does not migrate, and answers `/readyz` with 503 while its schema is older than the binary, as ADR 0052's roles do.
  - The role takes its own database connection setting, so an operator can give it a database user limited to that schema.
  - No core role reads the schema.
- Alternatives:
  - **Tables prefixed `login_` in the core's schema**, migrated in the core's numbered sequence. An install without the login module would carry its tables, and the two sequences would order each other's numbers.
  - **A database of its own.** It is a second database to back up and restore with the core's, against issue #446's one PostgreSQL.

### Subjects and ids

- **Every owner is a principal of the login module**, a person, an organisation or a team, named by an opaque UUIDv7 subject. A token the login module issues for a person carries that person's subject in `sub`, and a bot token carries its owner's subject, the same value (spec §7.2).
  - The login module keeps its own organisations and teams, and the people it allows to act for each. It reads nothing of the core's.
  - An organisation's slug follows codehub's organisation name grammar (`crates/app/src/domain/tenancy/name.rs`). The operator gives it the name of the codehub organisation it stands for (ADR 0028), though nothing reads one from the other.
  - The slug `root` is reserved: no organisation is given it, since it is the scope of a person's ids.
  - A slug is never given to a second organisation, even after the first is deleted, since the ids under it are kept (spec §5.3).
  - Alternative: GRN subjects, `grn:<scope>/iam/<kind>/<UUIDv7>`, in the form garam uses. They would carry the owner's kind into every token, where the core keeps one kind of principal (ADR 0027).
- **`<scope>` of a bot's id and a device's id**, assigned once and kept when the owner changes (spec §5.3):

| Owner | Bot | Device |
|---|---|---|
| A person | `root` | `root`, for that person's desktop |
| An organisation | The organisation's slug | The organisation's slug, for its managed desktop or its cluster |
| A team | The slug of the organisation the team belongs to | A team registers no device; its organisation does |

- A team's name is unique only within its organisation. The spec's scope names an organisation, so a team's bot is placed under its organisation's slug.

### The `device` claim

- **Every bot token carries `device`, a JSON object with `id`, `kind`, `attestation` and `managed`** (spec §6.3 "Device attestation", §7.2 "Claims"):
  - `id` is the device's id, `grn:<scope>/iam/device/<UUIDv7>`, and equals the token's `client_id`.
  - `kind` is `cluster` or `desktop`.
  - `attestation` is the attestation kind verified for this exchange: `k8s-sa` or `spiffe` on a cluster, `none` on a desktop.
  - `managed` is `true` on a cluster the organisation registered, and `false` on a desktop, whose attestation is `none`.
- Desktops stay on attestation `none` in this edition, as ADR 0100 decides; clusters do not (below).

### Cluster devices

- **A cluster is registered with exactly one attestation kind**, `k8s-sa` (the default) or `spiffe`, and proves each exchange with that credential (spec §6.5, §10.4):
  - **`k8s-sa`:** a projected ServiceAccount token whose audience is the login module's broker. The login module verifies its signature against the registered ServiceAccount issuer's keys, read from that issuer's discovery document or given at registration. It also checks `iss`, `aud` and `exp`, and checks that `sub` names a registered gateway ServiceAccount.
  - **`spiffe`:** an X.509-SVID over mutual TLS, under the registered trust bundle and with a registered gateway's SPIFFE ID.
- **A JWT-SVID is not accepted.** This narrows spec §10.4 "Cluster", which also allows a JWT-SVID with the broker as audience. A JWT-SVID is a bearer credential that works for anyone who holds it until it expires, and this edition adds no reusable bearer beside the ServiceAccount token. A cluster that cannot present an X.509-SVID is registered with `k8s-sa`.
- **Registration rules:**
  - A gateway identity, a ServiceAccount of a ServiceAccount issuer or a SPIFFE ID, is registered to one cluster only. Registering it to a second cluster is refused.
  - The broker's audience is a value of its own, never codehub's audience, so a token for either is refused by the other.
  - The login module fetches a discovery document, a ServiceAccount issuer's or an outside provider's, over https only.
- **A bot that runs on a cluster is owned by the organisation that registered the cluster or by one of that organisation's teams.** A person's bot is refused there: neither a Sandbox record nor an exchange names it.
- **The login module checks in this order, and exchanges only when all pass** (spec §10.4, §10.7):
  1. The credential, as above.
  2. The Sandbox record (below): the Sandbox UID in the broker request is recorded for that cluster with the bot the request names. With no record, the exchange is refused.
  3. The bot's owner, as above.
  4. The three switches.

### The Sandbox record

- **The login module creates no Sandbox, so it receives the record of which Sandbox runs which bot through an API.** Spec §10.4 item 2 and §11 item 2 leave this record to the issuer's side, which creates the Sandbox. Here that side is a Sandbox manager outside the login module.
- **Registering a cluster also registers its Sandbox manager's identity**, a ServiceAccount under `k8s-sa` or a SPIFFE ID under `spiffe`, proved as a gateway's is.
  - It differs from every gateway identity of that cluster. A registration that gives the same identity for both is refused.
  - It is registered to one cluster only, as a gateway identity is.
- **Only the Sandbox manager's identity adds and removes records.** A gateway's identity cannot write them, so a compromised gateway cannot record a bot of its choosing for a Sandbox.
- **A record holds** the cluster, the Sandbox's namespace, name and UID, the bot's id, and the node the Sandbox runs on.
  - The bot must exist and be owned by the cluster's organisation or one of its teams; otherwise the record is refused.
  - This edition stores the node and checks nothing against it. It is kept so that a later check can bind a request to the node it came from (see Consequences).
- **The Sandbox manager sets the Sandbox's `sandbox.garam.sh/principal` annotation to the bot's id** (spec §10.2) and removes the record when the Sandbox is deleted.

### The steps

- **Step 1, the OIDC provider:**
  - OpenID Connect discovery and a JWKS, signed through `jwt-signer` with a key of its own. Its issuer URL is https.
  - Access tokens whose `aud` is codehub's one audience alone (ADR 0028).
  - The authorization code grant with PKCE, and the Device Authorization Grant (RFC 8628) for `ch login`, which `access.md` asks of every provider.
  - PKCE requires `S256`. A request without a code challenge, or with `plain`, is refused.
  - A refresh token issued to `ch login` is rotated at each use or bound to a key, as RFC 9700 asks of a public client's. One that is neither is not issued.
  - RFC 7662 introspection that reflects the switches at once (spec §13).
- **Step 2, people:**
  - An admin invites a person. An invitation expires after a set time and can be used once.
  - The person registers a passkey (WebAuthn) and signs in with it.
  - Recovery codes, each usable once, replace a lost passkey. They are stored only as hashes, and failed attempts are limited.
- **Step 3, outside providers:**
  - The login module is an OIDC relying party of each outside provider configured.
  - A person links an outside identity to their own login-module principal while signed in, and may then sign in through it.
  - An outside identity linked to no principal is refused for sign-in and for sign-up. No identity is linked by a matching email address.
  - The core sees only the login module's issuer and the person's one subject there (issue #437, lead decision of 2026-12-22).
- **Step 4, bots and devices:**
  - As ADR 0100 decides, with this ADR's ids, `device` claim, cluster credentials and Sandbox record.
  - The spec's token adds `typ` `at+jwt`, `jti` and the `device` object (spec §7.1, §7.2).
  - A desktop's refresh token is invalidated after 90 days unused (spec §6.4 "Registering a desktop", item 5 "Idle expiry"). The owner then signs in on it again.
  - Every exchange is recorded (spec §8).
  - A token owned by an organisation or a team is issued only for an audience recorded as level 2 (spec §4.2). The login module records codehub's level as a setting, and it stays 1 until ADR 0102's checks are built (bundle W of issue #446).

### What this supersedes and settles

- **Supersedes in ADR 0100:**
  - The sentence that a cluster "authenticates each exchange by its SPIFFE workload identity (ADR 0093)", its "on a cluster's SPIFFE proof", and its consequence "cluster registrations proved by SPIFFE". A cluster proves by a projected ServiceAccount token or an X.509-SVID, as registered.
  - "The first release uses none" for clusters. A cluster's attestation is `k8s-sa` or `spiffe`; desktops keep `none`.
  - In its consequence that a bot running on a cluster "belongs to an organisation, or to a person", the words "or to a person". Such a bot belongs to the cluster's organisation or one of its teams.
  - The rest of ADR 0100 stands.
- **Supersedes in ADR 0101** "the first release uses none" for clusters, as for ADR 0100. The rest of ADR 0101 stands.
- **Settles** what ADR 0100 left to the change that builds the module: `<scope>`.
- **Settles** `access.md`'s open questions:
  - What the login module is built from.
  - Which OIDC issuers the core trusts: one per install, as decided on issue #437.

## Consequences

- One image, one release tag and one chart carry the login module, and its contract with the core is tested at one version, in one process by `all`.
- A security fix in the login module is a release of the whole `codehub` binary, and an install that never runs the role still ships its code.
- The core's build and migrations are unchanged by the login module, and its crates cannot call the login module's.
- An organisation or a team that owns a bot reaches the core as a principal of its own, resolved from the login module's issuer and its subject (ADR 0091). It holds what codehub grants it, and codehub's teams (ADR 0105) are not the login module's.
- An organisation's bots reach codehub only after ADR 0102 is built, since their tokens go only to a level 2 audience. A cluster runs only such bots, so no bot on a cluster reaches codehub before then.
- A cluster registers what verifies its gateways, not a key, so any Kubernetes can be a device without a SPIFFE deployment.
- The login module verifies two outside credential forms, a ServiceAccount issuer's tokens and X.509-SVIDs, and is tested with both.
- Running bots on a cluster needs a Sandbox manager with an identity of its own that writes the Sandbox records; without one, every exchange from that cluster is refused.
- Where a cluster's nodes share one gateway identity, under `k8s-sa` or `spiffe`, a compromised node's gateway can ask for tokens for bots in Sandboxes on the cluster's other nodes: the Sandbox record is checked against the cluster, not the node. The next edition of the spec addresses this (garamsh/garam#3305), and the record's node is where that check can be made.

## Signs the decision was wrong

- Installs ask for the login module without the rest of codehub, or deploy it on a schedule of its own, so the role keeps being split back out into a binary.
- The login crates need a type or a call from the core, so the boundary drawn by the dependency lists is worked around.
- Operators need the login schema and the core's backed up or restored apart, often enough that a database of its own is asked for.
- Clusters registered with `spiffe` are the exception, so the second credential form is code nobody uses. Or JWT-SVIDs are asked for, because the gateways cannot present an X.509-SVID to the broker and `k8s-sa` does not fit them.
