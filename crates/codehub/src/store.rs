//! The settings of the store: the object store, the grants its clients are given, the
//! collection of what nothing references and the command that claims its bucket.

use std::fmt;
use std::time::Duration;

use app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use app::use_case::store::collection::CollectionSettings;
use clap::{Args, Subcommand};

use crate::Error;
use crate::bundle::BundleDeploymentOptions;
use crate::redact::REDACTED;
use crate::settings::SECONDS_PER_DAY;

/// The options of `bucket`.
#[derive(Args, Debug)]
pub struct BucketOptions {
    /// What to do with the bucket.
    #[command(subcommand)]
    pub(crate) command: BucketCommand,
}

/// The operator's commands on the object store's bucket (issue #468).
#[derive(Subcommand, Debug)]
pub enum BucketCommand {
    /// Mark the bucket as this installation's, though it holds objects and no mark: the step
    /// after checking that its objects are this installation's. The purge and the collection
    /// delete nothing from a bucket that holds objects and no mark, nor from one whose mark the
    /// database does not agree with until it is taken over.
    Claim(BucketClaimOptions),
}

/// The options of `bucket claim`.
#[derive(Args, Debug)]
pub struct BucketClaimOptions {
    #[command(flatten)]
    pub(crate) deployment: BundleDeploymentOptions,
    /// Take over a bucket marked as this installation's that the database does not agree with:
    /// the database was restored to an earlier point, or a copy of it used the bucket. The step
    /// after stopping every other installation using the bucket. Numbers the next repositories
    /// past the highest id the mark records, and writes the mark again.
    #[arg(long)]
    pub(crate) take_over: bool,
}

/// The object store, and what a client may put in it.
#[derive(Args)]
pub struct ObjectOptions {
    /// The URL of the S3-compatible object store.
    #[arg(long, env = "CODEHUB_S3_ENDPOINT")]
    pub s3_endpoint: String,
    /// The object store's region.
    #[arg(long, env = "CODEHUB_S3_REGION")]
    pub s3_region: String,
    /// The bucket that holds the objects.
    #[arg(long, env = "CODEHUB_S3_BUCKET")]
    pub s3_bucket: String,
    /// The access key the object store is reached with.
    #[arg(long, env = "CODEHUB_S3_ACCESS_KEY")]
    pub s3_access_key: String,
    /// The secret key the object store is reached with.
    #[arg(long, env = "CODEHUB_S3_SECRET_KEY", hide_env_values = true)]
    pub s3_secret_key: String,
    /// The largest object a client may upload, in bytes.
    #[arg(long, env = "CODEHUB_MAX_OBJECT_SIZE", default_value_t = 1024 * 1024 * 1024)]
    pub max_object_size: u64,
    /// The largest file taken, chunked or not, in bytes.
    #[arg(long, env = "CODEHUB_MAX_FILE_SIZE", default_value_t = DEFAULT_MAX_FILE_SIZE)]
    pub max_file_size: u64,
    /// How long an upload or download grant lasts, in seconds.
    #[arg(long, env = "CODEHUB_GRANT_EXPIRY_SECONDS", default_value_t = 900)]
    pub grant_expiry_seconds: u64,
}

/// Where the clients of the user API reach the object store (issue #495), and the keys their
/// grants are signed with (issue #606).
#[derive(Args, Default)]
pub struct PublicObjectOptions {
    /// The URL of the object store as clients of the user API reach it, such as `ch` outside the
    /// cluster; `https`, or `http` for a loopback host only. Where given, the upload and download
    /// grants the user API answers are signed for it, and the job API's grants and the server's
    /// own requests stay at `--s3-endpoint`.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_ENDPOINT")]
    pub s3_public_endpoint: Option<String>,
    /// The access key the grants for `--s3-public-endpoint` are signed with instead of
    /// `--s3-access-key`: one that may only get `objects/*` and put `incoming/*`. Given with
    /// `--s3-public-secret-key` and `--s3-public-endpoint`, or not at all.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_ACCESS_KEY")]
    pub s3_public_access_key: Option<String>,
    /// The secret key of `--s3-public-access-key`.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_SECRET_KEY", hide_env_values = true)]
    pub s3_public_secret_key: Option<String>,
}

