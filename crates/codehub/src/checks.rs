//! The settings of checks: how runners claim and register, the job secrets' sealer and the
//! jobs' identity tokens.

use std::num::NonZeroU32;
use std::path::PathBuf;

use app::domain::organisation::spiffe::SpiffeGrants;
use clap::{Args, ValueEnum};
use jwt_signer::TransitSettings;
use oauth_client::PinnedCa;

use crate::Error;
use crate::access::Identity;
use crate::settings::{Serving, require};
use crate::signing::{SignerKind, SignerMode, select_transit, transit_session};

/// The default of `--runner-claim-hold`, in seconds.
const DEFAULT_CLAIM_HOLD: u64 = 30;

/// The default of `--runner-heartbeat-interval`, in seconds.
const DEFAULT_HEARTBEAT_INTERVAL: NonZeroU32 = NonZeroU32::MIN.saturating_add(4);

/// The default of `--runner-lease`, in seconds.
const DEFAULT_LEASE: NonZeroU32 = NonZeroU32::MIN.saturating_add(29);

/// The runner settings of a role that serves no runner: its values are never read.
pub(crate) const UNUSED_RUNNER: RunnerOptions = RunnerOptions {
    runner_claim_hold: DEFAULT_CLAIM_HOLD,
    runner_heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
    runner_lease: DEFAULT_LEASE,
};

/// What seals job secrets (ADR 0111, issue #447 item 23).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum SealerKind {
    /// Nothing: job secrets are off, and none is stored in clear.
    None,
    /// A 256-bit key in a file.
    File,
    /// An OpenBao Transit key, which never leaves it.
    Transit,
}

/// How job secrets are sealed at rest (ADR 0111), for the roles that serve the user API or the
/// job API.
#[derive(Args, Debug)]
pub struct SecretsOptions {
    /// What seals job secrets: `none`, which turns them off, `file`, the key of
    /// `CODEHUB_SECRETS_KEY_FILE`, or `transit`, the OpenBao Transit key
    /// `CODEHUB_SECRETS_TRANSIT_KEY`.
    #[arg(long, env = "CODEHUB_SECRETS_SEALER", value_enum, default_value_t = SealerKind::None)]
    pub secrets_sealer: SealerKind,
    /// The file holding the standard base64 form of a 256-bit key; required with
    /// `--secrets-sealer file`.
    #[arg(long, env = "CODEHUB_SECRETS_KEY_FILE")]
    pub secrets_key_file: Option<PathBuf>,
    /// The name of the Transit key that seals job secrets, with the Transit settings every key
    /// shares.
    #[arg(
        long,
        env = "CODEHUB_SECRETS_TRANSIT_KEY",
        default_value = "codehub-secrets"
    )]
    pub secrets_transit_key: String,
}

/// The longest a job identity token may be valid, in seconds: one hour.
const MAX_JOB_TOKEN_LIFETIME: u32 = 3_600;

/// How check jobs' identity tokens are signed and what they say (ADR 0094, ADR 0122), for the
/// roles that serve the user API or the job API. Off unless `CODEHUB_JOB_TOKEN_ISSUER` is given.
#[derive(Args, Debug)]
pub struct JobTokenOptions {
    /// The `iss` of check jobs' identity tokens: the server's URL as an outside party reaches it,
    /// `http` or `https` with a host and nothing after it. Given, the job API issues them and the
    /// user API publishes their keys and discovery document; absent, both answer 404 and no
    /// other `CODEHUB_JOB_TOKEN_*` setting may be given. It may not be the issuer of the tokens
    /// the server accepts.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_ISSUER")]
    pub job_token_issuer: Option<String>,
    /// The `aud` of every identity token; required with `--job-token-issuer`.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_AUDIENCE")]
    pub job_token_audience: Option<String>,
    /// How long an identity token is valid from its issue, in seconds.
    #[arg(
        long,
        env = "CODEHUB_JOB_TOKEN_LIFETIME_SECONDS",
        default_value_t = 300,
        value_parser = clap::value_parser!(u32).range(60..=i64::from(MAX_JOB_TOKEN_LIFETIME))
    )]
    pub job_token_lifetime_seconds: u32,
    /// Where the key that signs identity tokens is held: a file (`file`) or OpenBao Transit
    /// (`transit`). It is a key of its own, not the AuthZEN client's or the registry's.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_SIGNER", value_enum, default_value_t = SignerKind::File)]
    pub job_token_signer: SignerKind,
    /// The path of the PEM PKCS#8 private key, RSA or P-256, that signs identity tokens; required
    /// with `--job-token-signer file`. The key is read from the file, never from a setting's
    /// value.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_KEY_FILE")]
    pub job_token_key_file: Option<PathBuf>,
    /// The name of the Transit key that signs identity tokens, with the Transit settings every
    /// key shares.
    #[arg(
        long,
        env = "CODEHUB_JOB_TOKEN_TRANSIT_KEY",
        default_value = "codehub-job"
    )]
    pub job_token_transit_key: String,
}

