//! Only CPU work crosses this boundary. The caller supplies inputs and
//! consumes completed slots in order, including errors. No object store,
//! filter or external driver has to be thread-safe.
use fori_core::{Error, Result};

pub(super) fn workers(units: usize, limit: usize) -> usize {
    fori_core::threads(units).min(if limit == 0 { usize::MAX } else { limit }).max(1)
}

pub(super) fn run<T: Send>(slots: &mut [T], threads: usize, process: impl Fn(usize, &mut [T]) + Sync) -> Result<()> {
    if threads < 2 || slots.len() < 2 {
        process(0, slots);
        return Ok(());
    }
    let size = slots.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let mut chunks = slots.chunks_mut(size);
        let Some(first) = chunks.next() else {
            return Ok(());
        };
        let mut handles = Vec::new();
        let process = &process;
        for (i, chunk) in chunks.enumerate() {
            let start = i.saturating_add(1).saturating_mul(size);
            let handle = std::thread::Builder::new()
                .spawn_scoped(scope, move || process(start, chunk))
                .map_err(|e| Error::io("start merge worker", ".", e))?;
            handles.push(handle);
        }
        process(0, first);
        for handle in handles {
            handle.join().map_err(|_| Error::invalid("merge worker failed"))?;
        }
        Ok(())
    })
}
