//! The settings of identity and authorisation: how a caller is verified, who decides what it
//! may do, and the client of the decision point.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use app::port::driven::organisation::authorisation_decision::{MAX_OUTSIDE_LIMIT, OUTSIDE_LIMIT};
use clap::{Args, ValueEnum};
use oauth_client::PinnedCa;

use crate::Error;
use crate::organisation::{DirectoryChangesMode, select_garam_url};
use crate::redact::REDACTED;
use crate::settings::{Serving, require};
use crate::signing::{SignerKind, SignerMode, TransitOptions, read_ca, select_transit};

/// The default of `--authzen-client-id` in the `grn` profile: codehub's installation in an
/// organisation, the principal garam knows it by (ADR 0070).
const GARAM_CLIENT_ID_TEMPLATE: &str = "grn:{organisation}/iam/installation/codehub";

/// How the server verifies the token a caller presents.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Identity {
    /// An OpenID Connect JWT, verified offline against the issuer's keys.
    Oidc,
    /// RFC 7662 introspection, asking the issuer on every request.
    Introspection,
}

/// Who decides what a caller may do, and so who administers members.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Authorisation {
    /// Grants kept and evaluated in PostgreSQL; codehub administers members.
    Postgres,
    /// An AuthZEN 1.0 decision point; members are administered outside codehub (ADR 0030).
    Authzen,
}

/// What the AuthZEN adapter sends: the names of its decision point (ADR 0043).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum AuthzenProfile {
    /// codehub's own names for subjects, actions and resources.
    Plain,
    /// garam's names: GRNs for subjects and resources, `codehub:` actions.
    Grn,
}

/// How the AuthZEN adapter authenticates to the token endpoint (ADR 0042): by a signed assertion
/// alone, since codehub keeps no shared secret for it (ADR 0124).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum AuthzenClientAuthentication {
    /// A signed assertion (`private_key_jwt`), one client and token per organisation.
    PrivateKeyJwt,
}

/// How callers are verified.
#[derive(Args)]
pub struct IdentityOptions {
    /// How callers are verified: an OIDC JWT offline, or RFC 7662 introspection.
    #[arg(long, env = "CODEHUB_IDENTITY", value_enum, default_value_t = Identity::Oidc)]
    pub identity: Identity,
    /// The issuer of the tokens the server accepts; required with `--identity oidc`.
    #[arg(long, env = "CODEHUB_OIDC_ISSUER")]
    pub oidc_issuer: Option<String>,
    /// The audience the accepted tokens are issued for; required with `--identity oidc`.
    #[arg(long, env = "CODEHUB_OIDC_AUDIENCE")]
    pub oidc_audience: Option<String>,
    /// The shortest time between two fetches of the issuer's key set, in seconds.
    #[arg(long, env = "CODEHUB_JWKS_MIN_REFETCH_SECONDS", default_value_t = 60)]
    pub jwks_min_refetch_seconds: u64,
    /// The introspection endpoint of the issuer; required with `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_ENDPOINT")]
    pub introspection_endpoint: Option<String>,
    /// The client id the server authenticates to the introspection endpoint with; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_CLIENT_ID")]
    pub introspection_client_id: Option<String>,
    /// The client secret the server authenticates to the introspection endpoint with; required
    /// with `--identity introspection`.
    #[arg(
        long,
        env = "CODEHUB_INTROSPECTION_CLIENT_SECRET",
        hide_env_values = true
    )]
    pub introspection_client_secret: Option<String>,
    /// The issuer named where an introspection response has no `iss`; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_ISSUER")]
    pub introspection_issuer: Option<String>,
    /// The audience the accepted tokens are issued for; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_AUDIENCE")]
    pub introspection_audience: Option<String>,
}

/// Who decides what a caller may do.
#[derive(Args, Debug)]
pub struct AuthorisationOptions {
    /// How callers are authorised: grants in PostgreSQL, or an AuthZEN decision point in the
    /// external administration mode.
    #[arg(long, env = "CODEHUB_AUTHORISATION", value_enum, default_value_t = Authorisation::Postgres)]
    pub authorisation: Authorisation,
    /// The base URL of the AuthZEN decision point; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_URL")]
    pub authzen_url: Option<String>,
    /// Sends one AuthZEN Access Evaluations request for many resources where the decision point
    /// advertises it, instead of one evaluation per resource. Turn it on only where the decision
    /// point decides each evaluation by its own resource properties (ADR 0041).
    #[arg(long, env = "CODEHUB_AUTHZEN_EVALUATIONS")]
    pub authzen_evaluations: bool,
    /// How long, in seconds, the decision point's answer is used for a landing, from when it was
    /// asked; 1 to 300 (ADR 0117). A permission taken away there works that much longer. A landing
    /// whose paths are not all answered within it is answered `busy`.
    #[arg(
        long,
        env = "CODEHUB_AUTHZEN_ANSWER_LIMIT_SECONDS",
        default_value_t = OUTSIDE_LIMIT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=MAX_OUTSIDE_LIMIT.as_secs())
    )]
    pub authzen_answer_limit_seconds: u64,
}

