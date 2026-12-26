//! The settings of the image registry: its token endpoint (ADR 0053) and the signer they build,
//! and the zot a purge removes images from (ADR 0097).

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adapter_distribution_token::{Es256RegistryTokenIssuance, InvalidKey};
use adapter_zot::{InvalidSettings, Settings, Store, ZotImages};
use app::domain::access::spiffe::SpiffeId;
use app::port::driven::registry::registry_token_issuance::RegistryTokenIssuance;
use app::port::driven::registry::repository_images::RepositoryImages;
use clap::Args;
use spiffe_tls::{Svid, SvidFiles};

use crate::settings::{ObjectOptions, SpiffeOptions, redact_url};

/// The settings of the token endpoint. It is on where all four are given, and answers 404 where
/// none is; some but not all is a mistake and stops the server.
#[derive(Args, Clone, Debug, Default)]
pub struct RegistryOptions {
    /// The `iss` of the tokens, which the registry's `auth.token.issuer` names.
    #[arg(long, env = "CODEHUB_REGISTRY_ISSUER")]
    pub registry_issuer: Option<String>,
    /// The `aud` of the tokens, the registry's `auth.token.service`; a request for another
    /// service is refused.
    #[arg(long, env = "CODEHUB_REGISTRY_SERVICE")]
    pub registry_service: Option<String>,
    /// The file holding the PEM PKCS#8 ES256 (P-256) private key the tokens are signed with.
    #[arg(long, env = "CODEHUB_REGISTRY_KEY_FILE")]
    pub registry_key_file: Option<PathBuf>,
    /// The `kid` of the key, which the registry's JWKS names it by.
    #[arg(long, env = "CODEHUB_REGISTRY_KEY_ID")]
    pub registry_key_id: Option<String>,
}

/// The zot a purge removes a repository's images from. It is given where the token endpoint's
/// settings are, and only there.
#[derive(Args, Clone, Default)]
pub struct ImageRemovalOptions {
    /// The URL of zot's HTTP API. zot stores under `oci/` of the object store's bucket, which
    /// the purge reads the manifests of a repository's images from.
    #[arg(long, env = "CODEHUB_REGISTRY_URL")]
    pub registry_url: Option<String>,
    /// zot's exact SPIFFE ID, where the purge calls zot over SPIFFE mTLS (ADR 0093, issue #436):
    /// it then presents this process's SVID and takes only a zot presenting this ID, at an
    /// `https://` `--registry-url`. The default TLS, or none, where absent.
    #[arg(
        long,
        env = "CODEHUB_REGISTRY_SPIFFE_ID",
        requires_all = ["registry_url", "spiffe_certificate", "spiffe_key", "spiffe_bundle"]
    )]
    pub registry_spiffe_id: Option<SpiffeId>,
}

impl fmt::Debug for ImageRemovalOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            registry_url,
            registry_spiffe_id,
        } = self;
        f.debug_struct("ImageRemovalOptions")
            .field("registry_url", &registry_url.as_deref().map(redact_url))
            .field("registry_spiffe_id", registry_spiffe_id)
            .finish()
    }
}

/// What a purge removes images with, and the SVID it presents to zot, which the role reads again
/// from its files while it runs; none where zot is not called over SPIFFE mTLS.
pub(crate) struct ImageRemoval {
    pub(crate) images: Arc<dyn RepositoryImages>,
    pub(crate) svid: Option<Arc<Svid>>,
}

