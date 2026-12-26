//! The moves of a ref as a chain of digests: each names the digest of the one before it, so a
//! change to a move is visible to anyone holding a later one (ADR 0115).

use super::field::Count;
use super::record::{MoveRecord, Recorded};

/// Where a chain of moves does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// The move's fields do not give the digest kept with it.
    Digest(Count),
    /// The move does not name the digest of the move before it.
    Previous(Count),
    /// The move is not at the position after the one before it.
    Gap(Count),
}

/// Every place where `moves`, one ref's moves in order of position, do not hold: each move's
/// digest is the one its fields give, and each after the first names the digest of the one before
/// it at the next position.
#[must_use]
pub fn breaks(moves: &[Recorded<MoveRecord>]) -> Vec<Broken> {
    let mut broken = Vec::new();
    let mut before: Option<&Recorded<MoveRecord>> = None;
    for kept in moves {
        let position = kept.record.position;
        if !kept.holds() {
            broken.push(Broken::Digest(position));
        }
        if let Some(before) = before {
            if before.record.position.next() != Ok(position) {
                broken.push(Broken::Gap(position));
            }
            if kept.record.previous != Some(before.digest) {
                broken.push(Broken::Previous(position));
            }
        }
        before = Some(kept);
    }
    broken
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::domain::digest::CommitName;
    use crate::domain::field::{Id, Text, Time};
    use crate::domain::record::{Commit, Header, NewMove};
    use crate::domain::who::Who;

    fn commit(byte: u8) -> Commit {
        Commit {
            name: CommitName::Sha1([byte; 20]),
            digest: crate::domain::digest::ContentDigest::from_bytes([byte; 32]),
        }
    }

    fn moves(count: u8) -> Vec<Recorded<MoveRecord>> {
        let who = Who::principal(
            "01890a5d-ac96-774b-bcce-b302099a8057"
                .parse::<Id>()
                .unwrap(),
        );
        let mut kept: Vec<Recorded<MoveRecord>> = Vec::new();
        for n in 1..=count {
            let record = MoveRecord {
                term: Count::ONE,
                position: Count::new(u64::from(n)).unwrap(),
                previous: kept.last().map(|before| before.digest),
                given: NewMove {
                    header: Header {
                        repository: Count::ONE,
                        at: Time::from_unix_micros(i64::from(n)).unwrap(),
                        who: who.clone(),
                    },
                    reference: Text::from("main"),
                    before: (n > 1).then(|| commit(n - 1)),
                    after: Some(commit(n)),
                    arrived: BTreeSet::new(),
                    left: BTreeSet::new(),
                    undoes: None,
                    carried_by: None,
                    rules: None,
                    judge: None,
                    filled: BTreeMap::new(),
                    generations: BTreeSet::new(),
                    edits_read: BTreeSet::new(),
                    refs: BTreeSet::new(),
                    used: None,
                },
            };
            kept.push(Recorded::new(record));
        }
        kept
    }

    #[test]
    fn a_chain_as_recorded_holds() {
        assert_eq!(breaks(&moves(3)), Vec::new());
    }

    #[test]
    fn a_changed_move_breaks_its_digest_and_the_next_ones() {
        // Changed and its digest left: its own digest no longer holds.
        let mut changed = moves(3);
        changed[0].record.given.judge = Some(Count::ONE);
        assert_eq!(breaks(&changed), vec![Broken::Digest(Count::ONE)]);

        // Changed and its digest made again to match: the next one no longer names it.
        let mut rewritten = moves(3);
        rewritten[0].record.given.judge = Some(Count::ONE);
        rewritten[0] = Recorded::new(rewritten[0].record.clone());
        assert_eq!(
            breaks(&rewritten),
            vec![Broken::Previous(Count::new(2).unwrap())]
        );
    }

    #[test]
    fn a_missing_move_is_a_gap() {
        let mut kept = moves(3);
        kept.remove(1);
        assert_eq!(
            breaks(&kept),
            vec![
                Broken::Gap(Count::new(3).unwrap()),
                Broken::Previous(Count::new(3).unwrap())
            ]
        );
    }
}
