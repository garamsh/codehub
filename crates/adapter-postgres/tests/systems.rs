//! The boundaries between the systems in the PostgreSQL adapters (ADR 0114, ADR 0120).
//!
//! Each system's adapters are the modules under `src/<system>/`. Their SQL names only the tables
//! of their own system, and no schema of another. A module at the root of `src/` serves every
//! system and is not one.
//!
//! The test reads the string literals of each module and the tables they name, and fails on one of
//! another system that is not listed below with the slice that removes it, on a listed one that no
//! longer exists, and on a table that a migration creates and no system owns.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// The systems with adapters here, each by its directory under `src/` and its schema.
const SYSTEMS: [&str; 7] = [
    "checks",
    "index",
    "ledger",
    "organisation",
    "registry",
    "store",
    "workspaces",
];

/// The system of each table in the schema `public`, which the tables leave in the one migration
/// that replaces the storage format (ADR 0114, "Keeping the boundary on one database"). A table in
/// a system's own schema, such as `ledger.moves`, belongs to that system.
const TABLES: [(&str, &str); 46] = [
    ("blames", "index"),
    ("cache_refs", "checks"),
    ("changeset_skips", "index"),
    ("check_positions", "checks"),
    ("changesets", "ledger"),
    ("chunked_files", "store"),
    ("collection_marks", "store"),
    ("content_holds", "store"),
    ("directory_outbox", "organisation"),
    ("draft_changes", "workspaces"),
    ("drafts", "workspaces"),
    ("file_version_entries", "index"),
    ("file_version_nodes", "index"),
    ("file_version_sets", "index"),
    ("folder_refs", "ledger"),
    ("grants", "organisation"),
    ("installation", "organisation"),
    ("job_secrets", "checks"),
    ("jobs", "checks"),
    ("members", "organisation"),
    ("npm_dist_tags", "registry"),
    ("npm_packages", "registry"),
    ("npm_versions", "registry"),
    ("organisations", "organisation"),
    ("owed_checks", "checks"),
    ("principal_identities", "organisation"),
    ("principals", "organisation"),
    ("public_repositories", "organisation"),
    ("rate_allowance", "organisation"),
    ("refs", "ledger"),
    ("release_refs", "ledger"),
    ("repositories", "organisation"),
    ("repository_backups", "organisation"),
    ("repository_collections", "store"),
    ("revert_reservations", "checks"),
    ("runner_instances", "checks"),
    ("runner_pools", "checks"),
    ("runner_registrations", "checks"),
    ("runs", "checks"),
    ("team_grants", "organisation"),
    ("team_members", "organisation"),
    ("teams", "organisation"),
    ("tree_roots", "index"),
    ("trees", "index"),
    ("upload_grants", "store"),
    ("workspace_cache_refs", "checks"),
];