impl ImageRemovalOptions {
    /// What a purge removes images with, or `None` where the deployment runs no registry: neither
    /// this setting nor the token endpoint's are given. zot stores in the bucket `objects` names.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] where one of the two is given without the other, or cannot be used: a
    /// purge that skipped the images would leave them behind a freed name. So where zot's SPIFFE
    /// ID is given and the SVID's files are not, or cannot be used.
    pub(crate) fn configure(
        &self,
        tokens: &RegistryOptions,
        objects: &ObjectOptions,
        spiffe: &SpiffeOptions,
        connect: Duration,
        read: Duration,
    ) -> Result<Option<ImageRemoval>, RegistryError> {
        let (tokens, url) = match (tokens.configure()?, self.registry_url.as_deref()) {
            (None, None) => return Ok(None),
            (Some(_), None) => return Err(RegistryError::Removal),
            (_, Some("")) => return Err(RegistryError::Empty("CODEHUB_REGISTRY_URL")),
            (None, Some(_)) => return Err(RegistryError::Missing("CODEHUB_REGISTRY_ISSUER")),
            (Some(tokens), Some(url)) => (tokens, url),
        };
        let svid = self
            .registry_spiffe_id
            .as_ref()
            .map(|_| presented(spiffe))
            .transpose()?;
        let tls = svid
            .as_ref()
            .zip(self.registry_spiffe_id.as_ref())
            .map(|(svid, zot)| {
                spiffe_tls::client_config(svid, zot.as_str())
                    .map_err(|error| RegistryError::Spiffe(error.to_string()))
            })
            .transpose()?;
        let images = ZotImages::new(Settings {
            url,
            service: tokens.service,
            issuance: tokens.issuance,
            store: Store {
                endpoint: &objects.s3_endpoint,
                region: &objects.s3_region,
                bucket: &objects.s3_bucket,
                access_key: &objects.s3_access_key,
                secret_key: &objects.s3_secret_key,
            },
            connect,
            read,
            tls,
        })
        .map_err(RegistryError::Images)?;
        Ok(Some(ImageRemoval {
            images: Arc::new(images),
            svid,
        }))
    }
}

/// The SVID `spiffe`'s files hold.
fn presented(spiffe: &SpiffeOptions) -> Result<Arc<Svid>, RegistryError> {
    let SpiffeOptions {
        spiffe_certificate: Some(certificate),
        spiffe_key: Some(key),
        spiffe_bundle: Some(bundle),
    } = spiffe.clone()
    else {
        return Err(RegistryError::Spiffe(
            "it needs CODEHUB_SPIFFE_CERTIFICATE, CODEHUB_SPIFFE_KEY and CODEHUB_SPIFFE_BUNDLE"
                .to_owned(),
        ));
    };
    Svid::load(SvidFiles {
        certificate,
        key,
        bundle,
    })
    .map_err(|error| RegistryError::Spiffe(error.to_string()))
}

