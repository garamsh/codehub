//! The boundaries between the systems inside `app` (ADR 0114, ADR 0120).
//!
//! Each of `src/domain/`, `src/port/driven/`, `src/port/driving/` and `src/use_case/` holds a module
//! per system. A module of one system may name another's domain and ports only where it may call
//! that system, and never another system's use cases, since a call goes through a port. Every
//! system may name the organisation system, whose copy all of them read and whose use cases are
//! where they read it, and the plain values listed in [`VALUES`]. A module at the root of a ring
//! serves every system and is not one.
//!
//! The test reads every path the sources name, in `use` lines and in code, and fails on a crossing
//! that is neither permitted nor listed below with the slice that removes it, and on a listed
//! crossing that no longer exists.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// The systems that have a module in each ring of `app`. The ledger's own code is the `ledger`
/// crate; the module of that name holds what `app` still does for it until commits and
/// folders are Git objects (#497).
const SYSTEMS: [&str; 7] = [
    "checks",
    "index",
    "ledger",
    "organisation",
    "registry",
    "store",
    "workspaces",
];

/// The rings, by the directory that holds each.
const RINGS: [&str; 4] = ["domain", "port/driven", "port/driving", "use_case"];

/// Who may call whom (ADR 0114, "Who may call whom"). The registry stands beside the five and uses
/// the object store (ADR 0114, "The registry and the login module").
const MAY_CALL: [(&str, &[&str]); 7] = [
    ("checks", &["ledger", "store", "workspaces"]),
    ("index", &["ledger", "store"]),
    ("ledger", &["store"]),
    ("organisation", &[]),
    ("registry", &["store"]),
    ("store", &[]),
    ("workspaces", &["ledger", "store"]),
];

/// The domain modules that are plain values every system carries: a content address and a path
/// (ADR 0114, "An id from another system is a plain value").
const VALUES: [&str; 2] = ["domain/store/address", "domain/store/path"];

/// The work ADR 0114 lets reach further than its system calls: the `worker`'s jobs that span
/// systems, and export, backup and import, which read the ledger at one position and the store.
/// Each module may name the systems listed, use cases included.
const SPANNING: [(&str, &[&str]); 8] = [
    (
        "use_case/organisation/backup_bundle.rs",
        &["ledger", "store"],
    ),
    ("use_case/organisation/backups.rs", &["ledger", "store"]),
    (
        "use_case/organisation/bundle_writing.rs",
        &["ledger", "store"],
    ),
    (
        "use_case/organisation/export_bundle.rs",
        &["ledger", "store"],
    ),
    (
        "use_case/organisation/import_bundle.rs",
        &["ledger", "store"],
    ),
    (
        "use_case/organisation/prune_bundles.rs",
        &["ledger", "store"],
    ),
    (
        "use_case/organisation/purge.rs",
        &[
            "checks",
            "index",
            "ledger",
            "registry",
            "store",
            "workspaces",
        ],
    ),
    (
        "use_case/store/collection.rs",
        &[
            "checks",
            "index",
            "ledger",
            "organisation",
            "registry",
            "workspaces",
        ],
    ),
];