/// The crossings that exist now: the module, or the function in a system's schema by the schema
/// and its name, the table it names, and the slice that removes the
/// crossing. #497 holds the one migration that moves every table into its system's schema, and
/// with it the joins across them, the purge that deletes from every system's tables at once, and
/// the commits and folders the store writes, which are the store's from then on (ADR 0113);
/// #509 ends the owed-checks row the landing writes in its own transaction (ADR 0076); #516 gives
/// the ledger a copy of the permissions, which until then a landing reads where they are.
const CROSSINGS: [(&str, &str, &str); 67] = [
    ("checks/backlog.rs", "directory_outbox", "#497"),
    ("checks/backlog.rs", "repositories", "#497"),
    ("checks/check_positions.rs", "refs", "#497"),
    ("checks/check_positions.rs", "repositories", "#497"),
    ("checks/job_queue.rs", "repositories", "#497"),
    ("checks/runs.rs", "repositories", "#497"),
    ("ledger/changeset_log.rs", "owed_checks", "#509"),
    ("ledger/land", "grants", "#516"),
    ("ledger/land", "members", "#516"),
    ("ledger/land", "organisations", "#516"),
    ("ledger/land", "owed_checks", "#509"),
    ("ledger/land", "repositories", "#516"),
    ("ledger/land", "team_grants", "#516"),
    ("ledger/land", "team_members", "#516"),
    ("ledger/landings.rs", "grants", "#516"),
    ("ledger/landings.rs", "members", "#516"),
    (
        "ledger/landings.rs",
        "organisation.permission_numbers",
        "#516",
    ),
    ("ledger/landings.rs", "team_grants", "#516"),
    ("ledger/landings.rs", "team_members", "#516"),
    (
        "organisation/backup_schedule.rs",
        "repository_collections",
        "#497",
    ),
    ("organisation/directory_purge.rs", "blames", "#497"),
    ("organisation/directory_purge.rs", "cache_refs", "#497"),
    ("organisation/directory_purge.rs", "changeset_skips", "#497"),
    ("organisation/directory_purge.rs", "changesets", "#497"),
    ("organisation/directory_purge.rs", "check_positions", "#497"),
    ("organisation/directory_purge.rs", "chunked_files", "#497"),
    (
        "organisation/directory_purge.rs",
        "collection_marks",
        "#497",
    ),
    ("organisation/directory_purge.rs", "content_holds", "#497"),
    ("organisation/directory_purge.rs", "drafts", "#497"),
    (
        "organisation/directory_purge.rs",
        "file_version_entries",
        "#497",
    ),
    (
        "organisation/directory_purge.rs",
        "file_version_nodes",
        "#497",
    ),
    (
        "organisation/directory_purge.rs",
        "file_version_sets",
        "#497",
    ),
    ("organisation/directory_purge.rs", "folder_refs", "#497"),
    ("organisation/directory_purge.rs", "job_secrets", "#497"),
    ("organisation/directory_purge.rs", "jobs", "#497"),
    ("organisation/directory_purge.rs", "ledger.attempts", "#497"),
    ("organisation/directory_purge.rs", "ledger.bodies", "#497"),
    ("organisation/directory_purge.rs", "ledger.changes", "#497"),
    ("organisation/directory_purge.rs", "ledger.edits", "#497"),
    (
        "organisation/directory_purge.rs",
        "ledger.move_filled",
        "#497",
    ),
    ("organisation/directory_purge.rs", "ledger.moves", "#497"),
    ("organisation/directory_purge.rs", "ledger.refs", "#497"),
    ("organisation/directory_purge.rs", "ledger.removals", "#497"),
    ("organisation/directory_purge.rs", "ledger.sessions", "#497"),
    (
        "organisation/directory_purge.rs",
        "ledger.statements",
        "#497",
    ),
    ("organisation/directory_purge.rs", "ledger.versions", "#497"),
    ("organisation/directory_purge.rs", "npm_dist_tags", "#497"),
    ("organisation/directory_purge.rs", "npm_packages", "#497"),
    ("organisation/directory_purge.rs", "npm_versions", "#497"),
    ("organisation/directory_purge.rs", "owed_checks", "#497"),
    ("organisation/directory_purge.rs", "refs", "#497"),
    ("organisation/directory_purge.rs", "release_refs", "#497"),
    (
        "organisation/directory_purge.rs",
        "revert_reservations",
        "#497",
    ),
    ("organisation/directory_purge.rs", "runner_pools", "#497"),
    (
        "organisation/directory_purge.rs",
        "runner_registrations",
        "#497",
    ),
    ("organisation/directory_purge.rs", "runs", "#497"),
    (
        "organisation/directory_purge.rs",
        "store.chunk_list_sha256",
        "#497",
    ),
    ("organisation/directory_purge.rs", "tree_roots", "#497"),
    ("organisation/directory_purge.rs", "trees", "#497"),
    ("organisation/directory_purge.rs", "upload_grants", "#497"),
    (
        "organisation/directory_purge.rs",
        "workspace_cache_refs",
        "#497",
    ),
    ("organisation/repository_directory.rs", "jobs", "#497"),
    ("organisation/repository_directory.rs", "runs", "#497"),
    ("store/commits.rs", "changeset_skips", "#497"),
    ("store/commits.rs", "changesets", "#497"),
    ("store/commits.rs", "tree_roots", "#497"),
    ("store/commits.rs", "trees", "#497"),
];

/// The words after which SQL names a table.
const BEFORE_A_TABLE: [&str; 7] = [
    "from",
    "join",
    "into",
    "update",
    "table",
    "references",
    "truncate",
];

/// One crossing found: the module, relative to `src/`, the table it names and the table's system.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Crossing {
    file: String,
    table: String,
    system: String,
}

/// The system of a module under `src/`, or `None` for one at the root.
#[cfg(test)]
fn system_of(file: &str) -> Option<&str> {
    file.split_once('/').map(|(system, _)| system)
}

/// The system a table belongs to: by its schema where it names one, and otherwise by [`TABLES`].
#[cfg(test)]
fn owner(table: &str) -> Option<String> {
    if let Some((schema, _)) = table.split_once('.') {
        return SYSTEMS.contains(&schema).then(|| schema.to_owned());
    }
    TABLES
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, system)| (*system).to_owned())
}

