//! The purge: removes each deletion past its retention (ADR 0072, ADR 0073), and each import
//! abandoned before it revealed its repository (ADR 0071).
//!
//! One repository at a time, under a lease: its images, its objects, its rows, and last the row
//! that holds its name. An organisation's own rows go after its last repository. Each step is safe
//! to repeat, so a purge that fails or is stopped is claimed again once its lease lapses.

use std::sync::Arc;
use std::time::Duration;

use crate::domain::deletion::Retention;
use crate::domain::image::ImageAction;
use crate::domain::name::{OrganisationName, RepositoryName};
use crate::domain::repository::RepositoryId;
use crate::port::driven::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use crate::port::driven::object_store::ObjectStore;
use crate::port::driven::registry_token_issuance::{GrantedEntry, RegistryTokenIssuance};
use crate::port::driven::repository_images::RepositoryImages;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::registry_token;

/// How long a claim lasts. It is renewed before each bounded step, and is also how long a purge
/// that failed waits before it is tried again.
pub const LEASE: Duration = Duration::from_secs(300);
/// How long [`Purger::run`] waits where there is nothing to purge.
pub const IDLE_WAIT: Duration = Duration::from_secs(10);
/// Whom the purge's registry tokens name.
const SUBJECT: &str = "codehub-purge";

/// The image registry a purge removes images from, and what signs its tokens for it. The tokens
/// are handed to nothing but `images`.
pub struct Images {
    /// The repository's images in the registry.
    pub images: Arc<dyn RepositoryImages>,
    /// Signs the tokens.
    pub issuance: Arc<dyn RegistryTokenIssuance>,
    /// The `aud` of the tokens, the registry's service name.
    pub service: String,
}

/// How one pass ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purged {
    /// Nothing was due.
    Idle,
    /// The directory could not be claimed from.
    Unavailable,
    /// What was claimed is gone.
    Removed,
    /// A step failed; what was claimed waits for its lease to lapse.
    Failed,
}

/// Purges what is past its retention.
pub struct Purger<E> {
    /// What is due, its claim and its rows.
    pub directory: Arc<dyn DirectoryPurge>,
    /// The repositories' objects.
    pub objects: Arc<dyn ObjectStore>,
    /// The image registry; `None` where the deployment runs none.
    pub images: Option<Images>,
    /// How long a deletion can be undeleted.
    pub retention: Retention,
    /// How long an import can record no progress before it is abandoned.
    pub abandoned_import: Duration,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

/// A step's failure, described for the log.
fn described(error: impl ToString) -> String {
    error.to_string()
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

impl<E> Purger<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Purges until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Purged::Idle | Purged::Unavailable => self.environment.sleep(IDLE_WAIT).await,
                Purged::Removed | Purged::Failed => {}
            }
        }
    }

    /// Claims one due deletion and removes it.
    pub async fn pass(&self) -> Purged {
        let now = self.environment.now();
        let due = DueBefore {
            deletion: self.retention.due_before(now),
            import_progress: now.saturating_sub(seconds(self.abandoned_import)),
        };
        let claimed = self.directory.claim(due, now, seconds(LEASE)).await;
        let condemned = match claimed {
            Ok(Some(condemned)) => condemned,
            Ok(None) => return Purged::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Purged::Unavailable;
            }
        };
        let removed = match &condemned {
            Condemned::Repository {
                repository,
                organisation,
                name,
            } => {
                self.repository(&condemned, *repository, organisation, name)
                    .await
            }
            Condemned::Organisation(organisation) => self
                .directory
                .remove_organisation(organisation)
                .await
                .map_err(described),
        };
        match removed {
            Ok(()) => Purged::Removed,
            Err(error) => {
                self.environment
                    .log(&format!("{condemned} was not purged: {error}"));
                Purged::Failed
            }
        }
    }

    async fn renew(&self, condemned: &Condemned) -> Result<(), String> {
        let until = self.environment.now().saturating_add(seconds(LEASE));
        self.directory
            .renew(condemned, until)
            .await
            .map_err(described)
    }

    /// Images, objects, rows, then the repository's row: what finds the others goes last.
    async fn repository(
        &self,
        condemned: &Condemned,
        repository: RepositoryId,
        organisation: &OrganisationName,
        name: &RepositoryName,
    ) -> Result<(), String> {
        if let Some(images) = &self.images {
            self.images(images, condemned, organisation, name).await?;
        }
        loop {
            self.renew(condemned).await?;
            let removed = self.objects.remove_batch(repository).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        loop {
            self.renew(condemned).await?;
            let removed = self.directory.remove_rows(repository).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        self.directory
            .remove_repository(repository)
            .await
            .map_err(described)
    }

    /// The manifests through the registry's API, then what the registry stores under the
    /// repository's names, so that a reused name finds nothing.
    async fn images(
        &self,
        images: &Images,
        condemned: &Condemned,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<(), String> {
        let catalogue = self
            .token(images, "registry", "catalog", &[ImageAction::Every])
            .await?;
        let names = images.images.names(&catalogue, organisation, repository);
        for name in names.await.map_err(described)? {
            self.renew(condemned).await?;
            let actions = [ImageAction::Pull, ImageAction::Delete];
            let token = self.token(images, "repository", &name, &actions).await?;
            images
                .images
                .delete_manifests(&token, &name)
                .await
                .map_err(described)?;
        }
        loop {
            self.renew(condemned).await?;
            let removed = images.images.remove_stored(organisation, repository).await;
            if removed.map_err(described)? == 0 {
                return Ok(());
            }
        }
    }

    async fn token(
        &self,
        images: &Images,
        kind: &str,
        name: &str,
        actions: &[ImageAction],
    ) -> Result<String, String> {
        let issued_at = self.environment.now();
        let entry = GrantedEntry {
            kind: kind.to_owned(),
            name: name.to_owned(),
            actions: actions.to_vec(),
        };
        let issued = images
            .issuance
            .issue(
                SUBJECT,
                &images.service,
                &[entry],
                issued_at,
                issued_at.saturating_add(registry_token::LIFETIME),
            )
            .await;
        Ok(issued.map_err(described)?.token)
    }
}
