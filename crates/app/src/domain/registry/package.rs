//! npm packages (ADR 0097, ADR 0109): their names, versions, dist-tags and tarball digests, and
//! the repository a manifest names. Each is parsed once and trusted after.

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha512};

use crate::domain::organisation::name::{OrganisationName, RepositoryName};

/// The longest package name, in bytes, scope included (npm's bound).
const MAX_NAME_LEN: usize = 214;
/// The longest version, in bytes.
const MAX_VERSION_LEN: usize = 256;
/// The longest dist-tag, in bytes.
const MAX_TAG_LEN: usize = 64;

/// The name of a package: `@<organisation>/<name>`, scoped by the organisation whose registry
/// serves it. The name is lowercase, at most 214 bytes with its scope, and holds only ASCII
/// letters, digits, `-`, `.`, `_` and `~`, starting with neither `.` nor `_`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PackageName {
    organisation: OrganisationName,
    name: String,
}

/// Why text is not a package name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackageNameError {
    /// The name has no `@<scope>/` in front.
    Unscoped,
    /// The scope is not an organisation's name.
    Scope,
    /// The name after the scope is empty, too long or holds what npm refuses.
    Malformed,
}

impl fmt::Display for PackageNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unscoped => f.write_str("a package's name is @<organisation>/<name>"),
            Self::Scope => f.write_str("a package's scope is the name of an organisation"),
            Self::Malformed => f.write_str(
                "a package's name is at most 214 bytes of lowercase ASCII letters, digits, \
                 '-', '.', '_' and '~', starting with neither '.' nor '_'",
            ),
        }
    }
}

impl std::error::Error for PackageNameError {}

impl PackageName {
    /// The organisation the package is scoped by.
    #[must_use]
    pub const fn organisation(&self) -> &OrganisationName {
        &self.organisation
    }

    /// The name after the scope.
    #[must_use]
    pub fn unscoped(&self) -> &str {
        &self.name
    }
}

impl FromStr for PackageName {
    type Err = PackageNameError;

    fn from_str(text: &str) -> Result<Self, PackageNameError> {
        let scoped = text.strip_prefix('@').ok_or(PackageNameError::Unscoped)?;
        let (scope, name) = scoped.split_once('/').ok_or(PackageNameError::Unscoped)?;
        let organisation = scope.parse().map_err(|_| PackageNameError::Scope)?;
        let allowed = |byte: u8| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'-' | b'.' | b'_' | b'~')
        };
        let well_formed = !name.is_empty()
            && text.len() <= MAX_NAME_LEN
            && name.bytes().all(allowed)
            && !name.starts_with(['.', '_']);
        if !well_formed {
            return Err(PackageNameError::Malformed);
        }
        Ok(Self {
            organisation,
            name: name.to_owned(),
        })
    }
}

impl fmt::Display for PackageName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}/{}", self.organisation, self.name)
    }
}

/// A version of a package: a Semantic Versioning 2.0.0 version, at most 256 bytes, kept as
/// written.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PackageVersion(String);

/// Why text is not a version.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PackageVersionError;

impl fmt::Display for PackageVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a version is a semantic version such as 1.2.3 or 1.2.3-beta.1")
    }
}

impl std::error::Error for PackageVersionError {}

impl PackageVersion {
    /// The version as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `text` is a number with no leading zero.
fn numeric(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text.len() == 1 || !text.starts_with('0'))
}

/// Whether `text` is one or more `.` separated identifiers of `[0-9A-Za-z-]`, numeric ones
/// without a leading zero where `numbers` says so.
fn identifiers(text: &str, numbers: bool) -> bool {
    text.split('.').all(|identifier| {
        let alphanumeric = !identifier.is_empty()
            && identifier
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        let all_digits = identifier.bytes().all(|byte| byte.is_ascii_digit());
        alphanumeric && (!numbers || !all_digits || numeric(identifier))
    })
}

impl FromStr for PackageVersion {
    type Err = PackageVersionError;

