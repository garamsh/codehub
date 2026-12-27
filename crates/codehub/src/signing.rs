//! Where a key is held, in a file or in OpenBao Transit, for every part of the server that
//! signs or seals with one (ADR 0068).

use std::path::PathBuf;

use clap::{Args, ValueEnum};
use jwt_signer::TransitSettings;
use oauth_client::PinnedCa;

use crate::Error;
use crate::settings::require;

/// Where a key that signs is held (ADR 0068).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum SignerKind {
    /// A PEM PKCS#8 key in a file.
    File,
    /// A key in OpenBao Transit, which never leaves it.
    Transit,
}

/// The ServiceAccount token a pod's Kubernetes mounts by default.
pub(crate) const SERVICE_ACCOUNT_TOKEN: &str =
    "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// Where OpenBao Transit is and how codehub logs in to it, shared by every key held there
/// (ADR 0068); read only where a key's signer is `transit`.
#[derive(Args, Debug)]
pub struct TransitOptions {
    /// OpenBao's base URL, such as `https://openbao.openbao:8200`.
    #[arg(long, env = "CODEHUB_TRANSIT_ADDR")]
    pub transit_addr: Option<String>,
    /// The path the Transit secrets engine is mounted at.
    #[arg(long, env = "CODEHUB_TRANSIT_MOUNT", default_value = "transit")]
    pub transit_mount: String,
    /// The path OpenBao's Kubernetes auth method is mounted at.
    #[arg(long, env = "CODEHUB_TRANSIT_AUTH_PATH", default_value = "kubernetes")]
    pub transit_auth_path: String,
    /// The Kubernetes auth role codehub logs in as.
    #[arg(long, env = "CODEHUB_TRANSIT_ROLE")]
    pub transit_role: Option<String>,
    /// The pod's ServiceAccount token, which codehub logs in with; read again at each login.
    #[arg(long, env = "CODEHUB_TRANSIT_TOKEN_FILE", default_value = SERVICE_ACCOUNT_TOKEN)]
    pub transit_token_file: PathBuf,
    /// The path of a PEM file of one or several certificates; where given, OpenBao's certificate
    /// must chain to one of them and the system roots are not trusted for it (ADR 0059).
    #[arg(long, env = "CODEHUB_TRANSIT_CA_FILE")]
    pub transit_ca_file: Option<PathBuf>,
}

/// The signer selected for a key, with what it needs.
pub(crate) enum SignerMode {
    /// A PEM key, read from its file, named by `kid` where given and else by its thumbprint.
    File { pem: Vec<u8>, kid: Option<String> },
    /// A key in OpenBao Transit.
    Transit {
        settings: TransitSettings,
        /// The only authorities OpenBao is trusted through, none for the system roots.
        ca: Option<PinnedCa>,
        key: String,
    },
}

/// The Transit signer of `key`, with the settings every Transit key shares.
pub(crate) fn select_transit(transit: &TransitOptions, key: &str) -> Result<SignerMode, Error> {
    let (settings, ca) = transit_session(transit)?;
    Ok(SignerMode::Transit {
        settings,
        ca,
        key: key.to_owned(),
    })
}

/// The settings every Transit key shares, and the authorities OpenBao is trusted through.
pub(crate) fn transit_session(
    transit: &TransitOptions,
) -> Result<(TransitSettings, Option<PinnedCa>), Error> {
    let settings = TransitSettings {
        address: require(
            &transit.transit_addr,
            "--transit-addr (CODEHUB_TRANSIT_ADDR)",
        )?
        .to_owned(),
        mount: transit.transit_mount.clone(),
        auth_path: transit.transit_auth_path.clone(),
        role: require(
            &transit.transit_role,
            "--transit-role (CODEHUB_TRANSIT_ROLE)",
        )?
        .to_owned(),
        token_file: transit.transit_token_file.clone(),
    };
    let ca = read_ca(transit.transit_ca_file.as_ref(), "CODEHUB_TRANSIT_CA_FILE")?;
    Ok((settings, ca))
}

/// The authorities in the PEM file a CA setting names, none where it is unset.
pub(crate) fn read_ca(
    path: Option<&PathBuf>,
    setting: &'static str,
) -> Result<Option<PinnedCa>, Error> {
    let Some(path) = path else {
        return Ok(None);
    };
    let refused = |reason: String| Error::CaFile {
        setting,
        path: path.clone(),
        reason,
    };
    let pem = std::fs::read(path).map_err(|error| refused(error.to_string()))?;
    PinnedCa::from_pem(&pem)
        .map(Some)
        .map_err(|error| refused(error.to_string()))
}
