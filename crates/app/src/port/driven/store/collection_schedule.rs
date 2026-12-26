//! When each repository is next collected (ADR 0083). Its claims, leases and standings are the
//! backup schedule's (ADR 0071), over a schedule of its own: a collection and a backup of one
//! repository neither wait for nor hold each other.

pub use crate::port::driven::organisation::backup_schedule::{
    BackupClaim as CollectionClaim, BackupSchedule as CollectionSchedule,
    BackupScheduleError as CollectionScheduleError, Standing,
};