    fn from_str(text: &str) -> Result<Self, PackageVersionError> {
        if text.len() > MAX_VERSION_LEN {
            return Err(PackageVersionError);
        }
        let (rest, build) = match text.split_once('+') {
            Some((rest, build)) => (rest, Some(build)),
            None => (text, None),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (rest, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let valid = parts.len() == 3
            && parts.iter().all(|part| numeric(part))
            && pre.is_none_or(|pre| identifiers(pre, true))
            && build.is_none_or(|build| identifiers(build, false));
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(PackageVersionError)
        }
    }
}

impl fmt::Display for PackageVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A dist-tag: a name such as `latest` that points at a version. It is at most 64 bytes of ASCII
/// letters, digits, `-`, `.` and `_`, starts with a letter, and reads as no version or range, so
/// neither `v1` nor `x`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DistTag(String);

/// Why text is not a dist-tag.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DistTagError;

impl fmt::Display for DistTagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a dist-tag is at most 64 bytes of ASCII letters, digits, '-', '.' and '_', starts \
             with a letter and is not a version or a range",
        )
    }
}

impl std::error::Error for DistTagError {}

impl DistTag {
    /// The tag `npm install` takes where none is named.
    #[must_use]
    pub fn latest() -> Self {
        Self("latest".to_owned())
    }

    /// The tag as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for DistTag {
    type Err = DistTagError;

    fn from_str(text: &str) -> Result<Self, DistTagError> {
        let mut bytes = text.bytes();
        let first = bytes.next().ok_or(DistTagError)?;
        let second = text.as_bytes().get(1).copied();
        let range_like = matches!(text, "x" | "X")
            || (matches!(first, b'v' | b'V') && second.is_some_and(|byte| byte.is_ascii_digit()));
        let valid = text.len() <= MAX_TAG_LEN
            && first.is_ascii_alphabetic()
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
            && !range_like;
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(DistTagError)
        }
    }
}

impl fmt::Display for DistTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-512 digest of a tarball's bytes: what npm's `integrity` names as `sha512-…`, and what
/// the tarball is stored under.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TarballDigest([u8; 64]);

impl TarballDigest {
    /// The digest of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha512::digest(bytes).into())
    }

    /// The digest whose 64 bytes are `bytes`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    /// The digest's bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    /// The digest in lowercase hexadecimal, 128 digits.
    #[must_use]
    pub fn hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The digest of the 128 hexadecimal digits `text`; `None` where it is not that.
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 128 {
            return None;
        }
        let mut bytes = [0_u8; 64];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Self(bytes))
    }
}

/// Where this server is reached: the host and port a package's `repository` URL must name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Origin {
    /// Whether the server is reached over `https`; a repository URL of either scheme names it.
    secure: bool,
    authority: String,
}

/// Why text is not an origin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OriginError;

impl fmt::Display for OriginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the public URL is http:// or https:// and a host")
    }
}

impl std::error::Error for OriginError {}

/// The host and port of `authority` in lowercase, without any user and without the port the
/// scheme `secure` implies.
fn host(authority: &str, secure: bool) -> String {
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.to_ascii_lowercase();
    let implied = if secure { ":443" } else { ":80" };
    host.strip_suffix(implied).unwrap_or(&host).to_owned()
}

/// The scheme's security and the rest of `url`, for `http://` and `https://` alone.
fn split_scheme(url: &str) -> Option<(bool, &str)> {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    if lower.starts_with("https://") {
        url.get(8..).map(|rest| (true, rest))
    } else if lower.starts_with("http://") {
        url.get(7..).map(|rest| (false, rest))
    } else {
        None
    }
}

impl FromStr for Origin {
    type Err = OriginError;

    /// The origin of the URL `text`, such as `https://codehub.example`; any path is ignored.
    fn from_str(text: &str) -> Result<Self, OriginError> {
        let (secure, rest) = split_scheme(text).ok_or(OriginError)?;
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty() {
            return Err(OriginError);
        }
        Ok(Self {
            secure,
            authority: host(authority, secure),
        })
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.secure { "https" } else { "http" };
        write!(f, "{scheme}://{}", self.authority)
    }
}