/// When the background work queues the checks a landing still owes.
#[derive(Args, Debug)]
pub struct OwedChecksOptions {
    /// Not used, and accepted for one version: the checks follow `main` by position, so there
    /// is no landing to wait for.
    #[arg(long, env = "CODEHUB_OWED_CHECKS_GRACE_SECONDS", value_parser = clap::value_parser!(u64).range(0..=3600))]
    pub owed_checks_grace_seconds: Option<u64>,
}

/// How runners claim jobs.
#[derive(Args, Debug)]
pub struct RunnerOptions {
    /// How long a runner's claim is held waiting for a job before it is answered with none, in
    /// seconds.
    #[arg(long, env = "CODEHUB_RUNNER_CLAIM_HOLD", default_value_t = DEFAULT_CLAIM_HOLD)]
    pub runner_claim_hold: u64,
    /// How often a runner is told to heartbeat, in seconds, at least one.
    #[arg(long, env = "CODEHUB_RUNNER_HEARTBEAT_INTERVAL", default_value_t = DEFAULT_HEARTBEAT_INTERVAL)]
    pub runner_heartbeat_interval: NonZeroU32,
    /// How long a claim or a heartbeat holds a job for its runner, in seconds; it must exceed the
    /// heartbeat interval, or a runner loses its job between two heartbeats.
    #[arg(long, env = "CODEHUB_RUNNER_LEASE", default_value_t = DEFAULT_LEASE)]
    pub runner_lease: NonZeroU32,
}

/// Which SPIFFE IDs each organisation may register a runner by (issue #537), for a role that
/// serves the user API.
#[derive(Args, Debug, Default)]
pub struct RunnerRegistrationOptions {
    /// The SPIFFE IDs each organisation may register a runner by, as
    /// `<SPIFFE ID or prefix ending in '/'>=<organisation>` entries separated by commas; empty
    /// refuses every registration by a SPIFFE ID.
    #[arg(long, env = "CODEHUB_RUNNER_SPIFFE_ORGS", default_value = "")]
    pub runner_spiffe_orgs: SpiffeGrants,
}

/// How check jobs' identity tokens are issued, with the key that signs them (ADR 0122).
pub(crate) struct JobTokenMode {
    /// Their `iss`, the server's URL.
    pub(crate) issuer: String,
    /// Their `aud`.
    pub(crate) audience: String,
    /// How long each is valid, in seconds.
    pub(crate) lifetime: u32,
    /// The key that signs them, already read where it is a file.
    pub(crate) signer: SignerMode,
}

/// What seals job secrets, with the settings it needs (ADR 0111).
pub(crate) enum SealerMode {
    /// Nothing: job secrets are off.
    None,
    /// The key in the file at this path.
    File(PathBuf),
    /// A key in OpenBao Transit.
    Transit {
        settings: TransitSettings,
        /// The only authorities OpenBao is trusted through, none for the system roots.
        ca: Option<PinnedCa>,
        key: String,
    },
}