/// The crossings that exist now: the file, the system it names, and the slice that removes the
/// crossing. #497 moves folders and their reading into the store as Git objects, and what a landing
/// computes from them with it, #471 seals a proposal there, #509 has checks follow `main` by
/// position, #513 writes history and blame after the landing, and #615 removes the rest.
const CROSSINGS: [(&str, &str, &str); 51] = [
    ("domain/store/derivation.rs", "index", "#497"),
    ("domain/store/derivation.rs", "ledger", "#497"),
    ("domain/store/tree.rs", "ledger", "#497"),
    ("domain/store/upload.rs", "checks", "#615"),
    ("domain/store/upload.rs", "workspaces", "#615"),
    ("port/driving/checks/jobs.rs", "index", "#497"),
    ("port/driving/checks/mod.rs", "index", "#497"),
    ("port/driving/checks/revert.rs", "index", "#497"),
    ("port/driving/checks/runs.rs", "index", "#497"),
    (
        "port/driving/workspaces/source_control.rs",
        "checks",
        "#615",
    ),
    ("port/driving/workspaces/source_control.rs", "index", "#615"),
    ("use_case/checks/cache_refs.rs", "index", "#509"),
    ("use_case/checks/first_parent.rs", "index", "#509"),
    ("use_case/checks/jobs.rs", "index", "#497"),
    ("use_case/checks/jobs.rs", "store", "#615"),
    ("use_case/checks/last_green.rs", "index", "#509"),
    ("use_case/checks/mod.rs", "index", "#497"),
    ("use_case/checks/owed_checks_relay.rs", "ledger", "#509"),
    ("use_case/checks/plan.rs", "index", "#497"),
    ("use_case/checks/plan.rs", "ledger", "#497"),
    ("use_case/checks/post_land_checks.rs", "index", "#509"),
    ("use_case/checks/post_land_checks.rs", "ledger", "#509"),
    ("use_case/checks/post_land_checks.rs", "workspaces", "#509"),
    ("use_case/checks/run_jobs.rs", "index", "#497"),
    ("use_case/checks/run_jobs.rs", "store", "#615"),
    ("use_case/checks/runs.rs", "index", "#497"),
    ("use_case/checks/runs.rs", "store", "#615"),
    ("use_case/checks/tree_checks.rs", "index", "#497"),
    ("use_case/index/blame.rs", "workspaces", "#513"),
    ("use_case/index/history.rs", "workspaces", "#513"),
    ("use_case/index/read_file.rs", "store", "#615"),
    ("use_case/index/read_file.rs", "workspaces", "#615"),
    ("use_case/ledger/land.rs", "index", "#497"),
    ("use_case/ledger/land.rs", "workspaces", "#497"),
    ("use_case/ledger/overlap.rs", "index", "#497"),
    ("use_case/ledger/proposal_refs.rs", "index", "#471"),
    ("use_case/ledger/proposal_refs.rs", "workspaces", "#471"),
    ("use_case/ledger/release_refs.rs", "index", "#497"),
    ("use_case/ledger/release_refs.rs", "workspaces", "#615"),
    ("use_case/organisation/import_bundle.rs", "index", "#497"),
    (
        "use_case/organisation/import_bundle.rs",
        "workspaces",
        "#497",
    ),
    ("use_case/store/upload.rs", "checks", "#615"),
    ("use_case/store/upload.rs", "workspaces", "#615"),
    ("use_case/workspaces/close.rs", "checks", "#615"),
    ("use_case/workspaces/expiry.rs", "checks", "#615"),
    ("use_case/workspaces/source_control.rs", "checks", "#615"),
    ("use_case/workspaces/source_control.rs", "index", "#615"),
    ("use_case/workspaces/source_control.rs", "ledger", "#615"),
    ("use_case/workspaces/source_control.rs", "store", "#615"),
    ("use_case/workspaces/workspace.rs", "index", "#497"),
    ("use_case/workspaces/workspace.rs", "store", "#615"),
];

/// What a crossing is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    /// A module names a system its own may not call.
    NotCalled,
    /// A module names another system's use case, which a call does not go through.
    UseCase,
    /// A module sits under a ring in a directory that is no system.
    NoSystem,
}

/// One crossing found: the file, relative to `src/`, the system it names, and what it is.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Crossing {
    file: String,
    system: String,
    kind: Kind,
}

/// The ring and system a file under `src/` belongs to, or `None` for one at the root of a ring or
/// of the crate. A directory under a ring that is no system is its own "system", so that the check
/// reports it.
#[cfg(test)]
fn place(file: &str) -> Option<(&'static str, String)> {
    RINGS.iter().find_map(|ring| {
        let rest = file.strip_prefix(ring)?.strip_prefix('/')?;
        let (system, _) = rest.split_once('/')?;
        Some((*ring, system.to_owned()))
    })
}

/// The module path of a file under `src/`, as `crate::` names it.
#[cfg(test)]
fn module_of(file: &str) -> Vec<String> {
    let stem = file.trim_end_matches(".rs");
    let mut segments: Vec<String> = stem.split('/').map(str::to_owned).collect();
    if segments
        .last()
        .is_some_and(|last| last == "mod" || last == "lib")
    {
        segments.pop();
    }
    segments
}

