-- The ledger's records (ADR 0115) in a schema of their own (ADR 0114). Nothing writes them yet.
--
-- Every field of a record has a column, empty where nothing fills it yet, and each record keeps
-- the digest its fields give (`record_digest`, the 32 bytes of `record-v1`) and the form it was
-- written in (`form`), which decides how its fields are read back into it. A text that may not
-- be UTF-8 (a ref, a path, an issuer, each of a scope) is `bytea`; a word, a name and a digest
-- written with its format are `text`; a list is an array in the order given, and a list of
-- objects is one array for each of its fields. `who_*` is the same in every table: the
-- principal, the bot that acted, the work session and how they were verified.
--
-- Expand-only: new tables in a new schema, which the previous version never reads.
create schema ledger;

-- A time to the microsecond, to and from microseconds after 1970-01-01T00:00:00Z, exactly.
create function ledger.from_micros(micros bigint) returns timestamptz
    language sql immutable strict
    return to_timestamp((micros / 1000000)::double precision) + (micros % 1000000) * interval '1 microsecond';
create function ledger.micros(at timestamptz) returns bigint
    language sql immutable strict
    return (extract(epoch from at) * 1000000)::bigint;

-- The database's timeline, which PostgreSQL raises at each promotion and each recovery from an
-- archive, from the name of the WAL file being written. Read by a role with no privileges.
create function ledger.timeline() returns bigint
    language sql volatile
    return ('x' || left(pg_walfile_name(pg_current_wal_lsn()), 8))::bit(32)::bigint;

-- The installation's term and the timeline of the database it was taken in: a write that finds
-- another timeline records a takeover first.
create table ledger.term (
    only_row boolean primary key default true check (only_row),
    term bigint not null check (term > 0),
    timeline bigint not null
);

create sequence ledger.change_numbers;

create table ledger.takeovers (
    term bigint primary key check (term > 0),
    before bigint not null check (before >= 0 and before < term),
    cause text not null,
    at timestamptz not null,
    who_principal uuid,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    check (who_principal is not null or (who_actor_issuer is null
        and who_session is null and who_proof_method is null and who_scope is null)),
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32)
);

create table ledger.changes (
    repository bigint not null,
    change bigint not null check (change > 0),
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    owner uuid not null,
    -- The counters this row keeps: the change's generation and how many versions it has.
    generation bigint not null default 0,
    versions bigint not null default 0,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, change)
);

create table ledger.versions (
    repository bigint not null,
    change bigint not null,
    version bigint not null check (version > 0),
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    generation bigint not null,
    name text not null,
    digest text not null,
    edits text,
    first_change bigint,
    first_version bigint,
    made_how text not null,
    made_tool bytea,
    made_tool_version bytea,
    from_change bigint,
    from_version bigint,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, change, version),
    unique (repository, change, generation),
    foreign key (repository, change) references ledger.changes (repository, change),
    check ((first_change is null) = (first_version is null)),
    check ((first_change is null) = (edits is null)),
    check ((from_change is null) = (from_version is null))
);

-- The one row of each edits digest in a repository: the first version that had it, taken by this
-- key, and how many versions have it.
create table ledger.edits (
    repository bigint not null,
    edits text not null,
    first_change bigint not null,
    first_version bigint not null,
    count bigint not null check (count > 0),
    primary key (repository, edits)
);

create table ledger.statements (
    repository bigint not null,
    id uuid not null,
    change bigint not null,
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    generation bigint not null,
    about_version bigint,
    about_name text,
    about_digest text,
    about_change bigint,
    about_id uuid,
    kind text not null,
    content_conclusion text,
    replaces uuid,
    body text,
    used text,
    signature bytea,
    timestamp bytea,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, id),
    unique (repository, change, generation),
    foreign key (repository, change) references ledger.changes (repository, change),
    check (num_nonnulls(about_version, about_change, about_id) = 1),
    check ((about_version is null) = (about_name is null)
        and (about_version is null) = (about_digest is null))
);

create table ledger.sessions (
    repository bigint not null,
    id uuid not null,
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    asked_by uuid,
    asked_by_vouched_by text,
    steered_by uuid[],
    steered_by_vouched_by text,
    parent uuid,
    parent_vouched_by text,
    model bytea,
    model_vouched_by text,
    model_version bytea,
    model_version_vouched_by text,
    tool bytea,
    tool_vouched_by text,
    tool_version bytea,
    tool_version_vouched_by text,
    sources_names text[],
    sources_digests text[],
    sources_vouched_by text,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, id)
);

-- Where each ref points, at which position, after which move. A deleted ref keeps its row, so its
-- positions go on where they stopped when it is made again.
create table ledger.refs (
    repository bigint not null,
    ref bytea not null,
    position bigint not null check (position > 0),
    name text,
    digest text,
    last_move bytea not null check (length(last_move) = 32),
    primary key (repository, ref),
    check ((name is null) = (digest is null))
);

