use fori_core::{Error, FileMode, Lock, Reason, Result};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Git lock timeouts in milliseconds. Zero means one attempt; -1 waits forever.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LockTimeout(Option<Duration>);
impl LockTimeout {
    pub(crate) const REFERENCE: Self = Self(Some(Duration::from_millis(100)));
    pub(crate) const PACKED: Self = Self(Some(Duration::from_millis(1000)));

    pub fn from_millis(ms: i64) -> Result<Self> {
        if ms == -1 {
            return Ok(Self(None));
        }
        let ms = u64::try_from(ms).map_err(|_| Error::invalid("invalid reference lock timeout"))?;
        Ok(Self(Some(Duration::from_millis(ms))))
    }

    /// Acquire a normal lock using Git's bounded quadratic backoff, also used for config files.
    pub fn take(self, path: &Path) -> Result<Lock> {
        self.take_with_mode(path, FileMode::Normal)
    }

    /// Choose the reservation mode before any draft bytes become visible.
    pub fn take_with_mode(self, path: &Path, mode: FileMode) -> Result<Lock> {
        let start = Instant::now();
        let mut step = 1u64;
        loop {
            match Lock::take(path, mode) {
                Err(e) if matches!(e.reason(), Reason::Locked(_)) => {
                    let mut wait = Duration::from_millis(step * step);
                    if let Some(limit) = self.0 {
                        let remaining = limit.saturating_sub(start.elapsed());
                        if remaining.is_zero() {
                            return Err(e);
                        }
                        wait = wait.min(remaining);
                    }
                    thread::sleep(wait);
                    step = (step + 1).min(32);
                }
                other => return other,
            }
        }
    }
}
