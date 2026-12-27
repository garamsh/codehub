use std::collections::BTreeMap;

use app::domain::organisation::principal::{Identity, PrincipalId};
use app::port::driven::organisation::principal_directory::{
    PrincipalDirectory, PrincipalDirectoryError,
};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The principal directory in PostgreSQL: `principals` and `principal_identities` (ADR 0091).
pub struct PostgresPrincipalDirectory {
    pool: PgPool,
    statements: Statements,
}

impl PostgresPrincipalDirectory {
    /// A principal directory over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }

    /// The principal `identity` is linked to, if any.
    async fn linked(
        &self,
        identity: &Identity,
    ) -> Result<Option<PrincipalId>, PrincipalDirectoryError> {
        self.statements
            .query_scalar::<String>(
                "select principal::text from principal_identities \
             where issuer = $1 and subject = $2",
            )
            .bind(identity.issuer())
            .bind(identity.subject())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|text| conversion::principal(&text).map_err(PrincipalDirectoryError::Backend))
            .transpose()
    }
}

fn backend(error: impl ToString) -> PrincipalDirectoryError {
    PrincipalDirectoryError::Backend(error.to_string())
}

#[async_trait::async_trait]
impl PrincipalDirectory for PostgresPrincipalDirectory {
    async fn resolve(
        &self,
        identity: &Identity,
        new: PrincipalId,
    ) -> Result<PrincipalId, PrincipalDirectoryError> {
        if let Some(principal) = self.linked(identity).await? {
            return Ok(principal);
        }
        // The new principal is kept only where the identity is linked to it; a caller that lost
        // the race to link the identity rolls its principal back and reads the winner's.
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query("insert into principals (id) values ($1::uuid)")
            .bind(conversion::principal_column(new))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let linked = self
            .statements
            .query(
                "insert into principal_identities (issuer, subject, principal) \
             values ($1, $2, $3::uuid) on conflict (issuer, subject) do nothing",
            )
            .bind(identity.issuer())
            .bind(identity.subject())
            .bind(conversion::principal_column(new))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if linked == 0 {
            transaction.rollback().await.map_err(backend)?;
            return self.linked(identity).await?.ok_or_else(|| {
                backend("an identity linked by another caller was not found linked")
            });
        }
        transaction.commit().await.map_err(backend)?;
        Ok(new)
    }

    async fn find(
        &self,
        identity: &Identity,
    ) -> Result<Option<PrincipalId>, PrincipalDirectoryError> {
        self.linked(identity).await
    }

    async fn link(
        &self,
        principal: PrincipalId,
        identity: &Identity,
    ) -> Result<(), PrincipalDirectoryError> {
        // One statement: the link is written only for a kept principal, and the identity's
        // principal is read back whether it was written now or before.
        let (known, linked) = self
            .statements
            .query_as::<(bool, Option<String>)>(
                "with known as ( \
                 select id from principals where id = $3::uuid \
             ), inserted as ( \
                 insert into principal_identities (issuer, subject, principal) \
                 select $1, $2, id from known on conflict (issuer, subject) do nothing \
                 returning principal \
             ) \
             select exists (select 1 from known), \
                 coalesce( \
                     (select principal::text from inserted), \
                     (select principal::text from principal_identities \
                      where issuer = $1 and subject = $2) \
                 )",
            )
            .bind(identity.issuer())
            .bind(identity.subject())
            .bind(conversion::principal_column(principal))
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        if !known {
            return Err(PrincipalDirectoryError::UnknownPrincipal(principal));
        }
        let linked = match linked {
            Some(text) => {
                Some(conversion::principal(&text).map_err(PrincipalDirectoryError::Backend)?)
            }
            // Linked by a caller that committed after this statement's snapshot was taken.
            None => self.linked(identity).await?,
        };
        match linked {
            Some(linked) if linked == principal => Ok(()),
            Some(linked) => Err(PrincipalDirectoryError::LinkedElsewhere(linked)),
            None => Err(backend("an identity just linked was not found linked")),
        }
    }

    async fn identities(
        &self,
        principal: PrincipalId,
    ) -> Result<Vec<Identity>, PrincipalDirectoryError> {
        self.statements
            .query_as::<(String, String)>(
                "select issuer, subject from principal_identities \
             where principal = $1::uuid order by linked",
            )
            .bind(conversion::principal_column(principal))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(issuer, subject)| Identity::new(&issuer, &subject).map_err(backend))
            .collect()
    }

    async fn identities_among(
        &self,
        principals: &[PrincipalId],
    ) -> Result<Vec<Vec<Identity>>, PrincipalDirectoryError> {
        let ids: Vec<String> = principals
            .iter()
            .map(|principal| conversion::principal_column(*principal))
            .collect();
        let linked = self
            .statements
            .query_as::<(String, String, String)>(
                "select principal::text, issuer, subject from principal_identities \
             where principal = any($1::uuid[]) order by linked",
            )
            .bind(&ids)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let mut identities: BTreeMap<PrincipalId, Vec<Identity>> = BTreeMap::new();
        for (principal, issuer, subject) in linked {
            let principal =
                conversion::principal(&principal).map_err(PrincipalDirectoryError::Backend)?;
            let identity = Identity::new(&issuer, &subject).map_err(backend)?;
            identities.entry(principal).or_default().push(identity);
        }
        Ok(principals
            .iter()
            .map(|principal| identities.get(principal).cloned().unwrap_or_default())
            .collect())
    }
}