/// The address clients of the user API reach the object store at, and the keys the grants for it
/// are signed with where they are not the store's own.
#[derive(Clone, Copy)]
pub(crate) struct PublicObjects<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) keys: Option<PublicKeys<'a>>,
}

/// The access key and secret key of [`PublicObjects`].
#[derive(Clone, Copy)]
pub(crate) struct PublicKeys<'a> {
    pub(crate) access_key: &'a str,
    pub(crate) secret_key: &'a str,
}

impl PublicObjectOptions {
    /// The public endpoint, where one is given: an empty value is none, as where the variable is
    /// set to nothing.
    pub fn endpoint(&self) -> Option<&str> {
        given(self.s3_public_endpoint.as_ref())
    }

    /// The public endpoint and its keys, none where no endpoint is given. An empty value is none.
    ///
    /// # Errors
    ///
    /// [`Error::IncompatibleSettings`] where one of the two keys is given without the other, or
    /// both without the endpoint.
    pub(crate) fn select(&self) -> Result<Option<PublicObjects<'_>>, Error> {
        let keys = match (
            given(self.s3_public_access_key.as_ref()),
            given(self.s3_public_secret_key.as_ref()),
        ) {
            (Some(access_key), Some(secret_key)) => Some(PublicKeys {
                access_key,
                secret_key,
            }),
            (None, None) => None,
            (Some(_), None) | (None, Some(_)) => {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY are given \
                     together or not at all",
                ));
            }
        };
        match (self.endpoint(), keys) {
            (Some(endpoint), keys) => Ok(Some(PublicObjects { endpoint, keys })),
            (None, None) => Ok(None),
            (None, Some(_)) => Err(Error::IncompatibleSettings(
                "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY sign only the \
                 grants for CODEHUB_S3_PUBLIC_ENDPOINT, which is not given",
            )),
        }
    }
}

/// `value`, where it is given and not empty.
pub(crate) fn given(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|value| !value.is_empty())
}

/// The collection of the objects nothing references (ADR 0083), which every repository has.
#[derive(Args, Debug)]
pub struct CollectionOptions {
    /// Sweeps the repositories' objects and deletes those nothing references; on unless given
    /// `false`. A sweep deletes nothing from an object store not marked as this installation's.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_ENABLED",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub collection_enabled: bool,
    /// The hours from one sweep of a repository's objects to its next.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_INTERVAL_HOURS",
        default_value_t = 24,
        value_parser = clap::value_parser!(u32).range(1..=8760)
    )]
    pub collection_interval_hours: u32,
    /// The days an object nothing references is kept before a sweep marks it, and a mark before
    /// the object is deleted; at least 2, so that an upload in flight is never taken.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_GRACE_DAYS",
        default_value_t = 7,
        value_parser = clap::value_parser!(u32).range(2..=36500)
    )]
    pub collection_grace_days: u32,
}

impl CollectionOptions {
    /// What the sweeps keep to.
    pub(crate) fn settings(&self) -> CollectionSettings {
        CollectionSettings {
            interval: Duration::from_secs(u64::from(self.collection_interval_hours) * 60 * 60),
            grace: Duration::from_secs(u64::from(self.collection_grace_days) * SECONDS_PER_DAY),
        }
    }
}

impl fmt::Debug for ObjectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            s3_endpoint,
            s3_region,
            s3_bucket,
            s3_access_key,
            s3_secret_key: _,
            max_object_size,
            max_file_size,
            grant_expiry_seconds,
        } = self;
        f.debug_struct("ObjectOptions")
            .field("s3_endpoint", s3_endpoint)
            .field("s3_region", s3_region)
            .field("s3_bucket", s3_bucket)
            .field("s3_access_key", s3_access_key)
            .field("s3_secret_key", &REDACTED)
            .field("max_object_size", max_object_size)
            .field("max_file_size", max_file_size)
            .field("grant_expiry_seconds", grant_expiry_seconds)
            .finish()
    }
}

