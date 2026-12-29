//! Same-second index writes can make every clean sibling require a read.
//! Only speculate on plain, small files: a filter must still run once, in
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
) -> Option<Vec<bool>> {
    // One metadata probe and one full file read per candidate. Limit the
    // fan-out even for very large checkouts, since these reads also hash.
    let jobs = fori_core::file_threads(checks.len().saturating_mul(2)).min(4);
    if jobs < 2 {
        return None;
    }
    let mut matches = vec![false; checks.len()];
    let run = |offset: usize, out: &mut [bool]| -> Result<bool> {
        let mut cleaner = Cleaner::new(repo, index)?;
        let mut data = Vec::new();
        let Some(batch) = checks.get(offset..) else { return Ok(false) };
        for (item, matched) in batch.iter().zip(out) {
            let (slot, scanned) = known(item);
            let entry = index.entry(slot)?;
            if entry.mode & 0o170000 != 0o100000 || entry.stat.size > 64 * 1024 || entry.flags.skip_worktree {
                return Ok(false);
            }
            let file = match scanned {
                Some(file) => file,
                None => {
                    let Some(file) = cleaner.stat_cached(entry.path)? else { return Ok(false) };
                    file
                }
            };
            if entry.stat.compare(entry.mode, &file.stat, file.mode, policy, true, false) != Comparison::Clean
                || cleaner.would_convert(entry.path)?
            {
                return Ok(false);
            }
            let leaf = cleaner.parent(entry.path)?;
            let actual = stable_read(cleaner.fd()?, leaf, entry.path, &file, &mut data, false)?;
            if actual != file {
                return Ok(false);
            }
            *matched = hash_object::<H>(ObjectKind::Blob, &data)? == entry.id;
        }
        Ok(true)
    };
    split(&run, jobs, 0, &mut matches).ok()?.then_some(matches)
}

fn split(
    run: &(impl Fn(usize, &mut [bool]) -> Result<bool> + Sync),
    jobs: usize,
    start: usize,
    out: &mut [bool],
) -> Result<bool> {
    if jobs == 1 {
        return run(start, out);
    }
    let left = jobs / 2;
    let mid = out.len() / jobs * left;
    let (a, b) = out.split_at_mut(mid);
    let (first, second) =
        crate::tracked::split(|| split(run, left, start, a), || split(run, jobs - left, start + mid, b))?;
    Ok(first && second)
}
