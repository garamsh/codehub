use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::organisation::principal::{Identity, PrincipalId};
use app::port::driven::organisation::principal_directory::{
    PrincipalDirectory, PrincipalDirectoryError,
};

use crate::lock;

/// The principals and their linked identities.
#[derive(Default)]
struct Principals {
    /// The identities linked to each principal, in the order they were linked.
    identities: BTreeMap<PrincipalId, Vec<Identity>>,
    /// The principal each identity is linked to.
    linked: BTreeMap<Identity, PrincipalId>,
}

/// The principal directory in memory.
#[derive(Default)]
pub struct MemoryPrincipalDirectory {
    principals: Mutex<Principals>,
}

#[async_trait::async_trait]
impl PrincipalDirectory for MemoryPrincipalDirectory {
    async fn resolve(
        &self,
        identity: &Identity,
        new: PrincipalId,
    ) -> Result<PrincipalId, PrincipalDirectoryError> {
        let mut principals = lock(&self.principals);
        if let Some(principal) = principals.linked.get(identity) {
            return Ok(*principal);
        }
        principals.linked.insert(identity.clone(), new);
        principals.identities.insert(new, vec![identity.clone()]);
        Ok(new)
    }

    async fn find(
        &self,
        identity: &Identity,
    ) -> Result<Option<PrincipalId>, PrincipalDirectoryError> {
        Ok(lock(&self.principals).linked.get(identity).copied())
    }

    async fn link(
        &self,
        principal: PrincipalId,
        identity: &Identity,
    ) -> Result<(), PrincipalDirectoryError> {
        let mut principals = lock(&self.principals);
        if !principals.identities.contains_key(&principal) {
            return Err(PrincipalDirectoryError::UnknownPrincipal(principal));
        }
        match principals.linked.get(identity) {
            Some(linked) if *linked == principal => return Ok(()),
            Some(linked) => return Err(PrincipalDirectoryError::LinkedElsewhere(*linked)),
            None => {}
        }
        principals.linked.insert(identity.clone(), principal);
        principals
            .identities
            .entry(principal)
            .or_default()
            .push(identity.clone());
        Ok(())
    }

    async fn identities(
        &self,
        principal: PrincipalId,
    ) -> Result<Vec<Identity>, PrincipalDirectoryError> {
        Ok(lock(&self.principals)
            .identities
            .get(&principal)
            .cloned()
            .unwrap_or_default())
    }

    async fn identities_among(
        &self,
        principals: &[PrincipalId],
    ) -> Result<Vec<Vec<Identity>>, PrincipalDirectoryError> {
        let held = lock(&self.principals);
        Ok(principals
            .iter()
            .map(|principal| held.identities.get(principal).cloned().unwrap_or_default())
            .collect())
    }
}
