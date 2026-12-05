-- The blame of a file-version node, run-length encoded (ADR 0081): `lines[i]` consecutive lines
-- were introduced by the node `origins[i]`, in line order; both are empty for an empty file. The
-- table is new, so no lock is held on a table in use.
create table blames (
    repository bigint not null references repositories (id),
    node bytea not null check (length(node) = 32),
    origins bytea[] not null,
    lines bigint[] not null,
    primary key (repository, node),
    check (cardinality(origins) = cardinality(lines))
);
