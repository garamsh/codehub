//! The ledger's part of `app` in the domain ring (ADR 0114): changesets, the landing merge, and
//! release and proposal refs. The `ledger` crate takes it over in #508.

pub mod changeset;
pub mod merge;
pub mod proposal;
pub mod release;