/// Why the token endpoint could not be configured.
#[derive(Debug)]
pub enum RegistryError {
    /// Some of the four settings are given and this one is not.
    Missing(&'static str),
    /// The process purges and the deployment runs a registry, whose URL is not given.
    Removal,
    /// The image removal setting cannot be used.
    Images(InvalidSettings),
    /// This setting is given and empty.
    Empty(&'static str),
    /// The key file could not be read.
    KeyFile(PathBuf, std::io::Error),
    /// The key file does not hold an ES256 private key.
    Key(PathBuf, InvalidKey),
    /// The SVID zot is called with cannot be used; carries why.
    Spiffe(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(setting) => write!(
                f,
                "the registry token endpoint needs all of CODEHUB_REGISTRY_ISSUER, \
                 CODEHUB_REGISTRY_SERVICE, CODEHUB_REGISTRY_KEY_FILE and CODEHUB_REGISTRY_KEY_ID \
                 or none, and {setting} is missing"
            ),
            Self::Removal => f.write_str(
                "the registry's token endpoint is configured, so purging a repository removes its \
                 images and needs CODEHUB_REGISTRY_URL, which is missing",
            ),
            Self::Images(error) => error.fmt(f),
            Self::Empty(setting) => write!(f, "{setting} is empty"),
            Self::KeyFile(path, error) => write!(
                f,
                "reading the key file {} named by CODEHUB_REGISTRY_KEY_FILE failed: {error}",
                path.display()
            ),
            Self::Key(path, error) => write!(f, "the key file {}: {error}", path.display()),
            Self::Spiffe(why) => write!(
                f,
                "the SVID that CODEHUB_REGISTRY_SPIFFE_ID calls zot with cannot be used: {why}"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// The token endpoint as configured: the registry it serves and what signs its tokens.
pub(crate) struct Configured {
    pub(crate) service: String,
    pub(crate) issuance: Arc<dyn RegistryTokenIssuance>,
}

impl RegistryOptions {
    /// The token endpoint, or `None` where none of the settings is given.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] where only some settings are given or the key cannot be read.
    pub(crate) fn configure(&self) -> Result<Option<Configured>, RegistryError> {
        let Self {
            registry_issuer,
            registry_service,
            registry_key_file,
            registry_key_id,
        } = self;
        if registry_issuer.is_none()
            && registry_service.is_none()
            && registry_key_file.is_none()
            && registry_key_id.is_none()
        {
            return Ok(None);
        }
        let text = |value: &Option<String>, setting: &'static str| match value.as_deref() {
            None => Err(RegistryError::Missing(setting)),
            Some("") => Err(RegistryError::Empty(setting)),
            Some(value) => Ok(value.to_owned()),
        };
        let issuer = text(registry_issuer, "CODEHUB_REGISTRY_ISSUER")?;
        let service = text(registry_service, "CODEHUB_REGISTRY_SERVICE")?;
        let key_id = text(registry_key_id, "CODEHUB_REGISTRY_KEY_ID")?;
        let path = registry_key_file
            .clone()
            .ok_or(RegistryError::Missing("CODEHUB_REGISTRY_KEY_FILE"))?;
        let pem =
            std::fs::read(&path).map_err(|error| RegistryError::KeyFile(path.clone(), error))?;
        let issuance = Es256RegistryTokenIssuance::new(&pem, key_id, issuer)
            .map_err(|error| RegistryError::Key(path, error))?;
        Ok(Some(Configured {
            service,
            issuance: Arc::new(issuance),
        }))
    }
}

#[cfg(test)]
mod tests {
    use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};

    use super::*;

    fn options(
        issuer: Option<&str>,
        service: Option<&str>,
        file: Option<&str>,
        key_id: Option<&str>,
    ) -> RegistryOptions {
        RegistryOptions {
            registry_issuer: issuer.map(str::to_owned),
            registry_service: service.map(str::to_owned),
            registry_key_file: file.map(PathBuf::from),
            registry_key_id: key_id.map(str::to_owned),
        }
    }

    #[test]
    fn is_off_where_no_setting_is_given_and_refuses_where_only_some_are() {
        assert!(
            options(None, None, None, None)
                .configure()
                .unwrap()
                .is_none()
        );
        for partial in [
            options(Some("i"), None, None, None),
            options(Some("i"), Some("s"), Some("/nowhere"), None),
            options(None, Some("s"), Some("/nowhere"), Some("k")),
        ] {
            assert!(matches!(
                partial.configure().err(),
                Some(RegistryError::Missing(_))
            ));
        }
    }

    #[test]
    fn refuses_an_empty_issuer_service_or_key_id_and_takes_it_filled() {
        let file = Some("Cargo.toml");
        for (empty, name) in [
            (options(Some(""), Some("s"), file, Some("k")), "ISSUER"),
            (options(Some("i"), Some(""), file, Some("k")), "SERVICE"),
            (options(Some("i"), Some("s"), file, Some("")), "KEY_ID"),
        ] {
            assert!(
                matches!(empty.configure().err(), Some(RegistryError::Empty(setting)) if setting.ends_with(name))
            );
        }
        // Control: filled, the same settings get as far as reading the key.
        let filled = options(Some("i"), Some("s"), file, Some("k"));
        assert!(matches!(
            filled.configure().err(),
            Some(RegistryError::Key(..))
        ));
    }

    #[test]
    fn a_purge_takes_the_registry_url_with_the_token_settings_and_never_one_alone() {
        let second = Duration::from_secs(1);
        let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let key = std::env::temp_dir().join(format!("codehub-registry-{}.pem", std::process::id()));
        std::fs::write(&key, pair.serialize_pem()).unwrap();
        let on = options(Some("i"), Some("s"), key.to_str(), Some("k"));
        let off = options(None, None, None, None);
        let url = |url: &str| ImageRemovalOptions {
            registry_url: Some(url.to_owned()),
            registry_spiffe_id: None,
        };
        let (none, some) = (
            ImageRemovalOptions::default(),
            url("http://registry.example"),
        );
        let objects = ObjectOptions {
            s3_endpoint: "http://objects.example".to_owned(),
            s3_region: "us-east-1".to_owned(),
            s3_bucket: "codehub".to_owned(),
            s3_access_key: "access".to_owned(),
            s3_secret_key: "secret".to_owned(),
            max_object_size: 1,
            max_file_size: 1,
            grant_expiry_seconds: 1,
        };
        let configure = |removal: &ImageRemovalOptions, tokens: &RegistryOptions| {
            removal
                .configure(tokens, &objects, &SpiffeOptions::default(), second, second)
                .map(|removal| removal.map(|removal| removal.svid.is_none()))
        };

        let (both, neither) = (configure(&some, &on), configure(&none, &off));
        let (tokens_alone, url_alone) = (configure(&none, &on), configure(&some, &off));
        let empty = configure(&url(""), &on);
        std::fs::remove_file(&key).unwrap();

        // Without zot's SPIFFE ID, no SVID is presented.
        assert_eq!(both.unwrap(), Some(true));
        assert!(neither.unwrap().is_none());
        assert!(matches!(tokens_alone.err(), Some(RegistryError::Removal)));
        assert!(matches!(url_alone.err(), Some(RegistryError::Missing(_))));
        assert!(matches!(empty.err(), Some(RegistryError::Empty(_))));
    }

    #[test]
    fn calls_zot_over_mtls_with_the_svid_where_its_spiffe_id_is_given() {
        let second = Duration::from_secs(1);
        let dir =
            std::env::temp_dir().join(format!("codehub-registry-mtls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let key = dir.join("signing.pem");
        std::fs::write(&key, pair.serialize_pem()).unwrap();
        let tokens = options(Some("i"), Some("s"), key.to_str(), Some("k"));
        let authority = test_support::tls::Authority::new("example.org");
        let svid = authority.svid(&["spiffe://example.org/codehub"]);
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            Some(path)
        };
        let spiffe = SpiffeOptions {
            spiffe_certificate: file("svid.pem", &svid.certificate),
            spiffe_key: file("key.pem", &svid.key),
            spiffe_bundle: file("bundle.pem", &authority.pem()),
        };
        let objects = ObjectOptions {
            s3_endpoint: "http://objects.example".to_owned(),
            s3_region: "us-east-1".to_owned(),
            s3_bucket: "codehub".to_owned(),
            s3_access_key: "access".to_owned(),
            s3_secret_key: "secret".to_owned(),
            max_object_size: 1,
            max_file_size: 1,
            grant_expiry_seconds: 1,
        };
        let removal = |url: &str| ImageRemovalOptions {
            registry_url: Some(url.to_owned()),
            registry_spiffe_id: Some("spiffe://example.org/zot".parse().unwrap()),
        };
        let configure = |url: &str, spiffe: &SpiffeOptions| {
            removal(url).configure(&tokens, &objects, spiffe, second, second)
        };

        let presenting = configure("https://registry.example", &spiffe)
            .unwrap()
            .unwrap();
        assert_eq!(
            presenting.svid.map(|svid| svid.id()).as_deref(),
            Some("spiffe://example.org/codehub")
        );
        // Over plain HTTP the SVID would be presented to no one and zot's checked by no one.
        assert!(matches!(
            configure("http://registry.example", &spiffe).err(),
            Some(RegistryError::Images(_))
        ));
        // Without the SVID's files, or with files that hold none, the purge does not start.
        assert!(matches!(
            configure("https://registry.example", &SpiffeOptions::default()).err(),
            Some(RegistryError::Spiffe(_))
        ));
        let unusable = SpiffeOptions {
            spiffe_certificate: Some(key.clone()),
            ..spiffe.clone()
        };
        assert!(matches!(
            configure("https://registry.example", &unusable).err(),
            Some(RegistryError::Spiffe(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_the_key_file_it_cannot_read_and_the_one_that_is_no_key() {
        let missing = options(Some("i"), Some("s"), Some("/nowhere/key.pem"), Some("k"));
        assert!(matches!(
            missing.configure().err(),
            Some(RegistryError::KeyFile(..))
        ));
        let not_a_key = options(Some("i"), Some("s"), Some("Cargo.toml"), Some("k"));
        assert!(matches!(
            not_a_key.configure().err(),
            Some(RegistryError::Key(..))
        ));
    }
}
