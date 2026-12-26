use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use app::domain::organisation::principal::PrincipalId;
use app::port::driven::organisation::rate_allowance::{
    BucketShape, RateAllowance, RateAllowanceError, Share,
};

use crate::lock;

/// A rate allowance held in memory. Limiters built over one of these share it, as replicas share
/// the database.
#[derive(Default)]
pub struct MemoryRateAllowance {
    /// When each principal's bucket is full again.
    full_at: Mutex<HashMap<PrincipalId, Instant>>,
}

#[async_trait::async_trait]
impl RateAllowance for MemoryRateAllowance {
    async fn take(
        &self,
        principal: PrincipalId,
        shape: BucketShape,
        wanted: NonZeroU32,
    ) -> Result<Share, RateAllowanceError> {
        let now = Instant::now();
        let rate = f64::from(shape.per_second.get());
        let burst = f64::from(shape.burst.get());
        let mut buckets = lock(&self.full_at);
        let full_at = buckets.get(&principal).map_or(now, |at| (*at).max(now));
        let owed = full_at.duration_since(now).as_secs_f64() * rate;
        let available = (burst - owed).floor().max(0.0);
        let granted = NonZeroU32::new(f64::from(wanted.get()).min(available) as u32);
        Ok(match granted {
            Some(granted) => {
                let spent = Duration::from_secs_f64(f64::from(granted.get()) / rate);
                buckets.insert(principal, full_at + spent);
                Share::Granted(granted)
            }
            None => Share::Exhausted(Duration::from_secs_f64(
                ((owed - (burst - 1.0)) / rate).max(0.0),
            )),
        })
    }
}
