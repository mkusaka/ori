//! A provider describes an interval, not the state of any index entry.
//! The driver consumes the provider once, before looking at the worktree.
use crate::{Image, Slot, Splice, bitmap::Monitor};
use fori_core::{Error, HashKind, RepoPath, Result};
use std::path::Path;

pub trait Changes {
    type Token: ?Sized + ToOwned;
    fn since(self, root: &Path, from: Option<&Self::Token>) -> Coverage<<Self::Token as ToOwned>::Owned>;
}

impl Changes for () {
    type Token = ();
    #[inline]
    fn since(self, _: &Path, _: Option<&()>) -> Coverage<()> {
        Coverage::Full(None)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Coverage<T> {
    /// Only a successful scan can turn this baseline into a new cursor.
    Full(Option<T>),
    Delta {
        through: T,
        events: Events,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Events(Vec<u8>);

#[derive(Debug, Eq, PartialEq)]
pub enum Event<'a> {
    Path(&'a [u8]),
    Directory(&'a [u8]),
}

impl Events {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = Event<'_>> {
        self.0.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|path| match path.strip_suffix(b"/") {
            Some(dir) => Event::Directory(dir),
            None => Event::Path(path),
        })
    }
}

impl<T> Coverage<T> {
    /// Git uses `/` for a trivial response and permits the last name to
    /// lack a terminator. One ambiguous component invalidates the whole list.
    pub fn reported(through: T, paths: Vec<u8>) -> Self {
        if !paths.is_empty() {
            let names = paths.strip_suffix(&[0]).unwrap_or(&paths);
            if names.split(|&b| b == 0).any(|p| RepoPath::new(p.strip_suffix(b"/").unwrap_or(p)).is_err()) {
                return Self::Full(Some(through));
            }
        }
        Self::Delta { through, events: Events(paths) }
    }
    pub fn through(&self) -> Option<&T> {
        match self {
            Self::Full(baseline) => baseline.as_ref(),
            Self::Delta { through, .. } => Some(through),
        }
    }
}

/// The Git provider alone uses byte tokens. Private watch cursors have a
/// different type and never enter FSMN. Unobserved slots start dirty, even
/// when the previous image marked them valid.
pub struct MonitorUpdate {
    owner: u32,
    count: usize,
    monitor: Option<Monitor>,
}

impl<H: HashKind> Image<H> {
    /// `None` removes FSMN. Keep the old extension by not applying an update.
    pub fn monitor_update(&self, token: Option<&[u8]>) -> Result<MonitorUpdate> {
        let count = self.len();
        let monitor = token.map(|t| Monitor::baseline(t, count)).transpose()?;
        Ok(MonitorUpdate { owner: self.layout.owner, count, monitor })
    }

    /// An unchanged prefix of the old bitmap can survive an incremental
    /// answer. A name can denote a file or a directory replaced by one.
    /// When spelling is not authoritative invalidate more, not less.
    pub fn after_monitor(&self, coverage: &Coverage<Vec<u8>>, fold: bool) -> Result<MonitorUpdate> {
        let mut update = self.monitor_update(coverage.through().map(Vec::as_slice))?;
        if let (Coverage::Delta { events, .. }, Some(old), Some(next)) =
            (coverage, self.monitor.as_ref(), &mut update.monitor)
        {
            if !events.0.is_ascii() {
                return Ok(update);
            }
            next.inherit(old);
            let mut budget = self.len().saturating_add(1024);
            let mut aliases = 2_000_000usize;
            for event in events.iter() {
                let (Event::Path(path) | Event::Directory(path)) = event;
                if fold {
                    // A case-insensitive volume can expose one file under
                    // several stage-zero spellings. Do not pick just one.
                    let Some(left) = aliases.checked_sub(self.len()) else {
                        return self.monitor_update(coverage.through().map(Vec::as_slice));
                    };
                    aliases = left;
                    for slot in self.slots() {
                        if let Some((prefix, tail)) = self.path(slot)?.split_at_checked(path.len())
                            && (tail.is_empty() || tail.starts_with(b"/"))
                            && prefix.eq_ignore_ascii_case(path)
                        {
                            next.invalidate(slot.index())?;
                        }
                    }
                    continue;
                }
                let exact = self.lower(path, 0)..self.lower(path, 4);
                let below = self.directory(path);
                let Some(rest) = budget.checked_sub(exact.len().saturating_add(below.len())) else {
                    return self.monitor_update(coverage.through().map(Vec::as_slice));
                };
                budget = rest;
                for pos in exact.chain(below) {
                    next.invalidate(pos)?;
                }
            }
        }
        Ok(update)
    }
}

impl MonitorUpdate {
    pub fn enabled(&self) -> bool {
        self.monitor.is_some()
    }
    pub fn valid(&self, slot: Slot) -> bool {
        slot.0 == self.owner
            && slot.index() < self.count
            && self.monitor.as_ref().is_some_and(|m| m.valid(slot.index()))
    }
    pub fn invalidate(&mut self, slot: Slot) -> Result<()> {
        if slot.0 != self.owner || slot.index() >= self.count {
            return Err(Error::invalid("monitor slot from another image"));
        }
        if let Some(m) = &mut self.monitor {
            m.invalidate(slot.index())?;
        }
        Ok(())
    }
    /// Call only after a slot was checked against the worktree or covered
    /// by independently validated client evidence. Never for a gitlink.
    pub fn checked(&mut self, slot: Slot) -> Result<()> {
        if slot.0 != self.owner || slot.index() >= self.count {
            return Err(Error::invalid("monitor slot from another image"));
        }
        if let Some(m) = &mut self.monitor {
            m.checked(slot.index())?;
        }
        Ok(())
    }
}

impl<'a, H: HashKind> Splice<'a, H> {
    /// Apply the observation to original ordinals. Only untouched runs
    /// inherit it; entries changed by this splice carry their own flags.
    pub fn with_monitor(mut self, update: &'a MonitorUpdate) -> Result<Self> {
        if self.index.layout.owner != update.owner || self.index.len() != update.count {
            return Err(Error::invalid("monitor update from another image"));
        }
        self.monitor = update.monitor.as_ref();
        self.changed |= self.monitor.is_some() || self.index.monitor.is_some();
        // A listing valid under the old token is not necessarily valid at
        // the new one. Keep only a replacement supplied by the same scan.
        if self.monitor.is_some() && self.untracked.is_none() {
            self.untracked = Some(None);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_fallback() {
        assert_eq!(().since(Path::new("/"), None), Coverage::Full(None));
        for bad in [b"/".as_slice(), b"/\0", b"a\0\0b", b"a//", b"\0", b"b\0a/../c", b"x/.git/"] {
            assert_eq!(Coverage::reported(1, bad.to_vec()), Coverage::Full(Some(1)));
        }
        let Coverage::Delta { events, .. } = Coverage::reported(2, b".gitignore\0sub/\0\xff".to_vec()) else {
            panic!("valid changes");
        };
        assert_eq!(
            events.iter().collect::<Vec<_>>(),
            [Event::Path(b".gitignore"), Event::Directory(b"sub"), Event::Path(b"\xff")]
        );
    }
}
