//! The settings of the image registry: its token endpoint (ADR 0053) and the signer they build,
//! and the zot a purge removes images from (ADR 0097).

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adapter_distribution_token::Es256RegistryTokenIssuance;
use adapter_zot::{InvalidSettings, Settings, Store, ZotImages};
use app::domain::organisation::spiffe::SpiffeId;
use app::port::driven::registry::registry_token_issuance::RegistryTokenIssuance;
use app::port::driven::registry::repository_images::RepositoryImages;
use clap::Args;
use jwt_signer::{Algorithm, FileSigner, Signer};
use spiffe_tls::{Svid, SvidFiles};

use crate::mtls::SpiffeOptions;
use crate::redact::redact_url;
use crate::signing::{SignerKind, SignerMode, TransitOptions, select_transit};
use crate::store::ObjectOptions;

/// The Transit key that signs the tokens where none is named.
const TRANSIT_KEY: &str = "codehub-registry";

/// The settings of the token endpoint. It is on where its issuer, its service, the key file or
/// key id of the `file` signer, or the `transit` signer is given, and answers 404 where none is;
/// a signer's setting missing is a mistake and stops the server.
#[derive(Args, Clone, Debug)]
pub struct RegistryOptions {
    /// The `iss` of the tokens, which the registry's `auth.token.issuer` names.
    #[arg(long, env = "CODEHUB_REGISTRY_ISSUER")]
    pub registry_issuer: Option<String>,
    /// The `aud` of the tokens, the registry's `auth.token.service`; a request for another
    /// service is refused.
    #[arg(long, env = "CODEHUB_REGISTRY_SERVICE")]
    pub registry_service: Option<String>,
    /// Where the key that signs the tokens is held: a file (`file`) or OpenBao Transit
    /// (`transit`), whose key must be P-256, since a registry token is ES256 (ADR 0068).
    #[arg(long, env = "CODEHUB_REGISTRY_SIGNER", value_enum, default_value_t = SignerKind::File)]
    pub registry_signer: SignerKind,
    /// The file holding the PEM PKCS#8 ES256 (P-256) private key the tokens are signed with;
    /// required with `--registry-signer file`, refused with `transit`.
    #[arg(long, env = "CODEHUB_REGISTRY_KEY_FILE")]
    pub registry_key_file: Option<PathBuf>,
    /// The `kid` of the key file, which the registry's JWKS names it by; required with
    /// `--registry-signer file`, refused with `transit`, which names its keys by thumbprint.
    #[arg(long, env = "CODEHUB_REGISTRY_KEY_ID")]
    pub registry_key_id: Option<String>,
    /// The name of the Transit key that signs the tokens, with the Transit settings every key
    /// shares; read with `--registry-signer transit`.
    #[arg(long, env = "CODEHUB_REGISTRY_TRANSIT_KEY", default_value = TRANSIT_KEY)]
    pub registry_transit_key: String,
}

