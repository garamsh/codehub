//! The login module's inside: its domain, its use cases and the ports through which it reaches the
//! outside (ADR 0108). It meets codehub's core only as an OpenID Connect issuer, so no crate of the
//! core is named here, and none names this one.

pub mod domain;
pub mod port;
pub mod use_case;