impl AuthorisationOptions {
    /// How long an answer of the decision point is used for a landing.
    pub(crate) const fn answer_limit(&self) -> Duration {
        Duration::from_secs(self.authzen_answer_limit_seconds)
    }
}

/// The client that gets the AuthZEN decision point's token, which delivering changes to garam
/// shares (ADR 0043).
#[derive(Args)]
pub struct AuthzenClientOptions {
    /// The token endpoint the decision point's bearer token is obtained from by a signed
    /// assertion; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_TOKEN_ENDPOINT")]
    pub authzen_token_endpoint: Option<String>,
    /// The client id used at that token endpoint; required with `--authorisation authzen`, except
    /// under `--authzen-profile grn`, where it defaults to
    /// `grn:{organisation}/iam/installation/codehub`. It is a template holding `{organisation}`,
    /// one client per organisation.
    #[arg(long, env = "CODEHUB_AUTHZEN_CLIENT_ID")]
    pub authzen_client_id: Option<String>,
    /// The names the AuthZEN adapter sends: codehub's own (`plain`) or garam's (`grn`, which needs
    /// `--authorisation authzen`).
    #[arg(long, env = "CODEHUB_AUTHZEN_PROFILE", value_enum, default_value_t = AuthzenProfile::Plain)]
    pub authzen_profile: AuthzenProfile,
    /// How the adapter authenticates to the token endpoint: by a signed assertion of one client
    /// per organisation (`private-key-jwt`), the only way it has.
    #[arg(long, env = "CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION", value_enum, default_value_t = AuthzenClientAuthentication::PrivateKeyJwt)]
    pub authzen_client_authentication: AuthzenClientAuthentication,
    /// Where the key that signs the assertions is held: a file (`file`) or OpenBao Transit
    /// (`transit`).
    #[arg(long, env = "CODEHUB_AUTHZEN_SIGNER", value_enum, default_value_t = SignerKind::File)]
    pub authzen_signer: SignerKind,
    /// The path of the PEM PKCS#8 private key that signs the assertions; required with
    /// `--authzen-signer file`. The key is
    /// read from the file, never from a setting's value.
    #[arg(long, env = "CODEHUB_AUTHZEN_KEY_FILE")]
    pub authzen_key_file: Option<PathBuf>,
    /// The name of the Transit key that signs the assertions; required with
    /// `--authzen-signer transit`.
    #[arg(long, env = "CODEHUB_AUTHZEN_TRANSIT_KEY")]
    pub authzen_transit_key: Option<String>,
    /// The path of a PEM file of one or several certificates; where given, the token endpoint's
    /// certificate must chain to one of them and the system roots are not trusted for it (ADR
    /// 0059). Read at start; a rotated file needs a restart.
    #[arg(long, env = "CODEHUB_AUTHZEN_TOKEN_CA_FILE")]
    pub authzen_token_ca_file: Option<PathBuf>,
    /// The path of a PEM file of one or several certificates; where given, the decision point's
    /// and garam's policy service's certificate must chain to one of them and the system roots
    /// are not trusted for them (ADR 0059). Read at start; a rotated file needs a restart.
    #[arg(long, env = "CODEHUB_AUTHZEN_CA_FILE")]
    pub authzen_ca_file: Option<PathBuf>,
    /// The `kid` of the key file, where a name other than its RFC 7638 thumbprint is already
    /// registered; optional, and refused with `--authzen-signer transit`.
    #[arg(long, env = "CODEHUB_AUTHZEN_KEY_ID")]
    pub authzen_key_id: Option<String>,
    /// The issuer identifier of the token endpoint's authorization server, the assertions'
    /// audience; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_ISSUER")]
    pub authzen_issuer: Option<String>,
    /// Sent as the token request's `audience` parameter where given.
    #[arg(long, env = "CODEHUB_AUTHZEN_AUDIENCE")]
    pub authzen_audience: Option<String>,
    /// OpenBao Transit, where `--authzen-signer transit`.
    #[command(flatten)]
    pub transit: TransitOptions,
}

