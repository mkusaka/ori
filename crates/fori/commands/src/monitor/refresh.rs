use crate::stage::Snapshot;
use fori_core::{HashKind, ObjectKind, Result, hash_object, watch::Cursor};
use fori_index::{
    Image,
    changes::{Event, Events},
};
use fori_repo::Repository;
use fori_work::{Scan, ScanScope, watch_include, watch_root};

use super::state::{State, Witness};

const MAX_ROOTS: usize = 64;

#[derive(Default)]
pub(super) struct Refresh {
    roots: Vec<Vec<u8>>,
    paths: Vec<Vec<u8>>,
    same_image: bool,
}

fn include(roots: &mut Vec<Vec<u8>>, path: &[u8]) -> Option<()> {
    watch_include(roots, watch_root(path), MAX_ROOTS).then_some(())
}

impl Refresh {
    pub(super) fn plan<H: HashKind>(
        repo: &Repository,
        base: &Snapshot<H>,
        saved: Witness,
        events: &Events,
    ) -> Option<Self> {
        let Witness { dirty: mut paths, previous, .. } = saved;
        if paths.len() > MAX_ROOTS {
            return None;
        }
        for event in events.iter() {
            let (Event::Path(path) | Event::Directory(path)) = event;
            if !path.is_ascii()
                || path
                    .split(|&b| b == b'/')
                    .any(|p| p.eq_ignore_ascii_case(b".gitignore") || p.eq_ignore_ascii_case(b".gitattributes"))
            {
                return None;
            }
            if !watch_include(&mut paths, path, MAX_ROOTS) {
                return None;
            }
        }
        let same_image = previous.is_none();
        if let Some(image) = previous {
            // Compare both sides: an index deletion can expose an untracked
            // file, even when the worktree has not generated any event.
            let old = Image::<H>::open_for_diff(image).ok()?;
            let (mut a, mut b) = (old.cursor(), base.index.cursor());
            let (mut left, mut right) = (a.advance().ok()?, b.advance().ok()?);
            while left.is_some() || right.is_some() {
                if left == right {
                    (left, right) = (a.advance().ok()?, b.advance().ok()?);
                } else if let Some(l) = left
                    && right.is_none_or(|r| l.path <= r.path)
                {
                    include(&mut paths, l.path)?;
                    left = a.advance().ok()?;
                } else if let Some(r) = right {
                    include(&mut paths, r.path)?;
                    right = b.advance().ok()?;
                }
            }
        }
        let nanos = repo.policies().ok()?.stat.nanoseconds;
        for &slot in base.index.racy() {
            let e = base.index.entry(slot).ok()?;
            if e.stat.is_racy(e.mode, base.timestamp(), nanos) {
                include(&mut paths, e.path)?;
            }
        }
        let mut roots = Vec::new();
        for path in &paths {
            include(&mut roots, path)?;
        }
        Some(Self { roots, paths, same_image })
    }

    pub(super) fn scope(&self) -> ScanScope<'_> {
        ScanScope::watch_roots(&self.roots, &self.paths)
    }

    pub(super) fn reuse(&self) -> bool {
        self.roots.is_empty()
    }

    pub(super) fn remember<H: HashKind>(
        plan: Option<&Self>,
        state: &State,
        cursor: Cursor,
        repo: &Repository,
        base: &Snapshot<H>,
        scan: &Scan,
    ) -> Result<()> {
        // A live alias can be edited outside the observed namespace.
        if scan.tracked.iter().flatten().any(|f| f.nlink > 1) {
            state.retire();
            return Ok(());
        }
        // Keep the old cursor while using the same image. The union of its
        // exceptions and its subsequent events covers work still dirty.
        if plan.is_some_and(|p| p.same_image && p.scope().active()) {
            return Ok(());
        }
        let mut roots = Vec::new();
        for path in scan.untracked.iter() {
            if include(&mut roots, path).is_none() {
                return Ok(());
            }
        }
        let scope = plan.map_or_else(ScanScope::default, Self::scope);
        let nanos = repo.policies()?.stat.nanoseconds;
        let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
        for (slot, actual) in base.index.slots().zip(&scan.tracked) {
            let e = base.index.entry(slot)?;
            if scope.tracked(e.path)
                && !(e.stage == 0
                    && matches!(e.mode, 0o100644 | 0o100755)
                    && !e.flags.assume_valid
                    && !e.flags.skip_worktree
                    && !e.flags.intent_to_add
                    && !e.stat.is_racy(e.mode, base.timestamp(), nanos)
                    && (e.stat.size != 0 || e.id == empty)
                    && actual.is_some_and(|f| f.stat == e.stat && (f.mode ^ e.mode) & 0o170100 == 0))
                && include(&mut roots, e.path).is_none()
            {
                return Ok(());
            }
        }
        let mut dirty = Vec::new();
        for root in roots {
            dirty.extend_from_slice(&root);
            dirty.push(0);
        }
        let _ = state.save_private(cursor, &dirty, base.index.as_bytes());
        Ok(())
    }
}
