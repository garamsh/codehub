//! Adapters over OpenBao: the job secrets' sealer of a Transit key (ADR 0111).

mod secret_sealer;

pub use secret_sealer::TransitSecretSealer;
