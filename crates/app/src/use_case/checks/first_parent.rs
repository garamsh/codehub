//! Moving a pointer forward along `main`: the compare-and-swap loop that `last-green` and the
//! cache refs share.

use std::future::Future;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::use_case::index::ancestry::is_first_parent_ancestor;

/// Points a pointer at `candidate`, unless it already points at `candidate` or at a descendant of
/// it, following first parents. `read` returns the changeset the pointer is at, and `swap`
/// points it at `candidate` where it is still at the changeset given, and returns whether it was.
/// Where the pointer moves between the read and the swap, decides again over where it moved.
///
/// # Errors
///
/// The failure of the changeset log or of derived data, or of `read` or `swap`.
pub(crate) async fn advance_forward<E, R, RF, S, SF>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    candidate: Address,
    read: R,
    swap: S,
) -> Result<(), E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
    R: Fn() -> RF,
    RF: Future<Output = Result<Option<Address>, E>>,
    S: Fn(Option<Address>) -> SF,
    SF: Future<Output = Result<bool, E>>,
{
    loop {
        let current = read().await?;
        // The pointer only moves to a strict first-parent descendant of where it is.
        if let Some(current) = current
            && (candidate == current
                || !is_first_parent_ancestor::<E>(log, derived, repository, current, candidate)
                    .await?)
        {
            return Ok(());
        }
        if swap(current).await? {
            return Ok(());
        }
    }
}
