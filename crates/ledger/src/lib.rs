//! The ledger (ADR 0114, ADR 0115): changes and their versions, statements about recorded work,
//! work sessions, and the moves of refs, each a record with a digest over fixed bytes.
//!
//! Its domain ring is [`domain`] and its ports are under [`port`]. It names no crate of another
//! system.

pub mod domain;
pub mod port;
