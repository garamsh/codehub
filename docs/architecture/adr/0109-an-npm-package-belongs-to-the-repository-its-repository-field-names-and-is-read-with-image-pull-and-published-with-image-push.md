# ADR 0109: An npm package belongs to the repository its `repository` field names at its first publication, is read with `image_pull` and published with `image_push`, and its tarball is kept under `npm/<repository id>/<sha-512>.tgz`

> Status: accepted
> Date: 2026-12-22

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0097 builds npm into codehub: each organisation has a registry at `/v1/npm/<org>/`, a package is named `@<org>/<name>`, and publishing records the repository the package belongs to and is decided as that repository's publish action. It leaves open which actions publish and read a package, and `registry.md` holds that as an open question. Issue #473 (step 5, the npm adapter) builds the registry, and the lead's decision on it (comment 7951885489, 2026-12-22) settles how a package finds its repository, how its tarball is stored and what the first version leaves out.

An npm client sends nothing but the package in a publication: no codehub repository is named in the URL, the path being the organisation's registry. The manifest's `repository` field is the one place a package names where its source lives, and `npm publish` sends it as a string or as an object with a `url`.

Alternatives not taken:

- **The repository in the registry's URL** (`/v1/npm/<org>/<repo>/`). The organisation's one registry and the `@<org>` scope are ADR 0097's; a URL per repository is a registry per repository, and an install names it for every package.
- **A binding made by an administrator before the first publication.** It is a second step for each package, and a setting the `repository` field would say again.
- **Keying a tarball by its name and version.** A key is rewritten where a name and version are published again after a purge; a digest names the bytes, which the server checks itself.
- **New actions for packages, or format-neutral ones** (the open question's other two options). Each adds a name to both AuthZEN profiles and asks garam's decision point for it.

## Decision

**The repository**
- **Every publication names its repository** in the manifest's `repository` field, as a string or as an object's `url`. Without one, or where it names no repository of this server, the publication is refused with the reason and the URL to write, `<public url>/<org>/<repo>`.
- **It names a repository of this server** where its host is the host of the server's public URL and the last two segments of its path are `<org>/<repo>`. A `git+` prefix before the scheme and a `.git` at the end are accepted.
- **Its organisation is the package's scope**: `<org>` of the URL is the organisation of the registry and of `@<org>`.
- **The first publication binds the name to the repository's id**, and a publication that names another repository is refused. Where the publisher may not read the repository that holds the name, the refusal does not say which repository that is.
- **A deleted repository's packages are hidden** until its purge, and their names stay bound to it. The purge removes its packages and frees their names.

**The actions**
- **A package is read with `image_pull` and published with `image_push`** of its repository: the repository's read and publish actions serve every format, and no action is added to either AuthZEN profile. A package the caller may not read is answered as one that does not exist.
- **Moving a dist-tag is a publication**: setting or removing one needs `image_push`, and `image_pull` to see the package. `latest` is not removed, and a package's first version is `latest` as well as the tag it names, so every package has one.

**The tarball**
- **It is stored under `npm/<repository id>/<sha-512 hex>.tgz`** of the one bucket (ADR 0088, ADR 0097).
- **The server computes the digest from the bytes it received**, and refuses a publication that states no `integrity` or states another one.
- **The tarball is written before the version's row**, so a row never names a missing tarball. A tarball no row names is removed by its repository's purge.
- **A version is published once.** Of two publications of one version, one succeeds, and the tarball read back is the one that succeeded.

**What is answered before a publication is read**
- **Nothing that depends on whether a package exists.** A caller with `image_push` on no repository of the organisation is refused with 403; every other answer about the name comes after the body is read and checked.
- **A principal is read one publication at a time** in each process, so that one caller's connections do not hold every place.
- **Only the fields the registry uses are taken from the body.** The version's manifest, the one part parsed as JSON values, is at most 1 MiB, and a publication names at most 16 dist-tags.

**What the first version leaves out**
- **`npm unpublish` and `npm deprecate` are answered 405.** A published version is not changed.
- **A publication's size is a setting**, `CODEHUB_NPM_PUBLISH_LIMIT`, 64 MiB by default, in place of the API's limit on a request body.
- **The registry is on where `CODEHUB_PUBLIC_URL` is given**, the URL clients reach the server at: the `repository` field is compared with it, and each version's `dist.tarball` is built from it. Without it, `/v1/npm/` answers 404.

## Consequences

- A package's place in codehub is in its own manifest, so a publication needs no codehub-specific step, and a package moved to another repository is a new name.
- The grants that publish and pull an image publish and install a package, so `ch member add --image-pull --image-push` serves both, and a person cannot be given one format's publication without the other's.
- A tarball is stored once per repository and digest, and the store refuses nothing a row does not name, so the purge, not the publication, removes what a failed publication left.
- Without unpublish, a version published by mistake stays until its repository is purged; a later version and its dist-tag replace it for installs.

## Signs the decision was wrong

- Publishers keep a package's `repository` field pointing elsewhere (a mirror, a monorepo's GitHub URL) and want codehub's binding apart from it.
- An organisation needs to let someone publish packages who may not push images, or the other way round.
- A version published by mistake needs to be removed before its repository is purged, often enough that 405 stands in the way.