/// Every path a source names from `crate`, `super` or `self`, as segments after `crate`: the ones
/// in `use` trees, braces expanded, and the ones written out in code. Comments are skipped.
#[cfg(test)]
fn named_paths(file: &str, source: &str) -> Vec<Vec<String>> {
    let code: String = source
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut paths = Vec::new();
    let mut rest = code.as_str();
    while let Some(at) = rest.find("use ") {
        let before_ok = at == 0
            || !rest[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after = &rest[at + 4..];
        let end = after.find(';').unwrap_or(after.len());
        if before_ok {
            expand(String::new(), &after[..end], &mut paths);
        }
        rest = &after[end..];
    }
    let mut written = code.as_str();
    while let Some(at) = written.find("::") {
        let start = written[..at]
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
            .map_or(0, |at| at + 1);
        let end = written[at..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
            .map_or(written.len(), |end| at + end);
        paths.push(written[start..end].to_owned());
        written = &written[end..];
    }
    let module = module_of(file);
    paths
        .iter()
        .filter_map(|path| resolve(&module, path))
        .collect()
}

/// Expands one `use` tree into the paths it names, each prefixed by `prefix`.
#[cfg(test)]
fn expand(prefix: String, tree: &str, paths: &mut Vec<String>) {
    let tree = tree.trim();
    let Some(open) = tree.find('{') else {
        let path = tree.split(" as ").next().unwrap_or(tree).trim();
        paths.push(format!("{prefix}{path}"));
        return;
    };
    let head = format!("{prefix}{}", &tree[..open]);
    let inner = &tree[open + 1..tree.rfind('}').unwrap_or(tree.len())];
    let mut depth = 0;
    let mut from = 0;
    for (at, c) in inner.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                expand(head.clone(), &inner[from..at], paths);
                from = at + 1;
            }
            _ => {}
        }
    }
    if !inner[from..].trim().is_empty() {
        expand(head, &inner[from..], paths);
    }
}

/// A path as segments after `crate`, with `super` and `self` taken from the module it is written
/// in, or `None` for a path that does not start in this crate.
#[cfg(test)]
fn resolve(module: &[String], path: &str) -> Option<Vec<String>> {
    let segments: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
    let (first, rest) = segments.split_first()?;
    let mut resolved: Vec<String> = match *first {
        "crate" => Vec::new(),
        "self" => module.to_vec(),
        "super" => module.get(..module.len().checked_sub(1)?)?.to_vec(),
        _ => return None,
    };
    for segment in rest {
        if *segment == "super" {
            resolved.pop()?;
        } else if *segment != "self" {
            resolved.push((*segment).to_owned());
        }
    }
    Some(resolved)
}

/// The ring and system a path after `crate` names, if it names one. A module at the root of a ring
/// names none.
#[cfg(test)]
fn target(path: &[String]) -> Option<(&'static str, String)> {
    let joined = path.join("/");
    let (ring, system) = place(&format!("{joined}/"))?;
    SYSTEMS.contains(&system.as_str()).then_some((ring, system))
}

/// The crossings of the given sources, each a file relative to `src/` and its text.
#[cfg(test)]
fn crossings(sources: &[(String, String)]) -> BTreeSet<Crossing> {
    let may_call: BTreeMap<&str, &[&str]> = MAY_CALL.into_iter().collect();
    let spanning: BTreeMap<&str, &[&str]> = SPANNING.into_iter().collect();
    let mut found = BTreeSet::new();
    for (file, source) in sources {
        let Some((_, mine)) = place(file) else {
            continue;
        };
        if !SYSTEMS.contains(&mine.as_str()) {
            found.insert(Crossing {
                file: file.clone(),
                system: mine.clone(),
                kind: Kind::NoSystem,
            });
            continue;
        }
        let calls = may_call.get(mine.as_str()).copied().unwrap_or(&[]);
        let reaches = spanning.get(file.as_str()).copied().unwrap_or(&[]);
        for path in named_paths(file, source) {
            let Some((ring, theirs)) = target(&path) else {
                continue;
            };
            if theirs == mine
                || theirs == "organisation"
                || reaches.contains(&theirs.as_str())
                || VALUES.iter().any(|value| path.join("/").starts_with(value))
            {
                continue;
            }
            let kind = if ring == "use_case" {
                Kind::UseCase
            } else if calls.contains(&theirs.as_str()) {
                continue;
            } else {
                Kind::NotCalled
            };
            found.insert(Crossing {
                file: file.clone(),
                system: theirs,
                kind,
            });
        }
    }
    found
}