impl<'a> Serving<'a> {
    /// How check jobs' identity tokens are issued, none where no issuer is given. The issuer
    /// may not be one whose tokens the server accepts: its discovery document would be the
    /// server's own, and the server would accept the jobs' tokens as callers (ADR 0122).
    pub(crate) fn select_job_tokens(&self) -> Result<Option<JobTokenMode>, Error> {
        let tokens = self.job_tokens;
        let Some(issuer) = tokens.job_token_issuer.as_deref() else {
            if tokens.job_token_audience.is_some() || tokens.job_token_key_file.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_JOB_TOKEN_AUDIENCE and CODEHUB_JOB_TOKEN_KEY_FILE go with \
                     CODEHUB_JOB_TOKEN_ISSUER",
                ));
            }
            return Ok(None);
        };
        if !is_bare_origin(issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER is an http or https URL with a host and nothing after \
                 it, not even a slash",
            ));
        }
        let accepted = match self.identity.identity {
            Identity::Oidc => self.identity.oidc_issuer.as_deref(),
            Identity::Introspection => self.identity.introspection_issuer.as_deref(),
        };
        if accepted.is_some_and(|accepted| accepted.trim_end_matches('/') == issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER may not be the issuer of the tokens the server \
                 accepts (CODEHUB_OIDC_ISSUER or CODEHUB_INTROSPECTION_ISSUER), such as the \
                 login module's",
            ));
        }
        self.refuse_the_login_issuer(issuer)?;
        let audience = require(
            &tokens.job_token_audience,
            "--job-token-audience (CODEHUB_JOB_TOKEN_AUDIENCE)",
        )?;
        let signer = match tokens.job_token_signer {
            SignerKind::File => {
                let key_file = tokens
                    .job_token_key_file
                    .as_ref()
                    .ok_or(Error::MissingSetting(
                        "--job-token-key-file (CODEHUB_JOB_TOKEN_KEY_FILE)",
                    ))?;
                let pem = std::fs::read(key_file).map_err(|error| {
                    Error::JobTokens(format!("reading {}: {error}", key_file.display()))
                })?;
                SignerMode::File { pem, kid: None }
            }
            SignerKind::Transit => {
                if tokens.job_token_key_file.is_some() {
                    return Err(Error::IncompatibleSettings(
                        "CODEHUB_JOB_TOKEN_KEY_FILE goes with CODEHUB_JOB_TOKEN_SIGNER=file, \
                         not transit",
                    ));
                }
                select_transit(&self.client.transit, &tokens.job_token_transit_key)?
            }
        };
        self.refuse_a_shared_job_key(&signer)?;
        Ok(Some(JobTokenMode {
            issuer: issuer.to_owned(),
            audience: audience.to_owned(),
            lifetime: tokens.job_token_lifetime_seconds,
            signer,
        }))
    }

    /// Refuses a job token issuer that is the login module's issuer, where this role runs the
    /// module: the two would publish their discovery documents at one URL (ADR 0122). The login
    /// issuer is compared without a trailing slash, as the job token issuer has none.
    fn refuse_the_login_issuer(&self, issuer: &str) -> Result<(), Error> {
        let login = self.login.and_then(|login| login.login_issuer.as_deref());
        if login.is_some_and(|login| login.trim_end_matches('/') == issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER may not be CODEHUB_LOGIN_ISSUER: each issuer publishes \
                 a discovery document of its own",
            ));
        }
        Ok(())
    }

    /// Refuses a job token key file that holds the AuthZEN client's or the registry's key: a leak
    /// of one key would then mint both (ADR 0122). A Transit key is refused in
    /// [`Self::refuse_a_shared_transit_key`].
    fn refuse_a_shared_job_key(&self, signer: &SignerMode) -> Result<(), Error> {
        let SignerMode::File { pem, .. } = signer else {
            return Ok(());
        };
        let shared = [
            self.client.authzen_key_file.as_ref(),
            self.registry
                .and_then(|registry| registry.registry_key_file.as_ref()),
        ]
        .into_iter()
        .flatten()
        // A file that cannot be read signs nothing; its own setting says so.
        .any(|other| std::fs::read(other).is_ok_and(|other| other == *pem));
        if shared {
            return Err(Error::IncompatibleSettings(
                "the job token key is a key of its own: CODEHUB_JOB_TOKEN_KEY_FILE may not hold \
                 the key of CODEHUB_AUTHZEN_KEY_FILE or CODEHUB_REGISTRY_KEY_FILE",
            ));
        }
        Ok(())
    }

    /// What seals job secrets: a key file or a Transit key with the Transit settings every key
    /// shares, or nothing.
    pub(crate) fn select_sealer(&self) -> Result<SealerMode, Error> {
        let secrets = self.secrets;
        match secrets.secrets_sealer {
            SealerKind::None => match secrets.secrets_key_file {
                Some(_) => Err(Error::IncompatibleSettings(
                    "CODEHUB_SECRETS_KEY_FILE goes with CODEHUB_SECRETS_SEALER=file",
                )),
                None => Ok(SealerMode::None),
            },
            SealerKind::File => secrets
                .secrets_key_file
                .clone()
                .map(SealerMode::File)
                .ok_or(Error::MissingSetting(
                    "--secrets-key-file (CODEHUB_SECRETS_KEY_FILE)",
                )),
            SealerKind::Transit => {
                if secrets.secrets_key_file.is_some() {
                    return Err(Error::IncompatibleSettings(
                        "CODEHUB_SECRETS_KEY_FILE goes with CODEHUB_SECRETS_SEALER=file, not transit",
                    ));
                }
                let (settings, ca) = transit_session(&self.client.transit)?;
                Ok(SealerMode::Transit {
                    settings,
                    ca,
                    key: secrets.secrets_transit_key.clone(),
                })
            }
        }
    }
}

