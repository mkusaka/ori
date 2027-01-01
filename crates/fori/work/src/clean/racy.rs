//! Same-second index writes can make every clean sibling require a read.
//! Only speculate on plain files of moderate size: a filter must still run once, in
//! index order, and worker failures must not change the serial diagnostic.
use super::{Cleaner, FileStat, stable_read};
use fori_core::{HashKind, ObjectKind, Result, hash_object};
use fori_index::{Comparison, Image, Slot, StatOptions};
use fori_repo::Repository;

/// Return content matches in input order, or None to use the ordinary
/// conversion-aware path. `known` may supply the stat from a prior scan.
pub fn compare_racy<H: HashKind, T: Sync>(
    repo: &Repository,
    index: &Image<H>,
    policy: StatOptions,
    checks: &[T],
    known: fn(&T) -> (Slot, Option<FileStat>),
    observing: bool,
) -> Option<Vec<bool>> {
    // One metadata probe and one full file read per candidate. Limit the
    // fan-out even for very large checkouts, since these reads also hash.
    let mut ends = Vec::with_capacity(checks.len());
    let mut bytes = 0;
    for item in checks {
        let entry = index.entry(known(item).0).ok()?;
        if entry.mode & 0o170000 != 0o100000 || entry.stat.size > 4 << 20 || entry.flags.skip_worktree {
            return None;
        }
        // A small file costs its system calls, about as much as hashing this many bytes.
        bytes += u64::from(entry.stat.size) + 4096;
        ends.push(bytes);
    }
    let jobs = fori_core::file_threads(checks.len().saturating_mul(2))
        .max(fori_core::threads((bytes >> 20).min(4) as usize))
        .min(4);
    if jobs < 2 {
        return None;
    }
    // As for the scan, only one linked worktree at a time uses helpers.
    #[cfg(target_os = "macos")]
    let company = crate::tracked::scan_workers(&repo.layout, checks.len().saturating_mul(2));
    #[cfg(target_os = "macos")]
    let jobs = if observing && repo.layout.git_dir != repo.layout.common_dir { jobs.min(company.jobs) } else { jobs };
    let mut matches = vec![false; checks.len()];
    let run = |offset: usize, out: &mut [bool]| -> Result<bool> {
        let mut cleaner = Cleaner::new(repo, index)?;
        let mut data = Vec::new();
        let Some(batch) = checks.get(offset..) else { return Ok(false) };
        for (item, matched) in batch.iter().zip(out) {
            let (slot, scanned) = known(item);
            let entry = index.entry(slot)?;
            // The descriptor supplies the stat; an earlier one by name would only repeat it.
            let clean = |file: &FileStat| {
                scanned.is_none_or(|scanned| scanned == *file)
                    && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, true, false) == Comparison::Clean
            };
            let leaf = cleaner.parent(entry.path)?;
            if cleaner.converts(entry.path)
                || !read_stable(&mut cleaner, leaf, entry.path, entry.mode, clean, &mut data, observing)?
            {
                return Ok(false);
            }
            *matched = hash_object::<H>(ObjectKind::Blob, &data)? == entry.id;
        }
        Ok(true)
    };
    split(&run, jobs, 0, &ends, &mut matches).ok()?.then_some(matches)
}

fn read_stable<H: HashKind>(
    cleaner: &mut Cleaner<'_, H>,
    leaf: &[u8],
    name: &[u8],
    mode: u32,
    accept: impl Fn(&FileStat) -> bool,
    out: &mut Vec<u8>,
    observing: bool,
) -> Result<bool> {
    let fd = cleaner.fd()?;
    #[cfg(target_os = "macos")]
    if observing
        && !cleaner.base.is_empty()
        && let Some(flags) = crate::scan::nofollow_any()
    {
        let root = &cleaner.dirs.first().ok_or_else(|| fori_core::Error::invalid("missing worktree directory"))?.fd;
        // This checks both the open file's full identity and its reachability
        // through the current tree, without following any replaced parent.
        super::stable_read_checked(fd, leaf, name, mode, accept, out, || rustix::fs::statat(root, name, flags))?;
        return Ok(true);
    }
    let stat = stable_read(fd, leaf, name, mode, accept, out)?;
    Ok(!observing || cleaner.rooted(name, stat)?)
}

fn split(
    run: &(impl Fn(usize, &mut [bool]) -> Result<bool> + Sync),
    jobs: usize,
    start: usize,
    ends: &[u64],
    out: &mut [bool],
) -> Result<bool> {
    if jobs == 1 {
        return run(start, out);
    }
    let left = jobs / 2;
    // Divide the bytes, not the files: a few large ones can outweigh all others.
    let (Some(first), Some(last)) = (ends.first(), ends.last()) else { return Ok(true) };
    let goal = first + (last - first) / jobs as u64 * left as u64;
    let mid = ends.partition_point(|&end| end <= goal);
    let (a, b) = out.split_at_mut(mid);
    let (x, y) = ends.split_at(mid);
    let (first, second) =
        crate::tracked::split(|| split(run, left, start, x, a), || split(run, jobs - left, start + mid, y, b))?;
    Ok(first && second)
}