impl fmt::Debug for IdentityOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            identity,
            oidc_issuer,
            oidc_audience,
            jwks_min_refetch_seconds,
            introspection_endpoint,
            introspection_client_id,
            introspection_client_secret,
            introspection_issuer,
            introspection_audience,
        } = self;
        f.debug_struct("IdentityOptions")
            .field("identity", identity)
            .field("oidc_issuer", oidc_issuer)
            .field("oidc_audience", oidc_audience)
            .field("jwks_min_refetch_seconds", jwks_min_refetch_seconds)
            .field("introspection_endpoint", introspection_endpoint)
            .field("introspection_client_id", introspection_client_id)
            .field(
                "introspection_client_secret",
                &introspection_client_secret.as_ref().map(|_| REDACTED),
            )
            .field("introspection_issuer", introspection_issuer)
            .field("introspection_audience", introspection_audience)
            .finish()
    }
}

impl fmt::Debug for AuthzenClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            authzen_token_endpoint,
            authzen_client_id,
            authzen_profile,
            authzen_client_authentication,
            authzen_signer,
            authzen_key_file,
            authzen_transit_key,
            authzen_token_ca_file,
            authzen_ca_file,
            authzen_key_id,
            authzen_issuer,
            authzen_audience,
            transit,
        } = self;
        f.debug_struct("AuthzenClientOptions")
            .field("authzen_token_endpoint", authzen_token_endpoint)
            .field("authzen_client_id", authzen_client_id)
            .field("authzen_profile", authzen_profile)
            .field(
                "authzen_client_authentication",
                authzen_client_authentication,
            )
            .field("authzen_signer", authzen_signer)
            .field("authzen_key_file", authzen_key_file)
            .field("authzen_transit_key", authzen_transit_key)
            .field("authzen_token_ca_file", authzen_token_ca_file)
            .field("authzen_ca_file", authzen_ca_file)
            .field("authzen_key_id", authzen_key_id)
            .field("authzen_issuer", authzen_issuer)
            .field("authzen_audience", authzen_audience)
            .field("transit", transit)
            .finish()
    }
}

/// The identity verification selected, with the settings it needs.
pub(crate) enum IdentityMode<'a> {
    /// An OpenID Connect JWT, verified offline.
    Oidc { issuer: &'a str, audience: &'a str },
    /// RFC 7662 introspection.
    Introspection {
        endpoint: &'a str,
        client_id: &'a str,
        client_secret: &'a str,
        issuer: &'a str,
        audience: &'a str,
    },
}

/// The authorisation decision selected, with the settings it needs.
pub(crate) enum AuthorisationMode<'a> {
    /// Grants kept in PostgreSQL; repository changes go nowhere.
    Postgres,
    /// An AuthZEN decision point.
    Authzen(Box<AuthzenMode<'a>>),
}

/// The AuthZEN decision point and the changes that share its token client.
pub(crate) struct AuthzenMode<'a> {
    pub(crate) url: &'a str,
    pub(crate) token_endpoint: &'a str,
    /// How the token client authenticates, the key file already read.
    pub(crate) authentication: ClientAuthentication,
    /// The only authorities the token endpoint is trusted through, none for the system roots.
    pub(crate) token_ca: Option<PinnedCa>,
    /// The only authorities the decision point and garam's policy service are trusted through,
    /// none for the system roots.
    pub(crate) policy_ca: Option<PinnedCa>,
    pub(crate) profile: AuthzenProfile,
    /// The base URL of garam's policy service where changes are delivered to garam, none where
    /// they go nowhere.
    pub(crate) garam_url: Option<&'a str>,
}

/// How the token client authenticates, as selected: a signed assertion, one client per
/// organisation (`private_key_jwt`); the composition site builds the signer.
pub(crate) struct ClientAuthentication {
    pub(crate) client_id_template: String,
    pub(crate) issuer: String,
    pub(crate) signer: SignerMode,
}