/// What differs between the crossings found and the list: those found and not listed, and those
/// listed and not found. A file and a system are listed once, whatever kinds it has.
#[cfg(test)]
fn against_list(
    found: &BTreeSet<Crossing>,
    listed: &[(&str, &str, &str)],
) -> (Vec<Crossing>, Vec<String>) {
    let listed_pairs: BTreeSet<(&str, &str)> = listed
        .iter()
        .map(|(file, system, _)| (*file, *system))
        .collect();
    let found_pairs: BTreeSet<(&str, &str)> = found
        .iter()
        .map(|crossing| (crossing.file.as_str(), crossing.system.as_str()))
        .collect();
    let unlisted = found
        .iter()
        .filter(|crossing| {
            crossing.kind == Kind::NoSystem
                || !listed_pairs.contains(&(crossing.file.as_str(), crossing.system.as_str()))
        })
        .cloned()
        .collect();
    let gone = listed_pairs
        .difference(&found_pairs)
        .map(|(file, system)| format!("{file} -> {system}"))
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

/// One source, for the cases below.
#[cfg(test)]
fn one(file: &str, source: &str) -> Vec<(String, String)> {
    vec![(file.to_owned(), source.to_owned())]
}

#[test]
fn the_systems_cross_only_where_permitted_or_listed() {
    let found = crossings(&sources());
    let (unlisted, gone) = against_list(&found, &CROSSINGS);
    assert!(
        unlisted.is_empty(),
        "crossings that are neither permitted (ADR 0114) nor listed with the slice that removes \
         them: {unlisted:#?}"
    );
    assert!(
        gone.is_empty(),
        "listed crossings that no longer exist; take them off the list: {gone:#?}"
    );
}

#[test]
fn every_listed_crossing_names_a_system_and_a_slice() {
    for (file, system, slice) in CROSSINGS {
        assert!(place(file).is_some(), "{file} is in no system");
        assert!(
            SYSTEMS.contains(&system),
            "{file} names {system}, which is no system"
        );
        assert!(
            slice.starts_with('#') && slice[1..].parse::<u32>().is_ok(),
            "{file} -> {system} names no slice: {slice:?}"
        );
    }
}

#[test]
fn a_module_naming_a_system_its_own_may_not_call_is_caught() {
    let found = crossings(&one(
        "domain/store/tree.rs",
        "use crate::domain::ledger::changeset::Changeset;\n",
    ));
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Crossing {
            file: "domain/store/tree.rs".to_owned(),
            system: "ledger".to_owned(),
            kind: Kind::NotCalled,
        }]
    );
}

#[test]
fn a_module_naming_another_systems_use_case_is_caught_where_it_may_call_that_system() {
    let found = crossings(&one(
        "use_case/checks/plan.rs",
        "fn plan() { crate::use_case::ledger::land::land(); }\n",
    ));
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Crossing {
            file: "use_case/checks/plan.rs".to_owned(),
            system: "ledger".to_owned(),
            kind: Kind::UseCase,
        }]
    );
}

#[test]
fn a_crossing_in_braces_or_through_super_is_caught() {
    let found = crossings(&[
        (
            "port/driven/index/derived_data.rs".to_owned(),
            "use crate::{domain::{store::path::Path, workspaces::draft::Draft}};\n".to_owned(),
        ),
        (
            "domain/store/tree.rs".to_owned(),
            "use super::super::workspaces::draft::Draft;\n".to_owned(),
        ),
    ]);
    let systems: Vec<(&str, &str)> = found
        .iter()
        .map(|crossing| (crossing.file.as_str(), crossing.system.as_str()))
        .collect();
    assert_eq!(
        systems,
        [
            ("domain/store/tree.rs", "workspaces"),
            ("port/driven/index/derived_data.rs", "workspaces"),
        ]
    );
}

#[test]
fn a_module_in_a_directory_that_is_no_system_is_caught() {
    let found = crossings(&one("use_case/source/land.rs", "fn land() {}\n"));
    let (unlisted, _) = against_list(&found, &[]);
    assert_eq!(
        unlisted,
        [Crossing {
            file: "use_case/source/land.rs".to_owned(),
            system: "source".to_owned(),
            kind: Kind::NoSystem,
        }]
    );
}

#[test]
fn a_crossing_not_on_the_list_fails_and_one_on_it_passes() {
    let found = crossings(&one(
        "use_case/store/read.rs",
        "use crate::port::driven::index::derived_data::DerivedData;\n",
    ));
    let (unlisted, _) = against_list(&found, &[]);
    assert_eq!(unlisted.len(), 1);
    let (unlisted, gone) = against_list(&found, &[("use_case/store/read.rs", "index", "#497")]);
    assert!(unlisted.is_empty());
    assert!(gone.is_empty());
    let (_, gone) = against_list(
        &BTreeSet::new(),
        &[("use_case/store/read.rs", "index", "#497")],
    );
    assert_eq!(gone, ["use_case/store/read.rs -> index"]);
}

#[test]
fn what_a_system_may_call_and_the_organisation_system_pass() {
    let found = crossings(&one(
        "use_case/checks/jobs.rs",
        "use crate::port::driven::ledger::changeset_log::ChangesetLog;\n\
         use crate::domain::organisation::repository::RepositoryId;\n\
         use crate::use_case::environment::Environment;\n\
         use crate::use_case::checks::plan;\n\
         // use crate::use_case::ledger::land;\n",
    ));
    assert!(found.is_empty(), "{found:?}");
}