/// The string literals of a source, comments skipped: plain ones and raw ones.
#[cfg(test)]
fn literals(source: &str) -> Vec<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        if c == '/' && next == Some('/') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if c == '\'' && chars.get(at + 2) == Some(&'\'') {
            at += 3;
        } else if c == '\'' && next == Some('\\') {
            at += 2;
            while at < chars.len() && chars[at] != '\'' {
                at += 1;
            }
            at += 1;
        } else if c == 'r' && (next == Some('"') || next == Some('#')) {
            let mut hashes = 0;
            let mut open = at + 1;
            while chars.get(open) == Some(&'#') {
                hashes += 1;
                open += 1;
            }
            if chars.get(open) != Some(&'"') {
                at += 1;
                continue;
            }
            let close: String = std::iter::once('"')
                .chain(std::iter::repeat_n('#', hashes))
                .collect();
            let rest: String = chars[open + 1..].iter().collect();
            let end = rest.find(&close).unwrap_or(rest.len());
            found.push(rest[..end].to_owned());
            at = open + 1 + rest[..end].chars().count() + close.chars().count();
        } else if c == '"' {
            let mut text = String::new();
            at += 1;
            while at < chars.len() && chars[at] != '"' {
                if chars[at] == '\\' {
                    at += 1;
                }
                if let Some(c) = chars.get(at) {
                    text.push(*c);
                }
                at += 1;
            }
            found.push(text);
            at += 1;
        } else {
            at += 1;
        }
    }
    found
}

/// The tables a source's SQL names that some system owns: each word after [`BEFORE_A_TABLE`], and
/// each literal that is a table's name, as a module passes one to build a statement.
#[cfg(test)]
fn tables(source: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for literal in literals(source) {
        let literal = literal.to_lowercase();
        if owner(literal.trim()).is_some() {
            found.insert(literal.trim().to_owned());
        }
        let words: Vec<&str> = literal
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .filter(|word| !word.is_empty())
            .collect();
        for pair in words.windows(2) {
            if let [before, word] = pair
                && BEFORE_A_TABLE.contains(before)
                && owner(word).is_some()
            {
                found.insert((*word).to_owned());
            }
        }
    }
    found
}

/// The crossings of the given sources, each a module relative to `src/` and its text.
#[cfg(test)]
fn crossings(sources: &[(String, String)]) -> BTreeSet<Crossing> {
    let mut found = BTreeSet::new();
    for (file, source) in sources {
        let Some(mine) = system_of(file) else {
            continue;
        };
        for table in tables(source) {
            let Some(theirs) = owner(&table) else {
                continue;
            };
            if theirs != mine {
                found.insert(Crossing {
                    file: file.clone(),
                    table,
                    system: theirs,
                });
            }
        }
    }
    found
}

/// What differs between the crossings found and the list: those found and not listed, and those
/// listed and not found.
#[cfg(test)]
fn against_list(
    found: &BTreeSet<Crossing>,
    listed: &[(&str, &str, &str)],
) -> (Vec<Crossing>, Vec<String>) {
    let listed_pairs: BTreeSet<(&str, &str)> = listed
        .iter()
        .map(|(file, table, _)| (*file, *table))
        .collect();
    let found_pairs: BTreeSet<(&str, &str)> = found
        .iter()
        .map(|crossing| (crossing.file.as_str(), crossing.table.as_str()))
        .collect();
    let unlisted = found
        .iter()
        .filter(|crossing| {
            !listed_pairs.contains(&(crossing.file.as_str(), crossing.table.as_str()))
        })
        .cloned()
        .collect();
    let gone = listed_pairs
        .difference(&found_pairs)
        .map(|(file, table)| format!("{file} -> {table}"))
        .collect();
    (unlisted, gone)
}

/// Every `.rs` file under `src/`, relative to it, with its text.
#[cfg(test)]
fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut directories = vec![root.clone()];
    let mut sources = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let file = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                sources.push((file, fs::read_to_string(&path).unwrap()));
            }
        }
    }
    sources.sort();
    sources
}

/// Every function a migration makes in a system's schema, each by the schema and its name, with the
/// body the last migration to make it gave it, comments left out.
#[cfg(test)]
fn functions(migrations: &[String]) -> Vec<(String, String)> {
    let mut functions = BTreeMap::new();
    for migration in migrations {
        let text: Vec<&str> = migration
            .lines()
            .map(|line| line.split_once("--").map_or(line, |(sql, _)| sql))
            .collect();
        let text = text.join("\n").to_lowercase();
        for made in text.split("create function ").skip(1) {
            let name = made.split('(').next().unwrap_or_default();
            let Some((schema, name)) = name.split_once('.') else {
                continue;
            };
            let body = made.split("$$").nth(1).unwrap_or_default();
            if SYSTEMS.contains(&schema) {
                functions.insert(
                    format!("{schema}/{}", name.trim()),
                    format!("r#\"{body}\"#"),
                );
            }
        }
    }
    functions.into_iter().collect()
}