impl<'a> Serving<'a> {
    pub(crate) fn select_authzen(&self) -> Result<AuthzenMode<'a>, Error> {
        let url = require(
            &self.authorisation.authzen_url,
            "--authzen-url (CODEHUB_AUTHZEN_URL)",
        )?;
        let (token_endpoint, authentication) = select_client(self.client)?;
        let token_ca = read_ca(
            self.client.authzen_token_ca_file.as_ref(),
            "CODEHUB_AUTHZEN_TOKEN_CA_FILE",
        )?;
        let policy_ca = read_ca(
            self.client.authzen_ca_file.as_ref(),
            "CODEHUB_AUTHZEN_CA_FILE",
        )?;
        let garam_url = match self.directory {
            Some(directory) if directory.directory_changes == DirectoryChangesMode::Garam => {
                Some(select_garam_url(self.client, directory)?)
            }
            _ => None,
        };
        Ok(AuthzenMode {
            url,
            token_endpoint,
            authentication,
            token_ca,
            policy_ca,
            profile: self.client.authzen_profile,
            garam_url,
        })
    }
}

pub(crate) fn select_identity(options: &IdentityOptions) -> Result<IdentityMode<'_>, Error> {
    Ok(match options.identity {
        Identity::Oidc => IdentityMode::Oidc {
            issuer: require(&options.oidc_issuer, "--oidc-issuer (CODEHUB_OIDC_ISSUER)")?,
            audience: require(
                &options.oidc_audience,
                "--oidc-audience (CODEHUB_OIDC_AUDIENCE)",
            )?,
        },
        Identity::Introspection => IdentityMode::Introspection {
            endpoint: require(
                &options.introspection_endpoint,
                "--introspection-endpoint (CODEHUB_INTROSPECTION_ENDPOINT)",
            )?,
            client_id: require(
                &options.introspection_client_id,
                "--introspection-client-id (CODEHUB_INTROSPECTION_CLIENT_ID)",
            )?,
            client_secret: require(
                &options.introspection_client_secret,
                "--introspection-client-secret (CODEHUB_INTROSPECTION_CLIENT_SECRET)",
            )?,
            issuer: require(
                &options.introspection_issuer,
                "--introspection-issuer (CODEHUB_INTROSPECTION_ISSUER)",
            )?,
            audience: require(
                &options.introspection_audience,
                "--introspection-audience (CODEHUB_INTROSPECTION_AUDIENCE)",
            )?,
        },
    })
}

const CLIENT_ID_SETTING: &str = "--authzen-client-id (CODEHUB_AUTHZEN_CLIENT_ID)";

/// The token endpoint and how the token client authenticates to it, the key file read.
pub(crate) fn select_client(
    client: &AuthzenClientOptions,
) -> Result<(&str, ClientAuthentication), Error> {
    let token_endpoint = require(
        &client.authzen_token_endpoint,
        "--authzen-token-endpoint (CODEHUB_AUTHZEN_TOKEN_ENDPOINT)",
    )?;
    let authentication = match client.authzen_client_authentication {
        AuthzenClientAuthentication::PrivateKeyJwt => {
            let issuer = require(
                &client.authzen_issuer,
                "--authzen-issuer (CODEHUB_AUTHZEN_ISSUER)",
            )?;
            let client_id_template = match client.authzen_profile {
                AuthzenProfile::Grn => client
                    .authzen_client_id
                    .as_deref()
                    .unwrap_or(GARAM_CLIENT_ID_TEMPLATE),
                AuthzenProfile::Plain => require(&client.authzen_client_id, CLIENT_ID_SETTING)?,
            };
            ClientAuthentication {
                client_id_template: client_id_template.to_owned(),
                issuer: issuer.to_owned(),
                signer: select_authzen_signer(client)?,
            }
        }
    };
    Ok((token_endpoint, authentication))
}