/// The repository a package's manifest names in its `repository` field.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NamedRepository {
    /// The organisation.
    pub organisation: OrganisationName,
    /// The repository.
    pub repository: RepositoryName,
}

/// Why a `repository` URL names no repository of this server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RepositoryUrlError {
    /// The URL is not `http://` or `https://`, with `git+` in front or not.
    Scheme,
    /// The URL names another host.
    Host,
    /// The path does not end in an organisation and a repository.
    Path,
}

impl NamedRepository {
    /// The repository the URL `url` names on the server at `origin`: `https://<origin>/<org>/<repo>`,
    /// with `git+` in front or not, `http://` or `https://`, any path before the last two
    /// components, and `.git` or `/` at the end or not.
    ///
    /// # Errors
    ///
    /// [`RepositoryUrlError`] saying what is wrong with the URL.
    pub fn of_url(url: &str, origin: &Origin) -> Result<Self, RepositoryUrlError> {
        let url = url.trim();
        let url = url.strip_prefix("git+").unwrap_or(url);
        let (secure, rest) = split_scheme(url).ok_or(RepositoryUrlError::Scheme)?;
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if host(authority, secure) != origin.authority {
            return Err(RepositoryUrlError::Host);
        }
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let mut components = path.rsplit('/');
        let (Some(repository), Some(organisation)) = (components.next(), components.next()) else {
            return Err(RepositoryUrlError::Path);
        };
        match (organisation.parse(), repository.parse()) {
            (Ok(organisation), Ok(repository)) => Ok(Self {
                organisation,
                repository,
            }),
            _ => Err(RepositoryUrlError::Path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_scoped_name_and_refuses_others() {
        let name: PackageName = "@acme/web-kit.js".parse().unwrap();
        assert_eq!(name.organisation().as_str(), "acme");
        assert_eq!(name.unscoped(), "web-kit.js");
        assert_eq!(name.to_string(), "@acme/web-kit.js");
        assert_eq!(
            "web".parse::<PackageName>(),
            Err(PackageNameError::Unscoped)
        );
        assert_eq!(
            "@Acme/web".parse::<PackageName>(),
            Err(PackageNameError::Scope)
        );
        for malformed in [
            "@acme/",
            "@acme/Web",
            "@acme/.web",
            "@acme/_web",
            "@acme/a/b",
        ] {
            assert_eq!(
                malformed.parse::<PackageName>(),
                Err(PackageNameError::Malformed),
                "{malformed}"
            );
        }
        let longest = format!("@acme/{}", "a".repeat(MAX_NAME_LEN - 6));
        assert!(longest.parse::<PackageName>().is_ok());
        assert!(format!("{longest}a").parse::<PackageName>().is_err());
    }

    #[test]
    fn takes_semantic_versions_alone() {
        for version in [
            "0.0.0",
            "1.2.3",
            "10.20.30",
            "1.0.0-alpha.1",
            "1.0.0-0.3.7+exp.sha.5",
        ] {
            assert!(version.parse::<PackageVersion>().is_ok(), "{version}");
        }
        for version in [
            "1", "1.2", "1.2.3.4", "01.2.3", "1.2.3-01", "1.2.3-", "1.2.3+", "v1.2.3",
        ] {
            assert!(version.parse::<PackageVersion>().is_err(), "{version}");
        }
        assert!("1.0.0+001".parse::<PackageVersion>().is_ok());
    }

    #[test]
    fn takes_a_tag_that_reads_as_no_version() {
        for tag in ["latest", "beta", "next-1.x", "Canary_2"] {
            assert!(tag.parse::<DistTag>().is_ok(), "{tag}");
        }
        for tag in ["", "1.0.0", "v1", "V2", "x", "^1", "a b", "-a"] {
            assert!(tag.parse::<DistTag>().is_err(), "{tag}");
        }
        assert!("a".repeat(MAX_TAG_LEN).parse::<DistTag>().is_ok());
        assert!("a".repeat(MAX_TAG_LEN + 1).parse::<DistTag>().is_err());
    }

    #[test]
    fn writes_and_reads_a_digest_in_hex() {
        let digest = TarballDigest::of(b"abc");
        let hex = digest.hex();
        assert!(hex.starts_with("ddaf35a193617aba"), "{hex}");
        assert_eq!(TarballDigest::from_hex(&hex), Some(digest));
        assert_eq!(TarballDigest::from_hex(&hex[1..]), None);
        assert_eq!(TarballDigest::from_hex(&hex.replace('d', "g")), None);
    }

    #[test]
    fn a_version_and_a_tag_read_back_as_written() {
        let version: PackageVersion = "1.0.0-rc.1+build.5".parse().unwrap();
        assert_eq!(version.as_str(), "1.0.0-rc.1+build.5");
        let tag: DistTag = "next".parse().unwrap();
        assert_eq!(tag.as_str(), "next");
        assert_eq!(tag.to_string(), "next");
    }

    #[test]
    fn takes_a_tag_that_starts_with_v_or_has_a_digit_second() {
        // Only a `v` followed by a digit reads as a version.
        for tag in ["vnext", "v", "a1"] {
            assert!(tag.parse::<DistTag>().is_ok(), "{tag}");
        }
        // Control: with a digit after the `v` it is refused.
        assert!("v1-beta".parse::<DistTag>().is_err());
    }

    #[test]
    fn an_origin_prints_its_scheme_and_host() {
        for (url, origin) in [
            (
                "https://Codehub.example:443/base",
                "https://codehub.example",
            ),
            ("http://codehub.example:8080", "http://codehub.example:8080"),
        ] {
            assert_eq!(url.parse::<Origin>().unwrap().to_string(), origin, "{url}");
        }
    }

    #[test]
    fn each_refusal_says_what_is_expected() {
        let messages = [
            PackageNameError::Unscoped.to_string(),
            PackageNameError::Scope.to_string(),
            PackageNameError::Malformed.to_string(),
            PackageVersionError.to_string(),
            DistTagError.to_string(),
            OriginError.to_string(),
        ];

        assert_eq!(
            messages,
            [
                "a package's name is @<organisation>/<name>",
                "a package's scope is the name of an organisation",
                "a package's name is at most 214 bytes of lowercase ASCII letters, digits, '-', \
                 '.', '_' and '~', starting with neither '.' nor '_'",
                "a version is a semantic version such as 1.2.3 or 1.2.3-beta.1",
                "a dist-tag is at most 64 bytes of ASCII letters, digits, '-', '.' and '_', starts \
                 with a letter and is not a version or a range",
                "the public URL is http:// or https:// and a host",
            ]
        );
    }

    fn named(url: &str) -> Result<(String, String), RepositoryUrlError> {
        let origin: Origin = "https://Codehub.example:443/base".parse().unwrap();
        NamedRepository::of_url(url, &origin)
            .map(|named| (named.organisation.to_string(), named.repository.to_string()))
    }

    #[test]
    fn names_the_repository_of_a_url_on_this_server() {
        let expected = Ok(("acme".to_owned(), "app".to_owned()));
        for url in [
            "https://codehub.example/acme/app",
            "git+https://codehub.example/acme/app.git",
            "http://CODEHUB.example:80/acme/app/",
            "https://codehub.example/base/acme/app#readme",
            "https://user@codehub.example/acme/app",
        ] {
            assert_eq!(named(url), expected, "{url}");
        }
    }

    #[test]
    fn refuses_a_url_of_another_host_scheme_or_shape() {
        assert_eq!(
            named("ssh://git@codehub.example/acme/app"),
            Err(RepositoryUrlError::Scheme)
        );
        assert_eq!(named("github:acme/app"), Err(RepositoryUrlError::Scheme));
        assert_eq!(
            named("https://codehub.example:8443/acme/app"),
            Err(RepositoryUrlError::Host)
        );
        assert_eq!(
            named("https://github.com/acme/app"),
            Err(RepositoryUrlError::Host)
        );
        assert_eq!(
            named("https://codehub.example/app"),
            Err(RepositoryUrlError::Path)
        );
        assert_eq!(
            named("https://codehub.example/Acme/app"),
            Err(RepositoryUrlError::Path)
        );
    }
}