/// Checks that the lease outlasts the heartbeat interval.
pub(crate) fn check_runner_lease(runner: &RunnerOptions) -> Result<(), Error> {
    if runner.runner_lease > runner.runner_heartbeat_interval {
        Ok(())
    } else {
        Err(Error::RunnerLease {
            lease: runner.runner_lease,
            heartbeat: runner.runner_heartbeat_interval,
        })
    }
}

/// Whether `url` is `http://` or `https://` followed by a host, and a port where given, alone.
pub(crate) fn is_bare_origin(url: &str) -> bool {
    let authority = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    authority.is_some_and(|authority| {
        !authority.is_empty()
            && !authority.contains(['/', '?', '#', '@'])
            && !authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AllOptions;
    use crate::test_settings::{config, refusal};

    #[test]
    fn a_lease_must_exceed_the_heartbeat_interval() {
        let at = |lease: u32| {
            refusal(|config| {
                config.runner.runner_heartbeat_interval = NonZeroU32::MIN.saturating_add(4);
                config.runner.runner_lease = NonZeroU32::new(lease).unwrap();
            })
        };
        for lease in [1, 4, 5] {
            let message = at(lease).unwrap_or_default();
            assert!(
                message.contains("CODEHUB_RUNNER_LEASE"),
                "{lease}: {message}"
            );
        }
        assert_eq!(at(6), None);
    }

    #[test]
    fn selects_job_tokens_only_where_an_issuer_is_given() {
        let key = std::env::temp_dir().join(format!("codehub-job-key-{}", std::process::id()));
        std::fs::write(&key, b"job key").unwrap();
        let tokens = |change: &dyn Fn(&mut JobTokenOptions)| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.job_tokens);
            config
                .serving()
                .select()
                .map(|selection| selection.job_tokens)
        };
        let on = |tokens: &mut JobTokenOptions| {
            tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            tokens.job_token_audience = Some("sts.example".to_owned());
            tokens.job_token_key_file = Some(key.clone());
        };

        assert!(matches!(tokens(&|_| {}), Ok(None)));
        assert!(matches!(
            tokens(&on),
            Ok(Some(JobTokenMode { ref issuer, ref audience, lifetime: 300, signer: SignerMode::File { ref pem, kid: None } }))
                if issuer == "https://codehub.example" && audience == "sts.example" && pem == b"job key"
        ));
        assert!(matches!(
            tokens(&|tokens| {
                on(tokens);
                tokens.job_token_key_file = None;
                tokens.job_token_signer = SignerKind::Transit;
            }),
            Ok(Some(JobTokenMode { signer: SignerMode::Transit { ref key, .. }, .. })) if key == "codehub-job"
        ));
        std::fs::remove_file(&key).unwrap();
    }

    #[test]
    fn refuses_a_job_token_issuer_the_server_accepts_tokens_of() {
        let refusal = |issuer: &str| {
            let mut config = config("postgres://db.example/codehub");
            config.job_tokens.job_token_issuer = Some(issuer.to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_signer = SignerKind::Transit;
            config
                .serving()
                .select()
                .err()
                .map(|error| error.to_string())
        };
        let accepted = "CODEHUB_JOB_TOKEN_ISSUER may not be the issuer of the tokens the server \
                        accepts (CODEHUB_OIDC_ISSUER or CODEHUB_INTROSPECTION_ISSUER), such as the \
                        login module's";
        // The fixture's server accepts the tokens of http://issuer.example.
        assert_eq!(refusal("http://issuer.example").as_deref(), Some(accepted));
        // The control: another issuer is taken.
        assert_eq!(refusal("http://codehub.example"), None);
        let bare = "CODEHUB_JOB_TOKEN_ISSUER is an http or https URL with a host and nothing \
                    after it, not even a slash";
        for issuer in [
            "http://issuer.example/",
            "https://codehub.example/jobs",
            "https://codehub.example?x",
            "codehub.example",
            "https://",
        ] {
            assert_eq!(refusal(issuer).as_deref(), Some(bare), "{issuer}");
        }
    }

    #[test]
    fn refuses_a_job_token_issuer_that_is_the_login_issuer() {
        let refusal = |login: &str| {
            let mut config = config("postgres://db.example/codehub");
            config.login.login_issuer = Some(login.to_owned());
            config.job_tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_signer = SignerKind::Transit;
            config
                .serving()
                .select()
                .err()
                .map(|error| error.to_string())
        };
        let same = "CODEHUB_JOB_TOKEN_ISSUER may not be CODEHUB_LOGIN_ISSUER: each issuer \
                    publishes a discovery document of its own";
        assert_eq!(refusal("https://codehub.example").as_deref(), Some(same));
        assert_eq!(refusal("https://codehub.example/").as_deref(), Some(same));
        // The control: a login module of another issuer starts.
        assert_eq!(refusal("https://login.codehub.example"), None);
    }

    #[test]
    fn refuses_a_job_token_key_that_is_the_authzen_clients_or_the_registrys() {
        let dir =
            std::env::temp_dir().join(format!("codehub-shared-job-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = |name: &str, body: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let job = key("job.pem", b"job key");
        let copy = key("copy.pem", b"job key");
        let other = key("other.pem", b"another key");
        let selected = |change: &dyn Fn(&mut AllOptions)| {
            let mut config = config("postgres://db.example/codehub");
            config.job_tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_key_file = Some(job.clone());
            change(&mut config);
            config
                .serving()
                .select()
                .map(|_| ())
                .map_err(|error| error.to_string())
        };
        let shared = Err(
            "the job token key is a key of its own: CODEHUB_JOB_TOKEN_KEY_FILE may not hold the \
             key of CODEHUB_AUTHZEN_KEY_FILE or CODEHUB_REGISTRY_KEY_FILE"
                .to_owned(),
        );

        assert_eq!(
            selected(&|config| config.authzen.authzen_key_file = Some(job.clone())),
            shared,
            "the AuthZEN client's file"
        );
        assert_eq!(
            selected(&|config| config.registry.registry_key_file = Some(copy.clone())),
            shared,
            "a copy of the job key as the registry's file"
        );
        // The controls: keys of their own are taken.
        assert_eq!(
            selected(&|config| {
                config.authzen.authzen_key_file = Some(other.clone());
                config.registry.registry_key_file = Some(other.clone());
            }),
            Ok(())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_job_token_settings_without_an_issuer_or_without_their_key() {
        for (case, change) in [
            (
                "an audience alone",
                (|tokens: &mut JobTokenOptions| {
                    tokens.job_token_audience = Some("sts.example".to_owned());
                }) as fn(&mut JobTokenOptions),
            ),
            ("a key file alone", |tokens: &mut JobTokenOptions| {
                tokens.job_token_key_file = Some(PathBuf::from("/keys/job.pem"));
            }),
            (
                "an issuer without an audience",
                |tokens: &mut JobTokenOptions| {
                    tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                    tokens.job_token_signer = SignerKind::Transit;
                },
            ),
            ("file without a key file", |tokens: &mut JobTokenOptions| {
                tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                tokens.job_token_audience = Some("sts.example".to_owned());
            }),
            ("a key file with transit", |tokens: &mut JobTokenOptions| {
                tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                tokens.job_token_audience = Some("sts.example".to_owned());
                tokens.job_token_signer = SignerKind::Transit;
                tokens.job_token_key_file = Some(PathBuf::from("/keys/job.pem"));
            }),
        ] {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.job_tokens);
            assert!(config.serving().select().is_err(), "{case}");
        }
    }

    #[test]
    fn selects_the_job_secrets_sealer_and_refuses_a_key_file_it_does_not_use() {
        let sealer = |change: fn(&mut SecretsOptions)| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.secrets);
            config.serving().select().map(|selection| selection.sealer)
        };
        assert!(matches!(sealer(|_| {}), Ok(SealerMode::None)));
        assert!(matches!(
            sealer(|secrets| {
                secrets.secrets_sealer = SealerKind::File;
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
            Ok(SealerMode::File(path)) if path.as_path() == std::path::Path::new("/keys/secrets.key")
        ));
        assert!(matches!(
            sealer(|secrets| secrets.secrets_sealer = SealerKind::Transit),
            Ok(SealerMode::Transit { ref key, ref settings, .. })
                if key == "codehub-secrets" && settings.role == "codehub-transit"
        ));
        for (case, change) in [
            (
                "file without a key file",
                (|secrets: &mut SecretsOptions| {
                    secrets.secrets_sealer = SealerKind::File;
                }) as fn(&mut SecretsOptions),
            ),
            ("a key file with none", |secrets: &mut SecretsOptions| {
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
            ("a key file with transit", |secrets: &mut SecretsOptions| {
                secrets.secrets_sealer = SealerKind::Transit;
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
        ] {
            assert!(sealer(change).is_err(), "{case}");
        }
    }
}