create table ledger.moves (
    repository bigint not null,
    ref bytea not null,
    position bigint not null check (position > 0),
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    before_name text,
    before_digest text,
    after_name text,
    after_digest text,
    previous bytea check (length(previous) = 32),
    arrived_changes bigint[] not null default '{}',
    arrived_versions bigint[] not null default '{}',
    left_changes bigint[] not null default '{}',
    left_versions bigint[] not null default '{}',
    undoes_ref bytea,
    undoes_position bigint,
    carried_by_principal uuid,
    carried_by_actor_issuer bytea,
    carried_by_actor_subject bytea,
    carried_by_session uuid,
    carried_by_proof_method text,
    carried_by_proof_issuer bytea,
    carried_by_proof_verified_at timestamptz,
    carried_by_proof_signed_in_at timestamptz,
    carried_by_proof_for_this boolean,
    carried_by_scope bytea[],
    check ((carried_by_actor_issuer is null) = (carried_by_actor_subject is null)),
    check ((carried_by_proof_method is null) = (carried_by_proof_issuer is null)
        and (carried_by_proof_method is null) = (carried_by_proof_verified_at is null)
        and (carried_by_proof_method is null) = (carried_by_proof_for_this is null)),
    check (carried_by_principal is not null or (carried_by_actor_issuer is null
        and carried_by_session is null and carried_by_proof_method is null and carried_by_scope is null)),
    rules_position bigint,
    judge bigint,
    generations_changes bigint[] not null default '{}',
    generations_generations bigint[] not null default '{}',
    edits_read_edits text[] not null default '{}',
    edits_read_counts bigint[] not null default '{}',
    refs_refs bytea[] not null default '{}',
    refs_positions bigint[] not null default '{}',
    used text,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, ref, position),
    check ((before_name is null) = (before_digest is null)),
    check ((after_name is null) = (after_digest is null)),
    check ((undoes_ref is null) = (undoes_position is null)),
    check (cardinality(arrived_changes) = cardinality(arrived_versions)),
    check (cardinality(left_changes) = cardinality(left_versions)),
    check (cardinality(generations_changes) = cardinality(generations_generations)),
    check (cardinality(edits_read_edits) = cardinality(edits_read_counts)),
    check (cardinality(refs_refs) = cardinality(refs_positions))
);

-- What filled each requirement of a move, in the order given.
create table ledger.move_filled (
    repository bigint not null,
    ref bytea not null,
    position bigint not null,
    ordinal integer not null,
    requirement bytea not null,
    statements bytea[] not null,
    primary key (repository, ref, position, ordinal),
    foreign key (repository, ref, position) references ledger.moves (repository, ref, position)
);

-- A body and the random bytes kept with it; both go when it is removed, and its digest stays.
create table ledger.bodies (
    repository bigint not null,
    digest text not null,
    salt bytea check (length(salt) = 32),
    bytes bytea,
    primary key (repository, digest),
    check ((salt is null) = (bytes is null))
);

create table ledger.removals (
    repository bigint not null,
    of text not null,
    term bigint not null,
    at timestamptz not null,
    who_principal uuid not null,
    who_actor_issuer bytea,
    who_actor_subject bytea,
    who_session uuid,
    who_proof_method text,
    who_proof_issuer bytea,
    who_proof_verified_at timestamptz,
    who_proof_signed_in_at timestamptz,
    who_proof_for_this boolean,
    who_scope bytea[],
    check ((who_actor_issuer is null) = (who_actor_subject is null)),
    check ((who_proof_method is null) = (who_proof_issuer is null)
        and (who_proof_method is null) = (who_proof_verified_at is null)
        and (who_proof_method is null) = (who_proof_for_this is null)),
    reason text not null,
    form bigint not null default 1 check (form > 0),
    record_digest bytea not null unique check (length(record_digest) = 32),
    primary key (repository, of),
    foreign key (repository, of) references ledger.bodies (repository, digest)
);

-- An attempt id, unique for each principal, written in the transaction of what it did: the digest
-- of the request, and the record it made by its table and digest. The row is taken first, which
-- makes a repeat wait on its key, and the record is set before the transaction commits, so a
-- committed row always names one. The request of a statement holds its body by its bytes, so it
-- is emptied when that body is removed, and the row is kept so a repeat is refused, not recorded
-- again.
create table ledger.attempts (
    principal uuid not null,
    id uuid not null,
    request bytea check (length(request) = 32),
    record text,
    record_digest bytea check (length(record_digest) = 32),
    primary key (principal, id),
    check ((record is null) = (record_digest is null))
);
