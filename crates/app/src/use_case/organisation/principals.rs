//! Looking a principal up by its id in the principal directory (ADR 0091).

use crate::domain::organisation::principal::{Principal, PrincipalId};
use crate::port::driven::organisation::principal_directory::{
    PrincipalDirectory, PrincipalDirectoryError,
};

/// The principal `id`, known by the first identity linked to it.
///
/// # Errors
///
/// [`PrincipalDirectoryError::UnknownPrincipal`] where the directory keeps no principal `id`.
pub(crate) async fn known_principal(
    principals: &dyn PrincipalDirectory,
    id: PrincipalId,
) -> Result<Principal, PrincipalDirectoryError> {
    principals
        .identities(id)
        .await?
        .into_iter()
        .next()
        .map(|identity| Principal::new(id, identity))
        .ok_or(PrincipalDirectoryError::UnknownPrincipal(id))
}
