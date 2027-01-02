use crate::{
    FileStat, Paths, Untracked, scan,
    tracked::{Parents, scan_workers, split},
};
use fori_core::{Error, HashKind, Result};
use fori_index::{Image, Slot};
use fori_repo::Repository;
use rustix::{
    fd::OwnedFd,
    fs::{Mode, OFlags, open},
};
use std::ops::Range;

// Every page starts and joins its own workers.
const PAGE: usize = 65536;
#[derive(Clone, Copy)]
pub enum Selection<'a> {
    All(Untracked),
    Slots(&'a [Slot]),
    Observed(&'a [Slot], &'a [Option<FileStat>]),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observation {
    Missing,
    Present(FileStat),
}
/// Each stream is ordered independently. A slot outside the selection has
/// no observation; Missing always means a probe found no reachable file.
pub struct FactsPage<'a> {
    slots: &'a [Slot],
    stats: &'a [Option<FileStat>],
    paths: &'a Paths,
    range: Range<usize>,
}
impl FactsPage<'_> {
    pub fn tracked(&self) -> impl ExactSizeIterator<Item = (Slot, Observation)> + '_ {
        self.slots.iter().copied().zip(self.stats.iter().map(|v| v.map_or(Observation::Missing, Observation::Present)))
    }
    pub fn untracked(&self) -> impl ExactSizeIterator<Item = &[u8]> {
        self.paths.page(self.range.clone())
    }
}
fn probe<H: HashKind>(
    image: &Image<H>,
    root: &OwnedFd,
    slots: &[Slot],
    stats: &mut [Option<FileStat>],
    jobs: usize,
) -> Result<()> {
    if jobs > 1 {
        let left = jobs / 2;
        let mid = slots.len() / jobs * left;
        let (a, b) = slots.split_at(mid);
        let (x, y) = stats.split_at_mut(mid);
        split(|| probe(image, root, a, x, left), || probe(image, root, b, y, jobs - left))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if let Some(flags) = scan::nofollow_any() {
        let sparse = image.extension(b"sdir").is_some();
        return crate::tracked::probe_anchored(root, stats, flags, |n| {
            let name = image.path(slots[n])?;
            Ok((!sparse || !name.ends_with(b"/")).then_some(name))
        });
    }
    let mut parents = Parents::default();
    for (&slot, dst) in slots.iter().zip(stats) {
        let name = image.path(slot)?;
        *dst =
            if name.ends_with(b"/") && image.extension(b"sdir").is_some() { None } else { parents.stat(root, name)? }
    }
    Ok(())
}
pub fn scan_pages<H: HashKind>(
    repo: &Repository,
    image: &Image<H>,
    selection: Selection<'_>,
    mut consume: impl FnMut(FactsPage<'_>) -> Result<()>,
) -> Result<()> {
    if let Selection::Observed(slots, stats) = selection
        && slots.len() != stats.len()
    {
        return Err(Error::invalid("observations do not match scan slots"));
    }
    if let Selection::Slots(s) | Selection::Observed(s, _) = selection {
        // Reject a foreign slot even in the last page before probing or
        // allowing the consumer to observe any earlier page.
        if s.iter().any(|&slot| !image.owns(slot)) || s.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::invalid("foreign or unordered scan slots"));
        }
        if s.is_empty() {
            return Ok(());
        }
    }
    if let Selection::Observed(slots, stats) = selection {
        let paths = Paths::default();
        for (slots, stats) in slots.chunks(PAGE).zip(stats.chunks(PAGE)) {
            consume(FactsPage { slots, stats, paths: &paths, range: 0..0 })?;
        }
        return Ok(());
    }
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    let fd = open(root, scan::flags() | OFlags::DIRECTORY, Mode::empty())
        .map_err(|e| Error::io("open worktree", root, e.into()))?;
    let sparse = crate::tracked::sparse(image, &fd)?;
    let mut slots = Vec::new();
    // Borrow validated names from the image, without decoding stat or IDs.
    // Listing still needs every name to distinguish untracked entries.
    if let Selection::All(mode) = selection
        && mode != Untracked::No
    {
        let dirs = crate::tracked::Directory::build(image.slots().map(|slot| image.path(slot)), sparse)?;
        let result = scan::listing(repo, image, mode, dirs, fd, vec![None; image.len()], None)?;
        let paths = &result.untracked;
        let mut ordinals = image.slots();
        for stats in result.tracked.chunks(PAGE) {
            slots.clear();
            slots.extend(ordinals.by_ref().take(stats.len()));
            consume(FactsPage { slots: &slots, stats, paths, range: 0..0 })?;
        }
        for start in (0..paths.len()).step_by(PAGE) {
            consume(FactsPage { slots: &[], stats: &[], paths, range: start..(start + PAGE).min(paths.len()) })?;
        }
        return Ok(());
    }
    let mut stats = Vec::new();
    let paths = Paths::default();
    let mut emit = |part: &[Slot]| {
        stats.resize(part.len(), None);
        {
            let _phase = fori_core::trace::region("worktree", "probe-page");
            let workers = scan_workers(&repo.layout, part.len());
            let jobs = if cfg!(target_os = "linux") && matches!(selection, Selection::All(Untracked::No)) {
                // Full tracked pages saturate metadata lookup before sixteen
                // workers; the wider budget adds CPU without useful overlap.
                workers.jobs.min(8)
            } else {
                workers.jobs
            };
            probe(image, &fd, part, &mut stats, jobs)?;
        }
        consume(FactsPage { slots: part, stats: &stats, paths: &paths, range: 0..0 })
    };
    match selection {
        Selection::Observed(..) => unreachable!(),
        Selection::Slots(selected) => {
            for part in selected.chunks(PAGE) {
                emit(part)?
            }
        }
        Selection::All(_) => {
            let mut iter = image.slots();
            while iter.len() != 0 {
                slots.clear();
                slots.extend(iter.by_ref().take(PAGE));
                emit(&slots)?
            }
        }
    }
    Ok(())
}
