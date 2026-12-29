//! Refreshing the index with threads. Ported from preload-index.c.
//!
//! Copyright (C) 2008 Linus Torvalds

use crate::parse::git_env_bool;
use crate::pathspec::Pathspec;
use crate::pathspec::ce_path_match;
use crate::progress::start_delayed_progress;
use crate::read_cache::*;
use crate::repository::Repository;
use crate::symlinks::CacheDef;
use crate::trace::performance_enter;
use crate::trace2;
use crate::wrapper::lstat;
use std::ops::Range;
use std::sync::mpsc::channel;
use std::thread::{Builder, scope};

/// Mostly randomly chosen maximum thread counts: we cap the parallelism to 20
/// threads, and we want to have at least 500 lstat's per thread for it to be
/// worth starting a thread.
const MAX_PARALLEL: usize = 20;
const THREAD_COST: usize = 500;

/// `struct thread_data`
struct ThreadData<'a> {
    entries: UnchangedEntries<'a>,
    config: MatchConfig,
    timestamp: CacheTime,
    /// The entries that match the pathspec, if there is one.
    matched: Option<&'a [bool]>,
}

pub(crate) fn preload_skip(ce: &CacheEntry) -> bool {
    ce.stage() != 0 || ce.is_gitlink() || ce.uptodate() || ce.skip_worktree() || ce.has(CE_FSMONITOR_VALID)
}

/// Returns the entries that match their files, and the number of calls of
/// `lstat()`. Finished entries are counted to `progress`.
fn preload_thread(p: &ThreadData<'_>, range: Range<usize>, progress: Option<impl Fn(u64)>) -> (Vec<usize>, i64) {
    let mut cache = CacheDef::default();
    let (mut valid, mut nr_lstat) = (Vec::new(), 0);
    let (mut nr, mut last_nr) = (range.len(), range.len());
    for i in range {
        let ce = p.entries.get(i);
        let left = nr;
        nr -= 1;
        if preload_skip(ce) {
            continue;
        }
        if let Some(progress) = progress.as_ref().filter(|_| left & 31 == 0) {
            progress((last_nr - left) as u64);
            last_nr = left;
        }
        if p.matched.is_some_and(|matched| !matched[i]) || cache.has_symlink_leading_path(ce.name()) {
            continue;
        }
        nr_lstat += 1;
        let Some(st) = lstat(ce.name()) else { continue };
        // ie_match_stat() with CE_MATCH_RACY_IS_DIRTY|CE_MATCH_IGNORE_FSMONITOR
        if ce.has(CE_VALID)
            || (!ce.intent_to_add()
                && p.config.match_stat(ce, &st) == 0
                && !p.config.is_racy_stat(p.timestamp, &ce.stat_data.get()))
        {
            valid.push(i);
        }
    }
    if let Some(progress) = progress {
        progress(last_nr as u64);
    }
    (valid, nr_lstat)
}

fn apply_valid(entries: &[CeRef], valid: Vec<usize>, mark: impl Fn(&CacheEntry)) {
    for i in valid {
        entries[i].mark_uptodate();
        mark(&entries[i]);
    }
}

#[cfg(kani)]
pub(crate) fn worker_for_proof(entries: UnchangedEntries<'_>, matched: &[bool]) -> (Vec<usize>, i64) {
    let data = ThreadData {
        entries,
        config: MatchConfig::for_proof(),
        timestamp: CacheTime { sec: 1, nsec: 0 },
        matched: Some(matched),
    };
    preload_thread(&data, 0..2, None::<fn(u64)>)
}

#[cfg(kani)]
pub(crate) fn apply_for_proof(entries: &[CeRef], valid: Vec<usize>) {
    apply_valid(entries, valid, |_| {});
}

impl IndexState {
    /// `preload_index()`: marks the entries that match their files as up to date.
    ///
    /// In C the threads also match the pathspec and change the entries.
    pub fn preload(&self, pathspec: Option<&Pathspec>, refresh_flags: u32) {
        if self.repo.config_get_bool("core.preloadindex") == Some(false) {
            return;
        }
        let nr = self.nr();
        let mut threads = nr / THREAD_COST;
        if nr > 1 && threads < 2 && git_env_bool("GIT_TEST_PRELOAD_INDEX", false) {
            threads = 2;
        }
        if threads < 2 {
            return;
        }

        trace2::region_enter("index", "preload", None);
        performance_enter();
        let threads = threads.min(MAX_PARALLEL);
        let work = nr.div_ceil(threads);
        let entries = self.entries().to_vec();
        let matched: Option<Vec<bool>> = pathspec
            .filter(|ps| !ps.items.is_empty())
            .map(|ps| entries.iter().map(|ce| ce_path_match(self, ce, ps, None) != 0).collect());
        // SAFETY: isatty() only inspects the descriptor.
        let show_progress = refresh_flags & REFRESH_PROGRESS != 0 && unsafe { libc::isatty(2) } != 0;
        let mut pd = show_progress.then(|| start_delayed_progress(self.repo, tr!("Refreshing index"), nr as u64));

        let data = ThreadData {
            // SAFETY: this thread only waits until the others have finished, and
            // they do not change entries.
            entries: unsafe { UnchangedEntries::new(&entries) },
            config: MatchConfig::current(),
            timestamp: self.timestamp.get(),
            matched: matched.as_deref(),
        };
        let data = &data;
        let (valid, sum_lstat) = scope(|s| {
            let (sender, receiver) = channel();
            let handles: Vec<_> = (0..nr)
                .step_by(work)
                .map(|start| {
                    let progress = pd.as_ref().map(|_| {
                        let sender = sender.clone();
                        move |done| {
                            let _ = sender.send(done);
                        }
                    });
                    Builder::new()
                        .spawn_scoped(s, move || preload_thread(data, start..nr.min(start + work), progress))
                        .unwrap_or_else(|e| die!("unable to create threaded lstat: {}", crate::usage::io_strerror(&e)))
                })
                .collect();
            drop(sender);
            if let Some(pd) = &mut pd {
                let mut n = 0;
                for done in receiver {
                    n += done;
                    pd.display(n);
                }
            }
            let (mut valid, mut sum_lstat) = (Vec::new(), 0);
            for handle in handles {
                let (part, nr_lstat) = handle.join().unwrap_or_else(|_| die!("unable to join threaded lstat"));
                valid.extend(part);
                sum_lstat += nr_lstat;
            }
            (valid, sum_lstat)
        });
        apply_valid(&entries, valid, |ce| self.mark_fsmonitor_valid(ce));
        if let Some(pd) = pd {
            pd.stop();
        }

        trace_performance_leave!("preload index");
        trace2::data_intmax("index", None, "preload/sum_lstat", sum_lstat);
        trace2::region_leave("index", "preload", None);
    }
}

impl Repository {
    /// `repo_read_index_preload()`: returns the number of entries.
    pub fn read_index_preload(&'static self, pathspec: Option<&Pathspec>, refresh_flags: u32) -> usize {
        let retval = self.read_index();
        self.index().preload(pathspec, refresh_flags);
        retval
    }
}
