//! A listing read a page at a time, in name order: how many a page holds, and where the next one
//! starts.

use std::fmt;

/// How many entries a page holds when the caller names no number.
pub const DEFAULT_LIMIT: usize = 50;

/// The most entries a page holds.
pub const MAX_LIMIT: usize = 100;

/// How many entries a page holds: 1 to 100.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limit(usize);

/// Why a number is not a [`Limit`]; carries it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LimitError(pub u64);

impl fmt::Display for LimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a page holds 1 to {MAX_LIMIT} entries, not {}", self.0)
    }
}

impl std::error::Error for LimitError {}

impl Limit {
    /// The limit `value`.
    ///
    /// # Errors
    ///
    /// [`LimitError`] where `value` is 0 or more than 100.
    pub fn new(value: u64) -> Result<Self, LimitError> {
        usize::try_from(value)
            .ok()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .map(Self)
            .ok_or(LimitError(value))
    }

    /// How many entries the page holds at most.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for Limit {
    fn default() -> Self {
        Self(DEFAULT_LIMIT)
    }
}

/// Which page to read: the one after the entry named `after`, or the first where it is `None`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PageRequest<N> {
    /// The name of the last entry of the page before, as that page's [`Page::next`] gave it.
    pub after: Option<N>,
    /// How many entries the page holds at most.
    pub limit: Limit,
}

/// One page of a listing: its entries in name order, and the name to ask the next page after,
/// `None` where this page is the last. Only what the caller may see decides either, so nothing in
/// a page tells that an entry was left out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Page<T, N> {
    /// The entries.
    pub entries: Vec<T>,
    /// The name of the last entry, where another entry follows it.
    pub next: Option<N>,
}

impl<T, N> Page<T, N> {
    /// The page of `found`, the entries after the request's start in name order up to one past
    /// its limit: the first `limit` of them, and the name of the last of those where one more was
    /// found.
    #[must_use]
    pub fn of(mut found: Vec<T>, limit: Limit, name: impl Fn(&T) -> N) -> Self {
        let next = if found.len() > limit.get() {
            found.truncate(limit.get());
            found.last().map(name)
        } else {
            None
        };
        Self {
            entries: found,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_1_to_100_and_50_by_default() {
        assert_eq!(Limit::new(1).unwrap().get(), 1);
        assert_eq!(Limit::new(100).unwrap().get(), 100);
        assert_eq!(Limit::new(0), Err(LimitError(0)));
        assert_eq!(Limit::new(101), Err(LimitError(101)));
        assert_eq!(Limit::default().get(), 50);
    }

    #[test]
    fn a_page_names_its_last_entry_only_where_one_more_was_found() {
        let limit = Limit::new(2).unwrap();
        let full = Page::of(vec!["a", "b", "c"], limit, |entry| entry.to_string());
        assert_eq!(full.entries, ["a", "b"]);
        assert_eq!(full.next.as_deref(), Some("b"));
        let last = Page::of(vec!["a", "b"], limit, |entry| entry.to_string());
        assert_eq!(last.entries, ["a", "b"]);
        assert_eq!(last.next, None);
    }
}
