use super::AtomicBool;
use std::sync::atomic::Ordering;

#[inline]
pub(super) fn mark(lost: &AtomicBool) {
    lost.store(true, Ordering::Release);
}

#[inline]
pub(super) fn seen(lost: &AtomicBool) -> bool {
    lost.load(Ordering::Acquire)
}