/// The signer of the AuthZEN client's assertions: its key file read, or its Transit key named.
fn select_authzen_signer(client: &AuthzenClientOptions) -> Result<SignerMode, Error> {
    match client.authzen_signer {
        SignerKind::File => {
            let key_file = client
                .authzen_key_file
                .as_ref()
                .ok_or(Error::MissingSetting(
                    "--authzen-key-file (CODEHUB_AUTHZEN_KEY_FILE)",
                ))?;
            let pem =
                std::fs::read(key_file).map_err(|error| Error::KeyFile(key_file.clone(), error))?;
            Ok(SignerMode::File {
                pem,
                kid: client.authzen_key_id.clone(),
            })
        }
        SignerKind::Transit => {
            // A Transit key is named by its thumbprint alone, and no file holds it (ADR 0068).
            if client.authzen_key_id.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_AUTHZEN_KEY_ID names a key file; \
                     CODEHUB_AUTHZEN_SIGNER=transit names its keys by thumbprint",
                ));
            }
            if client.authzen_key_file.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_AUTHZEN_KEY_FILE goes with CODEHUB_AUTHZEN_SIGNER=file, \
                     not transit",
                ));
            }
            let key = require(
                &client.authzen_transit_key,
                "--authzen-transit-key (CODEHUB_AUTHZEN_TRANSIT_KEY)",
            )?;
            select_transit(&client.transit, key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organisation::select_delivery;
    use crate::settings::{AllOptions, Cli, Selection};
    use crate::test_settings::{
        Change, api_line, command_line, config, grn, key_file, parse, refusal, refused_in, transit,
        written,
    };
    use app::use_case::organisation::administration::Administration;

    #[test]
    fn leaves_access_evaluations_off_by_default_and_turns_them_on_by_flag() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];

        let default = parse(&required);
        let on = parse(&[&required[..], &["--authzen-evaluations"]].concat());

        assert_eq!(default.authorisation.answer_limit(), Duration::from_mins(1));
        assert!(!default.authorisation.authzen_evaluations);
        assert!(on.authorisation.authzen_evaluations);
    }

    #[test]
    fn uses_an_answer_for_60_seconds_unless_told_and_for_5_minutes_at_most() {
        let limited = |limit: &[&str]| {
            let required = [
                "all",
                "--postgres-url=postgres://db.example/codehub",
                "--s3-endpoint=http://objects.example:9000",
                "--s3-region=eu-test-1",
                "--s3-bucket=bucket",
                "--s3-access-key=access",
                "--s3-secret-key=secret",
            ];
            Cli::try_from_args(command_line(&[&required[..], limit].concat()))
        };
        for refused in ["0", "301"] {
            let given = format!("--authzen-answer-limit-seconds={refused}");
            assert!(limited(&[&given]).is_err(), "{refused}");
        }
        // The control: both ends of the range are taken.
        for taken in ["1", "300"] {
            let given = format!("--authzen-answer-limit-seconds={taken}");
            assert!(limited(&[&given]).is_ok(), "{taken}");
        }
    }

    #[test]
    fn refuses_the_removed_client_secret_authentication_by_name() {
        let message = refused_in(
            api_line(&["--authzen-client-authentication", "client-secret"]),
            None,
        );
        assert!(message.contains("'client-secret'"), "{message}");
        assert!(
            message.contains("--authzen-client-authentication"),
            "{message}"
        );
        // The control: the one way left is taken.
        assert_eq!(
            refused_in(
                api_line(&["--authzen-client-authentication", "private-key-jwt"]),
                None
            ),
            ""
        );
    }

    #[test]
    fn names_the_setting_a_transit_signer_lacks() {
        // The control: the complete Transit settings are accepted, and name no key file.
        assert_eq!(refusal(transit), None);
        let cases: [(&str, Change, &str); 3] = [
            (
                "transit key",
                |config| {
                    transit(config);
                    config.authzen.authzen_transit_key = None;
                },
                "--authzen-transit-key (CODEHUB_AUTHZEN_TRANSIT_KEY)",
            ),
            (
                "transit address",
                |config| {
                    transit(config);
                    config.authzen.transit.transit_addr = None;
                },
                "--transit-addr (CODEHUB_TRANSIT_ADDR)",
            ),
            (
                "transit role",
                |config| {
                    transit(config);
                    config.authzen.transit.transit_role = None;
                },
                "--transit-role (CODEHUB_TRANSIT_ROLE)",
            ),
        ];
        for (case, change, setting) in cases {
            let message = refusal(change).unwrap_or_default();
            assert!(message.contains(setting), "{case}: {message}");
        }
    }

    #[test]
    fn refuses_a_transit_signer_beside_a_key_file() {
        assert_eq!(refusal(transit), None);
        let cases: [(&str, Change, &str); 2] = [
            (
                "a key file",
                |config| {
                    transit(config);
                    config.authzen.authzen_key_file = Some(key_file());
                },
                "CODEHUB_AUTHZEN_KEY_FILE goes with CODEHUB_AUTHZEN_SIGNER=file, not transit",
            ),
            (
                "a key id",
                |config| {
                    transit(config);
                    config.authzen.authzen_key_id = Some("k1".to_owned());
                },
                "CODEHUB_AUTHZEN_KEY_ID names a key file; \
                 CODEHUB_AUTHZEN_SIGNER=transit names its keys by thumbprint",
            ),
        ];
        for (case, change, expected) in cases {
            assert_eq!(refusal(change).as_deref(), Some(expected), "{case}");
        }
    }

    #[test]
    fn names_codehubs_installation_in_the_grn_profile_unless_a_client_id_is_set() {
        let cases = [
            (None, "grn:{organisation}/iam/installation/codehub"),
            (
                Some("grn:{organisation}/iam/service/codehub"),
                "grn:{organisation}/iam/service/codehub",
            ),
        ];
        for (set, expected) in cases {
            let mut config = config("postgres://db.example/codehub");
            grn(&mut config);
            config.authzen.authzen_client_id = set.map(str::to_owned);

            let Ok(Selection {
                authorisation: AuthorisationMode::Authzen(mode),
                ..
            }) = config.serving().select()
            else {
                panic!("the settings with the client id {set:?} were refused");
            };
            assert!(
                matches!(
                    mode.authentication,
                    ClientAuthentication { ref client_id_template, .. }
                        if client_id_template == expected
                ),
                "{set:?}"
            );
        }
    }

    #[test]
    fn reads_the_key_file_and_names_one_it_cannot_read() {
        let mut config = config("postgres://db.example/codehub");
        grn(&mut config);
        let Ok(Selection {
            authorisation: AuthorisationMode::Authzen(mode),
            ..
        }) = config.serving().select()
        else {
            panic!("the readable key file was refused");
        };
        assert!(matches!(
            mode.authentication,
            ClientAuthentication {
                signer: SignerMode::File { ref pem, .. },
                ..
            } if pem == b"key-bytes"
        ));

        let missing = std::env::temp_dir().join("codehub-no-such-key-file.pem");
        assert!(!missing.exists(), "{} exists", missing.display());
        config.authzen.authzen_key_file = Some(missing.clone());
        let Some(Error::KeyFile(path, _)) = config.serving().select().err() else {
            panic!("the missing key file was accepted");
        };
        assert_eq!(path, missing);
    }

    /// Sets the path of one CA setting.
    type Setter = fn(&mut AllOptions, PathBuf);

    #[test]
    fn reads_each_ca_file_and_refuses_one_it_cannot_use() {
        let certificates = format!(
            "{}{}",
            test_support::tls::Authority::new("first").pem(),
            test_support::tls::Authority::new("second").pem()
        );
        let readable = written("ca-readable.pem", &certificates);
        let empty = written("ca-empty.pem", "no certificate here\n");
        let missing = std::env::temp_dir().join("codehub-no-such-ca-file.pem");
        assert!(!missing.exists(), "{} exists", missing.display());

        let set: [(&str, Setter); 2] = [
            ("CODEHUB_AUTHZEN_TOKEN_CA_FILE", |config, path| {
                config.authzen.authzen_token_ca_file = Some(path);
            }),
            ("CODEHUB_AUTHZEN_CA_FILE", |config, path| {
                config.authzen.authzen_ca_file = Some(path);
            }),
        ];
        for (setting, set) in set {
            // The control: a readable file of two certificates is accepted, and unset is too.
            let mut config = config("postgres://db.example/codehub");
            grn(&mut config);
            assert_eq!(refusal(grn), None);
            set(&mut config, readable.clone());
            assert!(config.serving().select().is_ok(), "{setting}");
            assert!(
                select_delivery(&config.authzen, &config.directory).is_ok(),
                "{setting}"
            );

            for (path, reason) in [(&missing, "No such file"), (&empty, "no certificate")] {
                set(&mut config, path.clone());
                let selected = config.serving().select().err().map(|e| e.to_string());
                let delivered = select_delivery(&config.authzen, &config.directory)
                    .err()
                    .map(|e| e.to_string());
                for message in [selected, delivered] {
                    let message = message.unwrap_or_default();
                    assert!(
                        message.contains(setting)
                            && message.contains(&path.display().to_string())
                            && message.contains(reason),
                        "{setting}: {message}"
                    );
                }
            }
        }
    }

    #[test]
    fn selects_who_administers_members_by_the_authorisation_mode() {
        let administration = |change: Change| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config);
            config
                .serving()
                .select()
                .map(|selection| selection.administration)
                .ok()
        };
        assert_eq!(
            administration(|config| config.authorisation.authorisation = Authorisation::Postgres),
            Some(Administration::BuiltIn)
        );
        assert_eq!(
            administration(|config| config.authorisation.authorisation = Authorisation::Authzen),
            Some(Administration::External)
        );
    }
}
