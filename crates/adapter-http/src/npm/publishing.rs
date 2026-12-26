//! The places publications are read in: so many in the process, and one for each principal, so
//! that no one caller's connections hold them all.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};

use app::domain::organisation::principal::PrincipalId;

/// The publications a process reads at once.
pub struct Publishing {
    places: NonZeroUsize,
    holders: Mutex<HashSet<PrincipalId>>,
}

/// Why a publication was given no place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// The caller holds one already.
    Own,
    /// Every place is held.
    Full,
}

/// A principal's place, given back when dropped.
pub(crate) struct Place<'a> {
    publishing: &'a Publishing,
    holder: PrincipalId,
}

impl Publishing {
    /// `places` places, none of them held.
    #[must_use]
    pub fn new(places: NonZeroUsize) -> Self {
        Self {
            places,
            holders: Mutex::new(HashSet::new()),
        }
    }

    pub(crate) fn enter(&self, holder: PrincipalId) -> Result<Place<'_>, Refused> {
        let mut holders = self.holders();
        if holders.contains(&holder) {
            return Err(Refused::Own);
        }
        if holders.len() >= self.places.get() {
            return Err(Refused::Full);
        }
        holders.insert(holder);
        Ok(Place {
            publishing: self,
            holder,
        })
    }

    fn holders(&self) -> MutexGuard<'_, HashSet<PrincipalId>> {
        // Each change is one insert or remove, so a holder's panic leaves the set whole.
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.publishing.holders().remove(&self.holder);
    }
}
