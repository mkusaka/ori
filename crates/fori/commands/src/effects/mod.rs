//! Command-visible transitions. Keep constructors and lock ownership inside the effect.
pub(crate) mod absorb;
pub(crate) mod bitmap;
pub(crate) mod bootstrap;
pub(crate) mod checkout_index;
pub(crate) mod claim;
pub(crate) mod clean;
pub(crate) mod commit_graph;
pub(crate) mod config;
pub(crate) mod download;
pub(crate) mod driver;
pub(crate) mod fetch_head;
pub(crate) mod gitlink;
pub(crate) mod hooks;
pub(crate) mod index;
pub(crate) mod local;
pub(crate) mod marks;
pub(crate) mod merge_file;
pub(crate) mod message;
pub(crate) mod migration;
pub(crate) mod notes;
pub(crate) mod refs;
pub(crate) mod registration;
pub(crate) mod remove_link;
pub(crate) mod rerere;
pub(crate) mod sequence;
pub(crate) mod shallow;
pub(crate) mod sparse;
pub(crate) mod state;
pub(crate) mod submodule;

use crate::prune_packed::Stamp;
use fori_core::{ClosedLock, Error, Lock, Reason, Result};
use std::io::Seek;
use std::os::unix::fs::{FileExt, MetadataExt};

// A failed write owns at most the prefix advanced by the writer's descriptor.
fn check_draft(lock: &Lock, expected: &[u8], action: &'static str) -> Result<Stamp> {
    let inspect = |e| Error::io(action, lock.path(), e);
    let changed = || Error::invalid(format!("draft changed: '{}'", lock.path().display()));
    let mut file = lock.file();
    let meta = file.metadata().map_err(inspect)?;
    let stamp = Stamp::from_metadata(&meta);
    let written = file.stream_position().map_err(inspect)?;
    if meta.nlink() != 1 || stamp.len != written || written > expected.len() as u64 {
        return Err(changed());
    }
    let mut buf = [0; 16384];
    let mut offset = 0;
    for chunk in expected[..written as usize].chunks(buf.len()) {
        file.read_exact_at(&mut buf[..chunk.len()], offset).map_err(inspect)?;
        if &buf[..chunk.len()] != chunk {
            return Err(changed());
        }
        offset += chunk.len() as u64;
    }
    if Stamp::get(lock.path())?.as_ref() != Some(&stamp) {
        return Err(changed());
    }
    Ok(stamp)
}

pub(crate) fn seal_draft(lock: Lock, expected: &[u8], action: &'static str) -> Result<(ClosedLock, std::fs::Metadata)> {
    match check_draft(&lock, expected, action) {
        Ok(stamp) => lock.close_sealed_if(|meta| Stamp::from_metadata(meta) == stamp),
        Err(err) => {
            // Only an observed difference is disputed. After an I/O error the
            // lock is still ours, and dropping it compares the identity first.
            if matches!(err.reason(), Reason::Invalid(_)) {
                lock.close_disputed()?;
            }
            Err(err)
        }
    }
}
