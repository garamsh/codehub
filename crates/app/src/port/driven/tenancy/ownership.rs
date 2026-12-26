//! What tells an installation that its object store is its own (issue #468): the installation as
//! its database records it, and the mark it leaves in the store.
//!
//! Objects are keyed by repository id, which two databases number alike, and which a database
//! restored to an earlier point hands out again. So before anything deletes from the store by
//! repository id, the installation compares its database with the mark: the mark names the
//! installation, the highest repository id it had issued, and a stamp that every check replaces
//! and the database records. A copy of the database, or the database restored to an earlier
//! point, records an older stamp than the mark.

use std::fmt;
use std::str::FromStr;

/// A random value a check writes to the mark and the database records, 128 bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Stamp(pub u128);

impl fmt::Display for Stamp {
    /// 32 lowercase hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// Why text is not a [`Stamp`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidStamp;

impl fmt::Display for InvalidStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a stamp is 32 lowercase hexadecimal digits")
    }
}

impl std::error::Error for InvalidStamp {}

impl FromStr for Stamp {
    type Err = InvalidStamp;

    fn from_str(text: &str) -> Result<Self, InvalidStamp> {
        let digits = text.len() == 32
            && text
                .chars()
                .all(|digit| digit.is_ascii_digit() || ('a'..='f').contains(&digit));
        if !digits {
            return Err(InvalidStamp);
        }
        u128::from_str_radix(text, 16)
            .map(Self)
            .map_err(|_| InvalidStamp)
    }
}

/// What the database records of the installation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Recorded {
    /// The value this installation keeps for itself, made with its database.
    pub id: String,
    /// The highest repository id the database has issued, whether that repository is still held
    /// or not; 0 where it has issued none.
    pub highest_repository: u64,
    /// The stamp the mark was last known to hold; none before the first.
    pub stamp: Option<Stamp>,
    /// The stamp a check was about to write to the mark, recorded before it wrote it; none before
    /// the first.
    pub next: Option<Stamp>,
}

/// The installation as its database records it.
#[async_trait::async_trait]
pub trait Installation: Send + Sync {
    /// Starts a check: holds off this installation's other checks until the answer is dropped,
    /// whether or not its writes were made.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn begin(&self) -> Result<Box<dyn InstallationCheck>, OwnershipError>;
}

/// One check of the installation, which no other check of it runs beside. Each write is kept
/// once it answers, whatever comes of the check.
#[async_trait::async_trait]
pub trait InstallationCheck: Send {
    /// What the database records now.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer, or answered with what cannot be.
    async fn recorded(&mut self) -> Result<Recorded, OwnershipError>;

    /// Records `next` as the stamp about to be written to the mark, in place of `read`, where the
    /// database still records `read` as the stamp proposed; answers whether it did. A check whose
    /// hold on the others was lost thus does not write over another's proposal.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn propose(&mut self, read: Option<Stamp>, next: Stamp) -> Result<bool, OwnershipError>;

    /// Records `stamp`, once written to the mark, as the mark's, where it is still the stamp
    /// proposed.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn settle(&mut self, stamp: Stamp) -> Result<(), OwnershipError>;

    /// Numbers the next repositories above `highest`, as an operator taking the store over asks.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn skip_repositories(&mut self, highest: u64) -> Result<(), OwnershipError>;
}

/// The mark in the object store.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoreMark {
    /// The installation whose store it is.
    pub installation: String,
    /// The highest repository id that installation had issued when the mark was last written.
    pub highest_repository: u64,
    /// The stamp the check that last wrote it chose.
    pub stamp: Stamp,
}

/// Tells one written mark from the next, as the store tags it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MarkVersion(pub String);

/// What the store holds where the mark goes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Marked {
    /// No mark.
    Absent,
    /// Something that is not a mark; carries why.
    Unreadable(String),
    /// The mark, and the version of it read.
    Present(StoreMark, MarkVersion),
}

/// Reads and writes the mark, each write conditional on what it replaces.
#[async_trait::async_trait]
pub trait StoreMarker: Send + Sync {
    /// What the store holds where the mark goes.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn read(&self) -> Result<Marked, OwnershipError>;

    /// Writes `mark` where there is none, and answers whether it did: `false` where a mark, or
    /// anything else, was already there.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError>;

    /// Writes `mark` over the one read at `version`, and answers whether it did: `false` where the
    /// mark was written again since.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError>;

    /// Whether the store holds anything besides the mark, in any of its namespaces.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn holds_objects(&self) -> Result<bool, OwnershipError>;
}

/// Why the database or the store did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OwnershipError(pub String);

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OwnershipError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_reads_back_as_it_is_written() {
        for stamp in [Stamp(0), Stamp(1), Stamp(u128::MAX), Stamp(0xabc << 64)] {
            let text = stamp.to_string();
            assert_eq!(text.len(), 32, "{text}");
            assert_eq!(text.parse(), Ok(stamp));
        }
        let short = "0".repeat(31);
        let long = "0".repeat(33);
        let upper = "A".repeat(32);
        let signed = format!("+{short}");
        for text in ["", "0", &short, &long, &upper, &signed] {
            assert_eq!(text.parse::<Stamp>(), Err(InvalidStamp), "{text}");
        }
    }
}
