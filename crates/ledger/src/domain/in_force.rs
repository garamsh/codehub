//! Which statements are in force, from the statements alone and in no order of arrival (ADR 0115,
//! "A statement is never changed").
//!
//! A statement is out of force where a statement in force takes it back (`withdraw` about it) or
//! replaces it (`replaces` naming it). Who may withdraw or replace is judged when the statement is
//! recorded, so every recorded one counts here.

use std::collections::{BTreeMap, BTreeSet};

use super::field::{Count, Id};
use super::record::{About, Kind, StatementRecord};

/// The ids of the statements in force among `statements`.
#[must_use]
pub fn in_force<'a>(statements: impl IntoIterator<Item = &'a StatementRecord>) -> BTreeSet<Id> {
    in_force_at(statements, None)
}

/// The ids of the statements in force at `generation` of their change: those it had made, judged
/// by the others it had made.
#[must_use]
pub fn in_force_at<'a>(
    statements: impl IntoIterator<Item = &'a StatementRecord>,
    generation: Option<Count>,
) -> BTreeSet<Id> {
    // The statements each one takes out of force, keyed by id so that the order given is lost.
    let mut takes: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    for statement in statements {
        if generation.is_some_and(|generation| statement.generation > generation) {
            continue;
        }
        let given = &statement.given;
        let mut targets = Vec::new();
        if let (Kind::Withdraw, About::Statement(target)) = (&given.kind, &given.about) {
            targets.push(*target);
        }
        targets.extend(given.replaces);
        takes.entry(given.id).or_default().extend(targets);
    }
    // How many statements still to judge name each one, and which name it.
    let mut pending: BTreeMap<Id, usize> = takes.keys().map(|id| (*id, 0)).collect();
    for targets in takes.values() {
        for target in targets {
            if let Some(count) = pending.get_mut(target) {
                *count += 1;
            }
        }
    }
    // A statement no other names is in force; each judged one settles those it names. One on a
    // cycle is never settled and is not in force, though recording only names earlier ones.
    let mut ready: Vec<Id> = pending
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut taken_out: BTreeSet<Id> = BTreeSet::new();
    let mut force = BTreeSet::new();
    while let Some(id) = ready.pop() {
        let holds = !taken_out.contains(&id);
        if holds {
            force.insert(id);
        }
        for target in takes.get(&id).into_iter().flatten() {
            if holds {
                taken_out.insert(*target);
            }
            if let Some(count) = pending.get_mut(target) {
                *count -= 1;
                if *count == 0 {
                    ready.push(*target);
                }
            }
        }
    }
    force
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::domain::field::Time;
    use crate::domain::record::{Content, Header, NewStatement};
    use crate::domain::who::Who;

    fn id(n: u8) -> Id {
        format!("01890a5d-ac96-774b-bcce-b302099a80{n:02x}")
            .parse()
            .unwrap()
    }

    fn statement(
        n: u8,
        generation: u64,
        kind: Kind,
        about: About,
        replaces: Option<u8>,
    ) -> StatementRecord {
        StatementRecord {
            term: Count::ONE,
            generation: Count::new(generation).unwrap(),
            given: NewStatement {
                header: Header {
                    repository: Count::ONE,
                    at: Time::from_unix_micros(0).unwrap(),
                    who: Who::principal(id(0)),
                },
                id: id(n),
                change: Count::ONE,
                about,
                kind,
                content: Content::default(),
                replaces: replaces.map(id),
                body: None,
                used: None,
                signature: None,
                timestamp: None,
            },
        }
    }

    #[test]
    fn a_withdrawal_takes_a_statement_back_and_withdrawing_it_brings_it_back() {
        let approval = statement(1, 1, Kind::Approve, About::Change(Count::ONE), None);
        let withdrawal = statement(2, 2, Kind::Withdraw, About::Statement(id(1)), None);
        let again = statement(3, 3, Kind::Withdraw, About::Statement(id(2)), None);
        assert_eq!(in_force([&approval]), BTreeSet::from([id(1)]));
        assert_eq!(in_force([&approval, &withdrawal]), BTreeSet::from([id(2)]));
        assert_eq!(
            in_force([&approval, &withdrawal, &again]),
            BTreeSet::from([id(1), id(3)])
        );
        assert_eq!(
            in_force_at(
                [&approval, &withdrawal, &again],
                Some(Count::new(2).unwrap())
            ),
            BTreeSet::from([id(2)])
        );
    }

    #[test]
    fn a_later_result_replaces_the_one_it_names() {
        let first = statement(1, 1, Kind::Check, About::Change(Count::ONE), None);
        let second = statement(2, 2, Kind::Check, About::Change(Count::ONE), Some(1));
        // A check about the first statement that is no withdrawal takes nothing back.
        let other = statement(3, 3, Kind::Check, About::Statement(id(2)), None);
        assert_eq!(
            in_force([&first, &second, &other]),
            BTreeSet::from([id(2), id(3)])
        );
    }

    /// Statements over ids 1 to `n`, each naming only earlier ones, as recording ensures.
    fn statements() -> impl Strategy<Value = Vec<StatementRecord>> {
        (1u8..24).prop_flat_map(|n| {
            proptest::collection::vec((0u8..4, any::<u8>(), any::<u8>()), usize::from(n)).prop_map(
                |shapes| {
                    shapes
                        .into_iter()
                        .enumerate()
                        .map(|(index, (shape, a, b))| {
                            let n = u8::try_from(index + 1).unwrap();
                            let earlier = |pick: u8| (n > 1).then(|| pick % (n - 1) + 1);
                            let generation = u64::from(n);
                            match (shape, earlier(a), earlier(b)) {
                                (0, Some(target), _) => statement(
                                    n,
                                    generation,
                                    Kind::Withdraw,
                                    About::Statement(id(target)),
                                    None,
                                ),
                                (1, Some(target), _) => statement(
                                    n,
                                    generation,
                                    Kind::Check,
                                    About::Change(Count::ONE),
                                    Some(target),
                                ),
                                (2, Some(target), Some(other)) => statement(
                                    n,
                                    generation,
                                    Kind::Withdraw,
                                    About::Statement(id(target)),
                                    Some(other),
                                ),
                                _ => statement(
                                    n,
                                    generation,
                                    Kind::Approve,
                                    About::Change(Count::ONE),
                                    None,
                                ),
                            }
                        })
                        .collect()
                },
            )
        })
    }

    proptest! {
        #[test]
        fn the_same_statements_in_any_order_give_the_same_answer(
            (records, order) in statements().prop_flat_map(|records| {
                let len = records.len();
                (Just(records), Just((0..len).collect::<Vec<_>>()).prop_shuffle())
            }),
            generation in 0u64..26,
        ) {
            let shuffled: Vec<&StatementRecord> = order.iter().map(|index| &records[*index]).collect();
            let generation = Some(Count::new(generation).unwrap());
            prop_assert_eq!(in_force(&records), in_force(shuffled.iter().copied()));
            prop_assert_eq!(
                in_force_at(&records, generation),
                in_force_at(shuffled.iter().copied(), generation)
            );
            let mut reversed = records.clone();
            reversed.reverse();
            prop_assert_eq!(in_force(&records), in_force(&reversed));
        }
    }
}
