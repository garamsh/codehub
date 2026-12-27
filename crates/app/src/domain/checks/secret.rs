//! Job secrets (ADR 0095, ADR 0111): a value a repository keeps for its trusted jobs, under a
//! name the job's command reads it by. A value is written and never read back by any caller but
//! a trusted job's own agent, and nothing prints it.

use std::fmt;
use std::str::FromStr;

/// The longest name a secret takes, in bytes.
pub const SECRET_NAME_LIMIT: usize = 128;

/// The largest value a secret holds, in bytes.
pub const SECRET_VALUE_LIMIT: usize = 64 * 1024;

/// The most secrets a repository holds.
pub const REPOSITORY_SECRET_COUNT_LIMIT: usize = 100;

/// The most bytes a repository's secrets take together in a command's environment, each its
/// [`environment_size`]. A command's environment and arguments are bounded together (on Linux a
/// quarter of the stack limit, 2 MiB under the usual 8 MiB), and past that the command does not
/// start (`E2BIG`), so the secrets leave most of it to the job's own variables and arguments.
pub const REPOSITORY_SECRET_BYTES_LIMIT: usize = 512 * 1024;

/// The bytes the secret `name` holding `value` takes in a command's environment: the name, `=`,
/// the value and the NUL that ends it.
#[must_use]
pub fn environment_size(name: &SecretName, value: &SecretValue) -> usize {
    name.0.len() + 1 + value.0.len() + 1
}

/// What no secret's name starts with: the job's own variables are named so (`execution.md`).
const RESERVED_PREFIX: &str = "CODEHUB_";

/// The names no secret takes, compared without regard to case: variables the shell, the dynamic
/// linker and common tools read to decide what runs, where and through what (ADR 0111). They do
/// not cover every tool's variables, so a holder of `secrets` can still change what a job does.
const RESERVED_NAMES: [&str; 6] = ["PATH", "HOME", "SHELL", "ENV", "BASH_ENV", "IFS"];

/// What no secret's name starts with, compared without regard to case: the dynamic linkers' and
/// the TLS libraries' certificate locations.
const RESERVED_NAME_PREFIXES: [&str; 3] = ["LD_", "DYLD_", "SSL_CERT_"];

/// What no secret's name ends with, compared without regard to case: the proxies'.
const RESERVED_NAME_SUFFIX: &str = "_PROXY";

/// Whether `text` is a name a secret may not take, without regard to case.
fn reserved(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    upper.starts_with(RESERVED_PREFIX)
        || RESERVED_NAMES.contains(&upper.as_str())
        || RESERVED_NAME_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        || upper.ends_with(RESERVED_NAME_SUFFIX)
}

/// A secret's name: an environment variable's name, upper-case ASCII letters, digits and `_`, not
/// starting with a digit, at most [`SECRET_NAME_LIMIT`] bytes, and none that changes what the
/// job runs: `CODEHUB_*`, `PATH`, `HOME`, `SHELL`, `ENV`, `BASH_ENV`, `IFS`, `LD_*`, `DYLD_*`,
/// `SSL_CERT_*` and `*_PROXY`, whatever their case.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SecretName(String);

/// A secret as it is listed: its name and when its value was last set, never the value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedSecret {
    /// The secret's name.
    pub name: SecretName,
    /// Unix seconds by the store's clock, to be shown only; `None` for a value set before the
    /// store kept it.
    pub updated_at: Option<i64>,
}

/// Why a text is not a secret's name or a value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SecretError(&'static str);

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for SecretError {}

impl FromStr for SecretName {
    type Err = SecretError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bytes = text.bytes();
        let starts_well = bytes
            .next()
            .is_some_and(|first| first.is_ascii_uppercase() || first == b'_');
        let rest_well =
            bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        if !starts_well || !rest_well || text.len() > SECRET_NAME_LIMIT {
            return Err(SecretError(
                "a secret's name is 1 to 128 upper-case ASCII letters, digits and `_`, not starting \
                 with a digit",
            ));
        }
        if reserved(text) {
            return Err(SecretError(
                "a secret's name is none of CODEHUB_*, PATH, HOME, SHELL, ENV, BASH_ENV, IFS, LD_*, \
                 DYLD_*, SSL_CERT_* and *_PROXY",
            ));
        }
        Ok(Self(text.to_owned()))
    }
}