/// The text of every migration, oldest first.
#[cfg(test)]
fn migrations() -> Vec<String> {
    let mut paths: Vec<_> = fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

/// One module, for the cases below.
#[cfg(test)]
fn one(file: &str, source: &str) -> Vec<(String, String)> {
    vec![(file.to_owned(), source.to_owned())]
}

#[test]
fn the_systems_sql_crosses_only_where_listed() {
    let mut all = sources();
    all.extend(functions(&migrations()));
    let found = crossings(&all);
    let (unlisted, gone) = against_list(&found, &CROSSINGS);
    assert!(
        unlisted.is_empty(),
        "SQL naming another system's tables, not listed with the slice that removes it: \
         {unlisted:#?}"
    );
    assert!(
        gone.is_empty(),
        "listed crossings that no longer exist; take them off the list: {gone:#?}"
    );
}

#[test]
fn every_table_a_migration_creates_has_a_system() {
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut unowned = BTreeSet::new();
    for entry in fs::read_dir(migrations).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path())
            .unwrap()
            .to_lowercase();
        let words: Vec<&str> = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .filter(|word| !word.is_empty())
            .collect();
        for window in words.windows(3) {
            let [create, table, name] = window else {
                continue;
            };
            let name = match *name {
                "if" => continue,
                name => name,
            };
            if *create == "create" && *table == "table" && owner(name).is_none() {
                unowned.insert(name.to_owned());
            }
        }
        for window in words.windows(6) {
            if let ["create", "table", "if", "not", "exists", name] = window
                && owner(name).is_none()
            {
                unowned.insert((*name).to_owned());
            }
        }
    }
    assert!(unowned.is_empty(), "tables no system owns: {unowned:?}");
}

#[test]
fn every_listed_crossing_names_a_table_of_another_system_and_a_slice() {
    let listed: BTreeMap<(&str, &str), &str> = CROSSINGS
        .iter()
        .map(|(file, table, slice)| ((*file, *table), *slice))
        .collect();
    assert_eq!(listed.len(), CROSSINGS.len(), "a crossing is listed twice");
    for ((file, table), slice) in listed {
        assert!(system_of(file).is_some(), "{file} is in no system");
        assert!(
            owner(table).is_some(),
            "{file} names {table}, which no system owns"
        );
        assert!(
            slice.starts_with('#') && slice[1..].parse::<u32>().is_ok(),
            "{file} -> {table} names no slice: {slice:?}"
        );
    }
}

#[test]
fn sql_naming_a_table_of_another_system_is_caught() {
    let found = crossings(&one(
        "checks/job_queue.rs",
        "const Q: &str = \"select id from jobs join drafts on drafts.id = jobs.draft\";\n",
    ));
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Crossing {
            file: "checks/job_queue.rs".to_owned(),
            table: "drafts".to_owned(),
            system: "workspaces".to_owned(),
        }]
    );
}

#[test]
fn sql_naming_the_schema_of_another_system_is_caught() {
    let found = crossings(&one(
        "index/derived_data.rs",
        "let q = concat!(\"select position \", r#\"from ledger.moves where ref = $1\"#);\n",
    ));
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Crossing {
            file: "index/derived_data.rs".to_owned(),
            table: "ledger.moves".to_owned(),
            system: "ledger".to_owned(),
        }]
    );
}

#[test]
fn a_function_of_a_system_naming_a_table_of_another_is_caught() {
    let made = |body: &str| {
        format!("create function ledger.land(landing jsonb) language plpgsql as $$ {body} $$;")
    };
    let found = crossings(&functions(&[
        made("select 1 from drafts;"),
        made("-- from runs\n select 1 from grants;"),
    ]));
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Crossing {
            file: "ledger/land".to_owned(),
            table: "grants".to_owned(),
            system: "organisation".to_owned(),
        }]
    );
}

#[test]
fn a_table_passed_by_name_is_caught() {
    let found = crossings(&one(
        "store/content_holds.rs",
        "const PLACE: (&str, &str) = (\"folder_refs\", \"folder\");\n",
    ));
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn a_crossing_not_on_the_list_fails_and_one_on_it_passes() {
    let found = crossings(&one(
        "store/collection_marks.rs",
        "\"delete from refs where repository = $1\"",
    ));
    let (unlisted, _) = against_list(&found, &[]);
    assert_eq!(unlisted.len(), 1);
    let (unlisted, gone) = against_list(&found, &[("store/collection_marks.rs", "refs", "#497")]);
    assert!(unlisted.is_empty());
    assert!(gone.is_empty());
}

#[test]
fn a_systems_own_tables_words_in_prose_and_comments_pass() {
    let found = crossings(&one(
        "checks/runs.rs",
        "// select * from drafts\n\
         let a = \"select id from runs where id = $1\";\n\
         let b = format!(\"a stored run came from {other}\");\n\
         let c = '\"';\n",
    ));
    assert!(found.is_empty(), "{found:?}");
}
