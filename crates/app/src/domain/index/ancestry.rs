//! Skip lists over first parents: each changeset's depth and its one jump pointer, after Myers,
//! "An applicative random-access stack" (1983), and the step of the level-ancestor query over
//! them (ADR 0081).

use crate::domain::store::address::Address;

/// A pointer to a first-parent ancestor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Jump {
    /// The ancestor.
    pub changeset: Address,
    /// The ancestor's depth.
    pub depth: u64,
}

/// A changeset's skip list entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Skip {
    /// The number of first-parent ancestors.
    pub depth: u64,
    /// The first parent.
    pub parent: Option<Address>,
    /// The jump pointer; a changeset with no parent has none.
    pub jump: Option<Jump>,
}

impl Skip {
    /// The entry of a changeset with no parent.
    pub const ROOT: Self = Self {
        depth: 0,
        parent: None,
        jump: None,
    };

    /// The entry of a changeset whose first parent is `id`, with the entry `parent`. `jumped`
    /// is the entry of the changeset `parent` jumps to, where it jumps.
    ///
    /// The jump is the parent's jump's jump where the parent's two jumps span equal distances,
    /// and the parent otherwise.
    #[must_use]
    pub fn child(id: Address, parent: &Self, jumped: Option<&Self>) -> Self {
        let farther = match (parent.jump, jumped.and_then(|jumped| jumped.jump)) {
            (Some(near), Some(far)) if parent.depth - near.depth == near.depth - far.depth => {
                Some(far)
            }
            _ => None,
        };
        Self {
            depth: parent.depth + 1,
            parent: Some(id),
            jump: Some(farther.unwrap_or(Jump {
                changeset: id,
                depth: parent.depth,
            })),
        }
    }

    /// The next changeset on the way from this one to its first-parent ancestor at `depth`: the
    /// jump where it does not pass that depth, and the first parent otherwise. `None` where this
    /// changeset is at `depth` or above it, which ends the way.
    #[must_use]
    pub fn toward(&self, depth: u64) -> Option<Address> {
        if self.depth <= depth {
            return None;
        }
        match self.jump {
            Some(jump) if jump.depth >= depth => Some(jump.changeset),
            _ => self.parent,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const LENGTH: u64 = 1000;

    /// A chain of changesets at depths 0 to `LENGTH`: the address at each depth, and each
    /// address's entry.
    fn chain() -> (Vec<Address>, BTreeMap<Address, Skip>) {
        let addresses: Vec<Address> = (0..=LENGTH)
            .map(|depth| Address::of(&depth.to_be_bytes()))
            .collect();
        let mut skips = BTreeMap::from([(addresses[0], Skip::ROOT)]);
        for pair in addresses.windows(2) {
            let parent = skips[&pair[0]];
            let jumped = parent.jump.map(|jump| skips[&jump.changeset]);
            skips.insert(pair[1], Skip::child(pair[0], &parent, jumped.as_ref()));
        }
        (addresses, skips)
    }

    #[test]
    fn jumps_follow_the_skew_binary_pattern() {
        let (addresses, skips) = chain();
        let jump_depths: Vec<Option<u64>> = addresses[..16]
            .iter()
            .map(|address| skips[address].jump.map(|jump| jump.depth))
            .collect();
        let expected = [0, 1, 0, 3, 4, 3, 0, 7, 8, 7, 10, 11, 10, 7, 0];
        assert_eq!(jump_depths[0], None);
        assert_eq!(jump_depths[1..], expected.map(Some));
    }

    #[test]
    fn every_entry_of_a_chain_holds_its_depth_its_parent_and_a_jump_to_an_ancestor() {
        let (addresses, skips) = chain();
        for (depth, address) in (0..=LENGTH).zip(&addresses) {
            let skip = skips[address];
            assert_eq!(skip.depth, depth);
            let parent = depth
                .checked_sub(1)
                .map(|above| addresses[usize::try_from(above).unwrap()]);
            assert_eq!(skip.parent, parent);
            if let Some(jump) = skip.jump {
                assert!(jump.depth < depth);
                assert_eq!(skips[&jump.changeset].depth, jump.depth);
            }
        }
    }

    #[test]
    fn the_level_ancestor_query_equals_a_naive_walk_in_logarithmically_many_steps() {
        let (addresses, skips) = chain();
        for (head_depth, head) in (0..=LENGTH).zip(&addresses) {
            let bound = 4 * u64::from((head_depth + 1).ilog2()) + 4;
            let mut naive = Some(*head);
            for target in (0..=head_depth).rev() {
                let mut at = *head;
                let mut steps = 0;
                while let Some(next) = skips[&at].toward(target) {
                    at = next;
                    steps += 1;
                }
                assert_eq!(Some(at), naive, "from {head_depth} to {target}");
                assert!(
                    steps <= bound,
                    "{steps} steps from {head_depth} to {target}"
                );
                naive = naive.and_then(|address| skips[&address].parent);
            }
        }
    }
}