impl fmt::Debug for PublicObjectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            s3_public_endpoint,
            s3_public_access_key,
            s3_public_secret_key,
        } = self;
        f.debug_struct("PublicObjectOptions")
            .field("s3_public_endpoint", s3_public_endpoint)
            .field("s3_public_access_key", s3_public_access_key)
            .field(
                "s3_public_secret_key",
                &s3_public_secret_key.as_ref().map(|_| REDACTED),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Cli, Role};
    use crate::test_settings::{command_line, parse};

    #[test]
    fn takes_an_empty_public_endpoint_of_the_object_store_as_none() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];
        let unset = parse(&required);
        let empty = parse(&[&required[..], &["--s3-public-endpoint="]].concat());
        let given = parse(
            &[
                &required[..],
                &["--s3-public-endpoint=https://objects.example"],
            ]
            .concat(),
        );

        assert_eq!(unset.public_objects.endpoint(), None);
        assert_eq!(empty.public_objects.endpoint(), None);
        assert_eq!(
            given.public_objects.endpoint(),
            Some("https://objects.example")
        );
    }

    #[test]
    fn refuses_one_public_key_without_the_other_and_the_keys_without_the_public_endpoint() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];
        let endpoint = "--s3-public-endpoint=https://objects.example";
        let access = "--s3-public-access-key=outside";
        let secret = "--s3-public-secret-key=outside-secret-value";
        let selected = |extra: &[&str]| {
            let options = parse(&[&required[..], extra].concat());
            options
                .public_objects
                .select()
                .map(|public| {
                    public.map(|public| {
                        (
                            public.endpoint.to_owned(),
                            public.keys.map(|keys| {
                                (keys.access_key.to_owned(), keys.secret_key.to_owned())
                            }),
                        )
                    })
                })
                .map_err(|error| error.to_string())
        };
        let apart = "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY are given \
                     together or not at all";
        let alone = "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY sign only the \
                     grants for CODEHUB_S3_PUBLIC_ENDPOINT, which is not given";
        assert_eq!(selected(&[endpoint, access]), Err(apart.to_owned()));
        assert_eq!(selected(&[endpoint, secret]), Err(apart.to_owned()));
        assert_eq!(
            selected(&[endpoint, access, "--s3-public-secret-key="]),
            Err(apart.to_owned())
        );
        assert_eq!(selected(&[access, secret]), Err(alone.to_owned()));
        assert_eq!(
            selected(&["--s3-public-endpoint=", access, secret]),
            Err(alone.to_owned())
        );

        // The controls: both keys with the endpoint are taken, and neither leaves the store's own.
        assert_eq!(
            selected(&[endpoint, access, secret]),
            Ok(Some((
                "https://objects.example".to_owned(),
                Some(("outside".to_owned(), "outside-secret-value".to_owned()))
            )))
        );
        assert_eq!(
            selected(&[endpoint]),
            Ok(Some(("https://objects.example".to_owned(), None)))
        );
        assert_eq!(selected(&[]), Ok(None));
    }

    #[test]
    fn collects_by_default_and_stops_where_given_false() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];

        let default = parse(&required);
        let off = parse(&[&required[..], &["--collection-enabled=false"]].concat());
        let on = parse(&[&required[..], &["--collection-enabled", "true"]].concat());

        assert!(default.collection.collection_enabled);
        assert!(!off.collection.collection_enabled);
        assert!(on.collection.collection_enabled);
    }

    #[test]
    fn claims_the_bucket_with_the_database_and_the_object_stores_settings() {
        let line = command_line(&[
            "bucket",
            "claim",
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ]);
        let Role::Bucket(BucketOptions {
            command: BucketCommand::Claim(options),
        }) = Cli::try_from_args(line).unwrap().role
        else {
            panic!("not bucket claim");
        };
        assert_eq!(options.deployment.objects.s3_bucket, "bucket");
        assert_eq!(
            options.deployment.database.postgres_url,
            "postgres://db.example/codehub"
        );
        assert!(!options.take_over);
        let taking = command_line(&[
            "bucket",
            "claim",
            "--take-over",
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ]);
        let Role::Bucket(BucketOptions {
            command: BucketCommand::Claim(taking),
        }) = Cli::try_from_args(taking).unwrap().role
        else {
            panic!("not bucket claim");
        };
        assert!(taking.take_over);

        // Without the object store's settings it is refused.
        let missing = command_line(&[
            "bucket",
            "claim",
            "--postgres-url=postgres://db.example/codehub",
        ]);
        assert!(Cli::try_from_args(missing).is_err());
    }
}
