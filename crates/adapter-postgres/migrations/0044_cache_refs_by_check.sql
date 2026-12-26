-- A cache ref is kept under its check's name and scope as well as its folder and cache path, so
-- that no check starts from another's cache and a check whose scope changes starts from an empty
-- one (ADR 0112). The name is the check's name in its folder; the scope is the check's prefixes,
-- each a `bytea` as the folder is, in order. The refs kept under the folder alone are not carried
-- over: each check keeps a new ref at its next pass.
delete from cache_refs;

alter table cache_refs
    add column check_name text not null,
    add column scope bytea[] not null,
    drop constraint cache_refs_pkey,
    add primary key (repository, folder, check_name, scope, cache_path);
