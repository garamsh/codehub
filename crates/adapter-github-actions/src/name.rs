//! Check names and labels from what a workflow calls its jobs and runners (ADR 0104).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use app::domain::organisation::name::CheckName;
use sha2::{Digest, Sha256};

/// The longest name a check may have, in bytes.
const MAX_NAME: usize = 63;

/// How many hexadecimal digits of the hash a cut name ends with.
const HASH_DIGITS: usize = 8;

/// `text` as a name or label: lowercased, with every byte other than a letter, a digit or `-`
/// replaced by `-`, and the hyphens it would start with left out. Empty where nothing is left.
pub(crate) fn normalise(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|character| {
            let lower = character.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' {
                lower
            } else {
                '-'
            }
        })
        .collect();
    replaced.trim_start_matches('-').to_owned()
}

/// The first [`HASH_DIGITS`] hexadecimal digits of the SHA-256 of `full`.
fn short_hash(full: &str) -> String {
    let digest = Sha256::digest(full.as_bytes());
    let mut text = String::new();
    for byte in digest.iter().take(HASH_DIGITS / 2) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// `normalised` cut to leave room for a hyphen and the hash of `full`, and given them.
fn cut(normalised: &str, full: &str) -> String {
    let room = MAX_NAME - HASH_DIGITS - 1;
    // Every byte of a normalised name is ASCII, so any byte offset is a character boundary.
    let kept = normalised
        .get(..room.min(normalised.len()))
        .unwrap_or(normalised);
    let kept = kept.trim_end_matches('-');
    if kept.is_empty() {
        short_hash(full)
    } else {
        format!("{kept}-{}", short_hash(full))
    }
}

/// The check name of each `(wanted, full)` in order: `wanted` normalised, or, where that is empty,
/// longer than a name may be or shared with another, cut and given the hash of `full`, which
/// tells the checks apart.
pub(crate) fn assign(names: &[(String, String)]) -> Vec<CheckName> {
    let normalised: Vec<String> = names.iter().map(|(wanted, _)| normalise(wanted)).collect();
    let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
    for name in &normalised {
        *uses.entry(name.as_str()).or_default() += 1;
    }
    normalised
        .iter()
        .zip(names)
        .map(|(name, (_, full))| {
            let shared = uses.get(name.as_str()).copied().unwrap_or_default() > 1;
            let text = if name.is_empty() || name.len() > MAX_NAME || shared {
                cut(name, full)
            } else {
                name.clone()
            };
            // A normalised or cut name is 1 to 63 bytes of a-z, 0-9 and '-' that starts with
            // neither '-' nor nothing, which is every check name.
            text.parse().unwrap_or_else(|_| {
                short_hash(full)
                    .parse()
                    .unwrap_or_else(|_| unreachable!("hexadecimal digits are a name"))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(wanted: &[(&str, &str)]) -> Vec<String> {
        let owned: Vec<(String, String)> = wanted
            .iter()
            .map(|(name, full)| ((*name).to_owned(), (*full).to_owned()))
            .collect();
        assign(&owned).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn lowercases_and_replaces_what_a_name_cannot_hold() {
        assert_eq!(normalise("CI-Build_And.Test"), "ci-build-and-test");
        assert_eq!(normalise("_private-job"), "private-job");
        assert_eq!(normalise("ünïcode"), "n-code");
        assert_eq!(normalise("ubuntu-latest"), "ubuntu-latest");
    }

    #[test]
    fn a_name_that_fits_and_is_not_shared_is_kept() {
        assert_eq!(names(&[("ci-test", "ci.yml/test")]), ["ci-test"]);
    }

    #[test]
    fn a_shared_name_is_cut_and_given_the_hash_of_each_full_name() {
        let given = names(&[("ci-test", "ci.yml/test"), ("ci-test", "ci.yaml/test")]);
        assert_eq!(given[0], format!("ci-test-{}", short_hash("ci.yml/test")));
        assert_eq!(given[1], format!("ci-test-{}", short_hash("ci.yaml/test")));
        assert_ne!(given[0], given[1]);
    }

    #[test]
    fn a_long_name_is_cut_to_63_bytes_with_its_hash() {
        let long = "w-".to_owned() + &"x".repeat(80);
        let given = names(&[(long.as_str(), "w.yml/long")]);
        assert_eq!(given[0].len(), 63);
        assert!(
            given[0].ends_with(&short_hash("w.yml/long")),
            "{}",
            given[0]
        );
    }

    #[test]
    fn the_hash_is_fixed_by_the_full_name_alone() {
        // SHA-256 of "ci.yml/test", its first four bytes in hexadecimal.
        assert_eq!(short_hash("ci.yml/test"), {
            let digest = Sha256::digest(b"ci.yml/test");
            format!(
                "{:02x}{:02x}{:02x}{:02x}",
                digest[0], digest[1], digest[2], digest[3]
            )
        });
        assert_eq!(short_hash("ci.yml/test"), short_hash("ci.yml/test"));
    }

    #[test]
    fn a_name_of_nothing_but_hyphens_is_its_hash() {
        assert_eq!(names(&[("___", "x.yml/___")]), [short_hash("x.yml/___")]);
    }
}
