use super::{Contents, Identity};
use fori_core::{Error, Result};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, OFlags},
};
use std::{
    ffi::OsStr,
    ops::Range,
    os::unix::ffi::OsStrExt,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

const WORKERS: usize = 8;
const MIN_PER_WORKER: usize = 128;

impl Contents {
    pub(in crate::effects) fn clear_linked(&self, dir: &OwnedFd) -> Result<()> {
        let no_nested = &mut |_, _: &OwnedFd| Err(Error::invalid("unexpected nested repository"));
        if self.entries.len() < 2 * MIN_PER_WORKER || self.links().next().is_some() {
            // Unlinking one hard link changes the stat of another name.
            return self.clear_submodule(dir, no_nested);
        }
        let current = Identity::of(fs::fstat(dir).map_err(|e| Error::io("stat", ".", e.into()))?);
        if (current.device, current.inode) != (self.root.device, self.root.inode) {
            return Err(Error::invalid("worktree replaced"));
        }
        // Index the preorder stream so a worker can take a subtree without
        // opening or retaining any of its directories on the caller's stack.
        let mut ends = Vec::with_capacity(self.entries.len());
        let mut stack = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            ends.push(i + 1);
            match entry {
                Some(entry) if entry.nested.is_some() => return Err(Error::invalid("unexpected nested repository")),
                Some(entry) if entry.directory => stack.push(i),
                None => {
                    if let Some(begin) = stack.pop() {
                        ends[begin] = i + 1;
                    }
                }
                _ => (),
            }
        }
        let walk = Unlink { contents: self, ends, stopped: AtomicBool::new(false), error: Mutex::new(None) };
        walk.range(dir, 0..self.entries.len().saturating_sub(1), WORKERS);
        walk.error.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner).map_or(Ok(()), Err)
    }
}

struct Unlink<'a> {
    contents: &'a Contents,
    ends: Vec<usize>,
    stopped: AtomicBool,
    error: Mutex<Option<Error>>,
}

impl Unlink<'_> {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn range(&self, dir: &OwnedFd, range: Range<usize>, workers: usize) {
        if self.stopped() || range.is_empty() {
            return;
        }
        if workers > 1 && range.len() >= 2 * MIN_PER_WORKER {
            let mid = range.start + range.len() / 2;
            let mut cut = self.ends[range.start];
            while cut < mid && self.ends[cut] < range.end {
                cut = self.ends[cut];
            }
            if cut < range.end {
                thread::scope(|scope| {
                    let left = || self.range(dir, range.start..cut, workers / 2);
                    let right = || self.range(dir, cut..range.end, workers.div_ceil(2));
                    if let Ok(job) = thread::Builder::new().spawn_scoped(scope, left) {
                        right();
                        // Propagate panics rather than committing a partial removal.
                        job.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                    } else {
                        left();
                        right();
                    }
                });
                return;
            }
        }
        let mut i = range.start;
        while i < range.end && !self.stopped() {
            fori_core::check_interrupt();
            if let Err(error) = self.unlink(dir, i, workers) {
                if !self.stopped.swap(true, Ordering::AcqRel) {
                    *self.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
                }
                return;
            }
            i = self.ends[i];
        }
    }

    fn unlink(&self, dir: &OwnedFd, i: usize, workers: usize) -> Result<()> {
        let entry = self.contents.entries[i].as_ref().ok_or_else(|| Error::invalid("missing inventory entry"))?;
        let name = OsStr::from_bytes(&self.contents.names[entry.name.clone()]);
        let flags = if entry.directory {
            let child = entry.id.open(dir, name, OFlags::DIRECTORY)?;
            self.range(&child, i + 1..self.ends[i] - 1, workers);
            if self.stopped() {
                return Ok(());
            }
            let found = Identity::at(dir, name)?;
            if (found.device, found.inode) != (entry.id.device, entry.id.inode) {
                return Err(Error::invalid("nested directory replaced"));
            }
            AtFlags::REMOVEDIR
        } else {
            if Identity::at(dir, name)? != entry.id {
                return Err(Error::invalid("nested file replaced"));
            }
            AtFlags::empty()
        };
        if self.stopped() {
            return Ok(());
        }
        fs::unlinkat(dir, name, flags).map_err(|e| Error::io("remove", name, e.into()))?;
        Ok(())
    }
}

#[test]
fn protects_an_edited_file_in_a_parallel_inventory() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::effects::claim::Claimed;
    use std::fs;
    let tmp = Claimed::scratch(None)?;
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("a"))?;
    fs::create_dir(tree.join("b"))?;
    fs::write(tree.join(".git"), b"gitdir: ..\n")?;
    for name in ["a", "b"] {
        for i in 0..MIN_PER_WORKER {
            fs::write(tree.join(name).join(i.to_string()), b"old")?;
        }
    }
    let dir = OwnedFd::from(fs::File::open(&tree)?);
    let inventory = Contents::linked(&dir, tmp.directory_handle()?)?;
    let changed = tree.join("b/0");
    fs::write(&changed, b"peer edit")?;
    assert!(inventory.clear_linked(&dir).is_err());
    assert_eq!(fs::read(&changed)?, b"peer edit");
    assert!(tree.join(".git").is_file());
    Ok(())
}
