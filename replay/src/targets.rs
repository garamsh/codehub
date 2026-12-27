//! The `Makefile` targets the checks call that an old commit does not have yet. The replay runs
//! each check there on those it has (`replay/ci/present.sh`), and records the rest.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What one check could not run at a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Absent {
    /// The check's id.
    pub name: String,
    /// The targets the commit's `Makefile` lacks.
    pub targets: Vec<String>,
    /// Whether it lacks every target of the check, so that the check ran nothing.
    pub none: bool,
}

/// The targets of each check, from the lines `<CHECK>_TARGETS := <target>...` of the checks'
/// makefile.
pub fn of_checks(makefile: &str) -> BTreeMap<String, Vec<String>> {
    makefile
        .lines()
        .filter_map(|line| {
            let (name, targets) = line.split_once("_TARGETS :=")?;
            let targets = targets.split_whitespace().map(str::to_owned).collect();
            Some((name.to_ascii_lowercase(), targets))
        })
        .collect()
}

/// The checks among `checks` that `makefile` lacks a target of.
pub fn absent(makefile: &str, checks: &BTreeMap<String, Vec<String>>) -> Vec<Absent> {
    let has = |target: &str| {
        makefile.lines().any(|line| {
            line.strip_prefix(target)
                .and_then(|rest| rest.strip_prefix(':'))
                .is_some_and(|rest| !rest.starts_with('='))
        })
    };
    checks
        .iter()
        .filter_map(|(name, targets)| {
            let lacked: Vec<String> = targets.iter().filter(|one| !has(one)).cloned().collect();
            (!lacked.is_empty()).then(|| Absent {
                name: name.clone(),
                none: lacked.len() == targets.len(),
                targets: lacked,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const MAKEFILE: &str = "web := no\nlint: export X := 1\nlint:\n\t@echo ran lint\n\
                            test: lint\n\t@echo ran test\n";

    #[test]
    fn tells_the_targets_a_commit_lacks_as_the_shim_leaves_them_out() {
        let checks = of_checks("TEST_TARGETS := helm-check test\nWEB_TARGETS := web\nX = 1\n");
        let lacked = absent(MAKEFILE, &checks);
        let told: Vec<(&str, &[String], bool)> = lacked
            .iter()
            .map(|one| (one.name.as_str(), one.targets.as_slice(), one.none))
            .collect();
        assert_eq!(
            told,
            [
                ("test", &["helm-check".to_owned()][..], false),
                ("web", &["web".to_owned()][..], true),
            ]
        );

        let directory = std::env::temp_dir().join(format!("replay-targets-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("Makefile"), MAKEFILE).unwrap();
        let shim = concat!(env!("CARGO_MANIFEST_DIR"), "/ci/present.sh");
        let run = |targets: &[&str]| {
            let output = Command::new("sh")
                .arg(shim)
                .args(targets)
                .current_dir(&directory)
                .env_remove("MAKEFLAGS")
                .output()
                .unwrap();
            assert!(output.status.success(), "{targets:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let both = run(&["helm-check", "test"]);
        let neither = run(&["web"]);
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(both.contains("no target helm-check"), "{both}");
        assert!(both.contains("ran test"), "{both}");
        assert!(neither.contains("no target web"), "{neither}");
        assert!(!neither.contains("ran"), "{neither}");
    }
}
