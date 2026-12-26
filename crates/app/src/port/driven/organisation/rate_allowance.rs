//! The rate allowance: the share of each caller's request rate that the server's replicas take
//! from one common bucket (ADR 0063).

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use crate::domain::organisation::principal::PrincipalId;

/// The shape of each principal's bucket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BucketShape {
    /// The tokens it gains a second.
    pub per_second: NonZeroU32,
    /// The most it holds, which a principal that has not called starts with.
    pub burst: NonZeroU32,
}

/// What a take was given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Share {
    /// This many tokens, no more than were asked for, are the caller's to spend.
    Granted(NonZeroU32),
    /// The bucket holds no whole token; it holds one after this long.
    Exhausted(Duration),
}

/// Takes tokens from the buckets every replica shares.
#[async_trait::async_trait]
pub trait RateAllowance: Send + Sync {
    /// Takes up to `wanted` tokens of `principal`'s bucket of `shape`. A token is given once,
    /// however many replicas take at the same time.
    ///
    /// # Errors
    ///
    /// [`RateAllowanceError`] where the shared bucket could not be reached in time.
    async fn take(
        &self,
        principal: PrincipalId,
        shape: BucketShape,
        wanted: NonZeroU32,
    ) -> Result<Share, RateAllowanceError>;
}

/// Why no share could be taken.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RateAllowanceError(pub String);

impl fmt::Display for RateAllowanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "taking from the shared rate allowance failed: {}",
            self.0
        )
    }
}

impl std::error::Error for RateAllowanceError {}
