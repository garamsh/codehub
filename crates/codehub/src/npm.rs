//! The settings of the organisations' npm registries (ADR 0109): the URL clients reach this
//! server at, which a published package's `repository` must name, the largest publication read,
//! and how many are read at once.

use std::fmt;
use std::num::NonZeroUsize;

use app::domain::registry::package::Origin;
use clap::Args;

/// The largest publication read by default, in bytes: a tarball of 48 MiB, as base64 in JSON.
const PUBLISH_LIMIT: usize = 64 * 1024 * 1024;

/// The publications a process reads at once by default. A publication at the limit holds at most
/// twice the limit while it is read (its bytes and their JSON), so two hold 256 MiB at the default
/// limit, half of the chart's 512 MiB for `api`.
const PUBLISH_CONCURRENCY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// The settings of the npm registries. They are served where the public URL is given, and every
/// npm route answers 404 where it is not.
#[derive(Args, Clone, Debug)]
pub struct NpmOptions {
    /// The URL clients reach this server at, such as `https://codehub.example.com`: the base of
    /// every tarball URL, and the host a published package's `repository` must name.
    #[arg(long, env = "CODEHUB_PUBLIC_URL")]
    pub public_url: Option<String>,
    /// The largest request to publish read, in bytes; the tarball is in it as base64.
    #[arg(long, env = "CODEHUB_NPM_PUBLISH_LIMIT", default_value_t = PUBLISH_LIMIT)]
    pub npm_publish_limit: usize,
    /// The publications a process reads at once; one more is answered 503 with `Retry-After`
    /// before its body is read.
    #[arg(
        long,
        env = "CODEHUB_NPM_PUBLISH_CONCURRENCY",
        default_value_t = PUBLISH_CONCURRENCY
    )]
    pub npm_publish_concurrency: NonZeroUsize,
}

impl Default for NpmOptions {
    fn default() -> Self {
        Self {
            public_url: None,
            npm_publish_limit: PUBLISH_LIMIT,
            npm_publish_concurrency: PUBLISH_CONCURRENCY,
        }
    }
}

/// The npm registries as the settings give them.
pub(crate) struct Npm {
    /// The public URL, without a `/` at its end.
    pub(crate) public_url: String,
    /// Its scheme and authority; a package's `repository` is compared with the authority.
    pub(crate) origin: Origin,
    /// The largest publication read, in bytes.
    pub(crate) publish_limit: usize,
    /// The publications read at once.
    pub(crate) publish_concurrency: NonZeroUsize,
}

/// The public URL is not an `http` or `https` URL with a host.
#[derive(Debug)]
pub struct NpmError(String);

impl fmt::Display for NpmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CODEHUB_PUBLIC_URL {:?} is not an http or https URL with a host, such as \
             https://codehub.example.com",
            self.0
        )
    }
}

impl std::error::Error for NpmError {}

impl NpmOptions {
    /// The registries, or `None` where the public URL is not given.
    ///
    /// # Errors
    ///
    /// [`NpmError`] where the public URL is given but is no URL a client could reach.
    pub(crate) fn configure(&self) -> Result<Option<Npm>, NpmError> {
        let Some(url) = self.public_url.as_deref() else {
            return Ok(None);
        };
        let origin: Origin = url.parse().map_err(|_| NpmError(url.to_owned()))?;
        Ok(Some(Npm {
            public_url: url.trim_end_matches('/').to_owned(),
            origin,
            publish_limit: self.npm_publish_limit,
            publish_concurrency: self.npm_publish_concurrency,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_nothing_without_a_public_url() {
        assert!(matches!(NpmOptions::default().configure(), Ok(None)));
    }

    #[test]
    fn trims_the_public_url_and_refuses_one_with_no_host() {
        let given = |url: &str| NpmOptions {
            public_url: Some(url.to_owned()),
            ..NpmOptions::default()
        };
        let configured = given("https://Codehub.example.com/").configure();
        assert!(matches!(
            configured,
            Ok(Some(Npm { ref public_url, ref origin, .. }))
                if public_url == "https://Codehub.example.com"
                    && origin.to_string() == "https://codehub.example.com"
        ));
        assert!(given("codehub.example.com").configure().is_err());
    }
}
