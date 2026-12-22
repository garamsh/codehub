-- The packages of npm (ADR 0109): each name bound to the repository of its first publication, its
-- versions and its dist-tags. Expand-only: new tables the previous version ignores, empty, so
-- their indexes are built here. The foreign keys to `repositories` take a brief lock there, under
-- a bounded wait.
set local lock_timeout = '5s';

create table npm_packages (
    name text primary key,
    repository bigint not null references repositories (id)
);
create index npm_packages_repository on npm_packages (repository);

create table npm_versions (
    repository bigint not null references repositories (id),
    package text not null references npm_packages (name),
    version text not null,
    -- The version's manifest as published, a JSON object without `dist`.
    manifest text not null,
    -- The SHA-512 digest of the tarball, which is stored under it.
    digest bytea not null check (length(digest) = 64),
    published_at bigint not null,
    -- The order the versions were published in.
    seq bigint generated always as identity,
    primary key (package, version)
);
create index npm_versions_repository on npm_versions (repository);

create table npm_dist_tags (
    repository bigint not null references repositories (id),
    package text not null,
    tag text not null,
    version text not null,
    primary key (package, tag),
    foreign key (package, version) references npm_versions (package, version)
);
create index npm_dist_tags_repository on npm_dist_tags (repository);