impl SecretName {
    /// The name's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A secret's value in clear: UTF-8 text of 1 to [`SECRET_VALUE_LIMIT`] bytes with no NUL, so that
/// it can be an environment variable's value. It has no `Display`, and its `Debug` shows none of
/// it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// `text` as a value.
    ///
    /// # Errors
    ///
    /// [`SecretError`] where it is empty, longer than [`SECRET_VALUE_LIMIT`] or holds a NUL.
    pub fn new(text: String) -> Result<Self, SecretError> {
        if text.is_empty() || text.len() > SECRET_VALUE_LIMIT || text.contains('\0') {
            return Err(SecretError(
                "a secret's value is 1 to 65536 bytes of UTF-8 text with no NUL",
            ));
        }
        Ok(Self(text))
    }

    /// The value's text, for the one place that hands it on: the job API's answer.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(redacted)")
    }
}

/// A value sealed by a [`crate::port::driven::checks::secret_sealer::SecretSealer`]: opaque bytes
/// that open only under the key and for the repository and name it was sealed for.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed(Vec<u8>);

impl Sealed {
    /// The sealed `bytes`, as a sealer made them or a store kept them.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealed({} bytes)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_an_environment_variable_name_outside_codehubs_own() {
        for good in ["NPM_TOKEN", "_X", "A1", "AWS_SECRET_ACCESS_KEY"] {
            assert_eq!(
                good.parse::<SecretName>().map(|name| name.0),
                Ok(good.to_owned())
            );
        }
        for bad in ["", "npm_token", "1A", "A-B", "A B", "CODEHUB_JOB", "É"] {
            assert!(bad.parse::<SecretName>().is_err(), "{bad:?}");
        }
        assert!("A".repeat(SECRET_NAME_LIMIT).parse::<SecretName>().is_ok());
        assert!(
            "A".repeat(SECRET_NAME_LIMIT + 1)
                .parse::<SecretName>()
                .is_err()
        );
    }

    #[test]
    fn a_name_that_changes_what_the_job_runs_is_refused() {
        for bad in [
            "PATH",
            "HOME",
            "SHELL",
            "ENV",
            "BASH_ENV",
            "IFS",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "ALL_PROXY",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            assert!(bad.parse::<SecretName>().is_err(), "{bad:?}");
        }
        for good in [
            "PATHS",
            "MY_PATH",
            "HOMEBREW_TOKEN",
            "ENVIRONMENT",
            "PROXY",
            "LDAP_PASS",
        ] {
            assert!(good.parse::<SecretName>().is_ok(), "{good:?}");
        }
    }

    #[test]
    fn the_names_are_refused_whatever_their_case() {
        for bad in [
            "path",
            "Home",
            "ifs",
            "ld_preload",
            "Dyld_x",
            "https_proxy",
            "ssl_cert_file",
            "codehub_job",
        ] {
            assert!(reserved(bad), "{bad:?}");
        }
        assert!(!reserved("npm_token"));
    }

    #[test]
    fn a_name_reads_and_prints_as_the_text_it_was_parsed_from() {
        let name: SecretName = "NPM_TOKEN".parse().unwrap();

        assert_eq!(name.as_str(), "NPM_TOKEN");
        assert_eq!(name.to_string(), "NPM_TOKEN");
    }

    #[test]
    fn a_value_exposes_the_text_it_was_made_from() {
        let value = SecretValue::new("hunter2".to_owned()).unwrap();

        assert_eq!(value.expose(), "hunter2");
    }

    #[test]
    fn a_value_is_text_with_no_nul_within_its_limit() {
        assert!(SecretValue::new("s3cret".to_owned()).is_ok());
        assert!(SecretValue::new("x".repeat(SECRET_VALUE_LIMIT)).is_ok());
        assert!(SecretValue::new(String::new()).is_err());
        assert!(SecretValue::new("a\0b".to_owned()).is_err());
        assert!(SecretValue::new("x".repeat(SECRET_VALUE_LIMIT + 1)).is_err());
    }

    #[test]
    fn a_secret_takes_its_name_its_value_and_two_bytes_in_the_environment() {
        let name: SecretName = "NPM_TOKEN".parse().unwrap();
        let value = SecretValue::new("abc".to_owned()).unwrap();
        assert_eq!(environment_size(&name, &value), "NPM_TOKEN=abc\0".len());
    }

    #[test]
    fn neither_a_value_nor_a_sealed_value_prints_its_content() {
        let value = SecretValue::new("hunter2".to_owned()).unwrap();
        assert_eq!(format!("{value:?}"), "SecretValue(redacted)");
        let sealed = Sealed::new(b"hunter2".to_vec());
        assert_eq!(format!("{sealed:?}"), "Sealed(7 bytes)");
    }
}
