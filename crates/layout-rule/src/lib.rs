//! The rules for laying a tree's entries out on disk (ADR 0112) and for a symbolic link's target
//! (ADR 0107), in one crate that `ch`, the job agent and the server share: the server records no
//! link that breaks the target rule, and `ch` and the agent lay out what is safe to write and hold
//! back, and report, what is not.
//!
//! [`entry`] answers, for each row of ADR 0112's table of what is laid out, whether an entry is
//! written, written as another kind, or held back. [`link`] is the target rule. [`disk`] asks the
//! one question the rules leave to the filesystem: whether it takes a name for one it already
//! holds.

pub mod disk;
pub mod entry;
pub mod link;
