//! People: who signs in to the login module, the invitations that add them, their recovery codes,
//! their sessions and the limits on attempts to guess a code (ADR 0108, step 2).

pub mod attempt;
pub mod invitation;
pub mod person;
pub mod recovery_code;
pub mod session;
