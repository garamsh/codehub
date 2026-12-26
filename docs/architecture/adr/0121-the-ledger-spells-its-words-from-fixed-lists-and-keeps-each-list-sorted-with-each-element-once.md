# ADR 0121: The ledger spells its words from fixed lists and keeps each list sorted, with each element once

> Status: accepted
> Date: 2026-12-26

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0115 fixes the bytes of every record, and three things about them it leaves open (issue #506):

- **The spelling of five words.** It gives `how`, `method`, `cause`, `vouched_by` and `conclusion` as text from a fixed list, and says what each list means without spelling it. Its test vector holds only `bearer` and `yes`.
- **A list of texts with an element that is not UTF-8.** ADR 0112's `_base64` rule is written for one field, and `paths` and `scope` are lists.
- **The order of a list's elements.** RFC 8785 keeps an array in the order given. The vector's lists happen to be sorted, and nothing says they must be.

A word spelled two ways, or a list in two orders, gives two digests for one meaning. Once the first record is kept, its bytes cannot change, so the three are settled before anything writes one.

Alternatives not taken:

- **Each slice that first writes a field spells its words.** The spellings would be chosen apart, in different pull requests.
- **The words a caller gives, as now.** Any lower-case word is taken, so a typo is a word.
- **A list in the order its writer gave.** Two servers recording the same evidence in two orders give two digests.
- **An element that is not UTF-8 as an object of its own**, `{"path": …, "path_base64": …}`. The list no longer has the shape of the vector.
- **Refusing an element that is not UTF-8.** Git does not promise a path is UTF-8 (ADR 0112), so a path the ledger must record could not be.

## Decision

- **Each of the five words is one of a fixed list.** A word not in its list is refused when a record is written, and kept as it was when one is read.
- **A list of texts with an element that is not UTF-8 has a list beside it**, of the same name ending in `_base64`, of the same length and in the same order, with the exact bytes of every element. Each element of the first list is shown as ADR 0112 shows one field.
- **The ledger sorts every list and keeps each element once**, by the key below.

### The words

| Field | Words |
|---|---|
| `how` | `sealed`, `carried`, `merged` (carried with a merge), `by_hand`, `imported`, `revert` |
| `vouched_by` | `server`, `machine`, `agent` |
| `cause` | `timeline` (the ledger saw a timeline of the database other than its term's; a promotion and a restore from an archive are not told apart), `command` |
| `method` | `bearer`. The ADR that adds another method adds its word |
| `conclusion` | of an approval, `yes`; of a check, `passed`, `failed`, `timed_out`, `cancelled`, `could_not_run` (ADR 0118's five); of any other kind, none until that kind's list is decided |

- A statement of another kind with a conclusion is refused when written and kept as it was when read: a word kept before its meaning is decided cannot be taken out of the record.
- An approval or a check without a conclusion is refused when written and kept as it was when read: an approval with `yes` and one without would mean the same under two digests, and a check without its result says nothing.
- `could_not_run`, not `not_run`: ADR 0118 means a check that could not be run, and `not_run` also reads as one that did not need to be.
- A word kept as it was read gives the record the digest it was written with, so a record a newer server wrote holds on an older one.

### The order of lists

Text is in the order of its original bytes, a number in the order of its size, `false` before `true`, and a field with no value is before one with a value. An element is kept once when it is the same in every field.

| List | Key |
|---|---|
| `paths`, `scope`, `steered_by`, `statements` | the element itself |
| `arrived`, `left` | `change`, `version` |
| `generations` | `change`, `generation` |
| `edits_read` | `edits`, `count` |
| `refs` | `ref`, `position` |
| `sources` | `name`, `digest` |
| `filled` | `requirement` |
| `grants` | `principal`, `team`, `action`, `prefix` |
| `questions` | `principal`, `actor` (`issuer`, `subject`), `action`, `resource` (`type`, `id`), `path`, `asked_at`, `allowed` (`false` before `true`) |

- A key of `filled` is its requirement alone, so each requirement is in the list once, with the statements that filled it.

**Test vector.** A move whose lists were given shuffled, with an element twice: the bytes and the digest of `gives_the_move_test_vector_of_adr_0121_whatever_order_its_lists_came_in` in `crates/ledger/src/domain/record.rs`. The same move given in order gives the same.

**What this supersedes:** nothing. It settles what ADR 0115 left open.

## Consequences

- One meaning has one digest, whichever server wrote it and in whatever order its evidence was gathered.
- A new word, such as a second `method`, needs an ADR, and a server older than it keeps such records without writing them.
- A writer cannot record an order of its own in a list; where an order matters, it is a field.

## Signs the decision was wrong

- A record needs a word outside its list often enough that writers work around the refusal, such as by writing a word that means something else.
- A list's order carries meaning, such as which requirement was judged first, and is lost by sorting.
- Two elements with one key but different content are needed in `filled`.
