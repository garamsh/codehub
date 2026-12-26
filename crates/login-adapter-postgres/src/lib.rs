//! The login module's state in PostgreSQL, in a schema of its own, `login`, with migrations and a
//! migration history of their own (ADR 0108). Nothing here reads the core's tables.

mod database;
mod grant_store;
mod passkey_store;
mod people_store;

pub use database::{LoginDatabase, LoginDatabaseError, LoginDatabaseOptions};
pub use grant_store::PostgresGrantStore;
pub use passkey_store::PostgresPasskeyStore;
pub use people_store::PostgresPeopleStore;