impl Default for RegistryOptions {
    fn default() -> Self {
        Self {
            registry_issuer: None,
            registry_service: None,
            registry_signer: SignerKind::File,
            registry_key_file: None,
            registry_key_id: None,
            registry_transit_key: TRANSIT_KEY.to_owned(),
        }
    }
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
        signing: Signing<'_>,
        objects: &ObjectOptions,
        spiffe: &SpiffeOptions,
        connect: Duration,
        read: Duration,
    ) -> Result<Option<ImageRemoval>, RegistryError> {
        let (tokens, url) = match (tokens.configure(signing)?, self.registry_url.as_deref()) {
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
    /// The token endpoint is on and this setting, which its signer needs, is not given.
    Missing(&'static str),
    /// This setting goes with the other signer; carries which.
    Incompatible(&'static str),
    /// The process purges and the deployment runs a registry, whose URL is not given.
    Removal,
    /// The image removal setting cannot be used.
    Images(InvalidSettings),
    /// This setting is given and empty.
    Empty(&'static str),
    /// The key file could not be read.
    KeyFile(PathBuf, std::io::Error),
    /// The key file does not hold an ES256 private key; carries why, naming no secret.
    Key(PathBuf, String),
    /// The Transit signer cannot be built; carries why, naming no secret.
    Signer(String),
    /// The SVID zot is called with cannot be used; carries why.
    Spiffe(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(setting) => write!(
                f,
                "the registry token endpoint needs CODEHUB_REGISTRY_ISSUER and \
                 CODEHUB_REGISTRY_SERVICE, and with CODEHUB_REGISTRY_SIGNER=file \
                 CODEHUB_REGISTRY_KEY_FILE and CODEHUB_REGISTRY_KEY_ID, or none of them, and \
                 {setting} is missing"
            ),
            Self::Incompatible(why) => f.write_str(why),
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
            Self::Key(path, why) => write!(f, "the key file {}: {why}", path.display()),
            Self::Signer(why) => write!(
                f,
                "the registry's Transit signer (CODEHUB_REGISTRY_SIGNER=transit) cannot be built: \
                 {why}"
            ),
            Self::Spiffe(why) => write!(
                f,
                "the SVID that CODEHUB_REGISTRY_SPIFFE_ID calls zot with cannot be used: {why}"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// The token endpoint as configured: the registry it serves, what signs its tokens, and the
/// signer whose keys the registry verifies them with.
pub(crate) struct Configured {
    pub(crate) service: String,
    pub(crate) issuance: Arc<dyn RegistryTokenIssuance>,
    pub(crate) signer: Arc<dyn Signer>,
}

/// What a Transit signer of the tokens is built with: the settings every Transit key shares, and
/// how long a call to OpenBao may take.
#[derive(Clone, Copy)]
pub(crate) struct Signing<'a> {
    pub(crate) transit: &'a TransitOptions,
    pub(crate) timeout: Duration,
}

impl RegistryOptions {
    /// The token endpoint, or `None` where none of the settings is given. The `transit` signer
    /// counts as given, since only a token endpoint reads it: alone, it names the setting missing
    /// rather than leave the endpoint off in silence.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] where a setting its signer needs is missing, one of the other signer is
    /// given, or the key cannot be read.
    pub(crate) fn configure(
        &self,
        signing: Signing<'_>,
    ) -> Result<Option<Configured>, RegistryError> {
        let Self {
            registry_issuer,
            registry_service,
            registry_signer,
            registry_key_file,
            registry_key_id,
            registry_transit_key,
        } = self;
        if registry_issuer.is_none()
            && registry_service.is_none()
            && registry_key_file.is_none()
            && registry_key_id.is_none()
            && *registry_signer == SignerKind::File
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
        let signer: Arc<dyn Signer> = match registry_signer {
            SignerKind::File => {
                let key_id = text(registry_key_id, "CODEHUB_REGISTRY_KEY_ID")?;
                let path = registry_key_file
                    .clone()
                    .ok_or(RegistryError::Missing("CODEHUB_REGISTRY_KEY_FILE"))?;
                let pem = std::fs::read(&path)
                    .map_err(|error| RegistryError::KeyFile(path.clone(), error))?;
                let signer = FileSigner::new(&pem, Some(&key_id))
                    .map_err(|error| RegistryError::Key(path.clone(), error.to_string()))?;
                // A key file is read now, so a key that cannot sign ES256 stops the server.
                if signer.algorithm() != Algorithm::Es256 {
                    return Err(RegistryError::Key(
                        path,
                        "the key is not a P-256 key, and a registry token is ES256".to_owned(),
                    ));
                }
                Arc::new(signer)
            }
            SignerKind::Transit => {
                // A Transit key is named by its thumbprint alone, and no file holds it (ADR 0068).
                if registry_key_file.is_some() {
                    return Err(RegistryError::Incompatible(
                        "CODEHUB_REGISTRY_KEY_FILE goes with CODEHUB_REGISTRY_SIGNER=file, not \
                         transit",
                    ));
                }
                if registry_key_id.is_some() {
                    return Err(RegistryError::Incompatible(
                        "CODEHUB_REGISTRY_KEY_ID names a key file; CODEHUB_REGISTRY_SIGNER=transit \
                         names its keys by thumbprint",
                    ));
                }
                if registry_transit_key.is_empty() {
                    return Err(RegistryError::Empty("CODEHUB_REGISTRY_TRANSIT_KEY"));
                }
                let mode: SignerMode = select_transit(signing.transit, registry_transit_key)
                    .map_err(|error| RegistryError::Signer(error.to_string()))?;
                crate::signer_of(mode, signing.timeout)
                    .map_err(|error| RegistryError::Signer(error.to_string()))?
            }
        };
        let issuance = Es256RegistryTokenIssuance::new(Arc::clone(&signer), issuer);
        Ok(Some(Configured {
            service,
            issuance: Arc::new(issuance),
            signer,
        }))
    }
}

#[cfg(test)]
mod tests {
    use crate::settings::Cli;
    use crate::test_settings::command_line;

    use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384};

    use super::*;

    /// The Transit settings every key shares, OpenBao at `addr` and the role `role`.
    fn transit(addr: Option<&str>, role: Option<&str>) -> TransitOptions {
        TransitOptions {
            transit_addr: addr.map(str::to_owned),
            transit_mount: "transit".to_owned(),
            transit_auth_path: "kubernetes".to_owned(),
            transit_role: role.map(str::to_owned),
            transit_token_file: PathBuf::from("/nowhere/token"),
            transit_ca_file: None,
        }
    }

    /// What a Transit signer is built with, with no OpenBao reachable.
    fn signing(transit: &TransitOptions) -> Signing<'_> {
        Signing {
            transit,
            timeout: Duration::from_secs(1),
        }
    }

    /// The token endpoint of `options`, with OpenBao's address and role given.
    fn configure(options: &RegistryOptions) -> Result<Option<Configured>, RegistryError> {
        options.configure(signing(&transit(
            Some("http://openbao.invalid:8200"),
            Some("codehub-transit"),
        )))
    }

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
            ..RegistryOptions::default()
        }
    }

    #[test]
    fn is_off_where_no_setting_is_given_and_refuses_where_only_some_are() {
        assert!(
            configure(&options(None, None, None, None))
                .unwrap()
                .is_none()
        );
        for partial in [
            options(Some("i"), None, None, None),
            options(Some("i"), Some("s"), Some("/nowhere"), None),
            options(None, Some("s"), Some("/nowhere"), Some("k")),
        ] {
            assert!(matches!(
                configure(&partial).err(),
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
                matches!(configure(&empty).err(), Some(RegistryError::Empty(setting)) if setting.ends_with(name))
            );
        }
        // Control: filled, the same settings get as far as reading the key.
        let filled = options(Some("i"), Some("s"), file, Some("k"));
        assert!(matches!(
            configure(&filled).err(),
            Some(RegistryError::Key(..))
        ));
    }

    #[test]
    fn a_purge_takes_the_registry_url_with_the_token_settings_and_never_one_alone() {
        let second = Duration::from_secs(1);
        // The key file signs, so the Transit settings are not read.
        let unused = transit(None, None);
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
                .configure(
                    tokens,
                    signing(&unused),
                    &objects,
                    &SpiffeOptions::default(),
                    second,
                    second,
                )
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
        // The key file signs, so the Transit settings are not read.
        let unused = transit(None, None);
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
            removal(url).configure(&tokens, signing(&unused), &objects, spiffe, second, second)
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

    /// `options` with the Transit signer.
    fn in_transit(mut options: RegistryOptions) -> RegistryOptions {
        options.registry_signer = SignerKind::Transit;
        options
    }

    #[test]
    fn signs_through_transit_with_the_issuer_and_the_service_and_no_key_file() {
        let configured = configure(&in_transit(options(Some("i"), Some("s"), None, None)))
            .unwrap()
            .unwrap();
        assert_eq!(configured.service, "s");

        // A key file or its id goes with the file signer, and the Transit key needs a name.
        for (refused, setting) in [
            (
                options(Some("i"), Some("s"), Some("Cargo.toml"), None),
                "CODEHUB_REGISTRY_KEY_FILE",
            ),
            (
                options(Some("i"), Some("s"), None, Some("k")),
                "CODEHUB_REGISTRY_KEY_ID",
            ),
        ] {
            assert!(
                matches!(configure(&in_transit(refused)).err(), Some(RegistryError::Incompatible(why)) if why.starts_with(setting)),
                "{setting}"
            );
        }
        let mut unnamed = in_transit(options(Some("i"), Some("s"), None, None));
        unnamed.registry_transit_key = String::new();
        assert!(matches!(
            configure(&unnamed).err(),
            Some(RegistryError::Empty("CODEHUB_REGISTRY_TRANSIT_KEY"))
        ));
        // Where OpenBao is not given, the error names the setting.
        let error = in_transit(options(Some("i"), Some("s"), None, None))
            .configure(signing(&transit(None, Some("codehub-transit"))))
            .err()
            .unwrap();
        assert!(
            matches!(&error, RegistryError::Signer(_))
                && error.to_string().contains("CODEHUB_TRANSIT_ADDR"),
            "{error}"
        );
    }

    #[test]
    fn refuses_the_transit_signer_without_the_issuer_or_the_service_and_names_it() {
        for (refused, setting) in [
            (options(None, None, None, None), "CODEHUB_REGISTRY_ISSUER"),
            (
                options(Some("i"), None, None, None),
                "CODEHUB_REGISTRY_SERVICE",
            ),
        ] {
            let error = configure(&in_transit(refused)).err().unwrap();
            assert!(
                matches!(error, RegistryError::Missing(missing) if missing == setting)
                    && error
                        .to_string()
                        .ends_with(&format!("{setting} is missing")),
                "{error}"
            );
        }
    }

    #[test]
    fn refuses_at_start_a_key_file_that_cannot_sign_es256() {
        use aws_lc_rs::encoding::AsDer as _;
        use aws_lc_rs::rsa::KeySize;
        use aws_lc_rs::signature::RsaKeyPair;
        use base64::Engine as _;

        let dir = std::env::temp_dir().join(format!("codehub-registry-rsa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rsa = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let body = base64::engine::general_purpose::STANDARD.encode(rsa.as_der().unwrap().as_ref());
        let rsa_file = dir.join("rsa.pem");
        std::fs::write(
            &rsa_file,
            format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n"),
        )
        .unwrap();
        let p384_file = dir.join("p384.pem");
        let p384 = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
        std::fs::write(&p384_file, p384.serialize_pem()).unwrap();
        let p256_file = dir.join("p256.pem");
        let p256 = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        std::fs::write(&p256_file, p256.serialize_pem()).unwrap();
        let with =
            |file: &PathBuf| configure(&options(Some("i"), Some("s"), file.to_str(), Some("k")));

        let (rsa, p384, p256) = (with(&rsa_file), with(&p384_file), with(&p256_file));
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(matches!(rsa.err(), Some(RegistryError::Key(_, why)) if why.contains("P-256")));
        assert!(matches!(p384.err(), Some(RegistryError::Key(..))));
        // The control: a P-256 key signs.
        assert!(p256.unwrap().is_some());
    }

    #[test]
    fn names_the_key_file_it_cannot_read_and_the_one_that_is_no_key() {
        let missing = options(Some("i"), Some("s"), Some("/nowhere/key.pem"), Some("k"));
        assert!(matches!(
            configure(&missing).err(),
            Some(RegistryError::KeyFile(..))
        ));
        let not_a_key = options(Some("i"), Some("s"), Some("Cargo.toml"), Some("k"));
        assert!(matches!(
            configure(&not_a_key).err(),
            Some(RegistryError::Key(..))
        ));
    }

    #[test]
    fn takes_zots_spiffe_id_only_beside_the_registry_url_and_the_svids_files() {
        let worker = |id: &str, extra: &[&str]| {
            let id = format!("--registry-spiffe-id={id}");
            let mut words = vec![
                "worker",
                "--postgres-url=postgres://db.example/codehub",
                "--s3-endpoint=http://objects.example:9000",
                "--s3-region=eu-test-1",
                "--s3-bucket=bucket",
                "--s3-access-key=access",
                "--s3-secret-key=secret",
                &id,
            ];
            words.extend(extra);
            Cli::try_from_args(command_line(&words)).is_ok()
        };
        let zot = "spiffe://example.org/zot";
        let url = "--registry-url=https://zot.example";
        let all = [
            url,
            "--spiffe-certificate=/svid.pem",
            "--spiffe-key=/key.pem",
            "--spiffe-bundle=/bundle.pem",
        ];
        assert!(!worker(zot, &all[1..]));
        assert!(!worker(zot, &all[..1]));
        assert!(!worker(zot, &all[..2]));
        assert!(!worker("https://zot.example", &all));
        // The control: all of them, with a SPIFFE ID.
        assert!(worker(zot, &all));
    }
}
