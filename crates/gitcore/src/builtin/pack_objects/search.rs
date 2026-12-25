//! The search for deltas, which several threads can do.

use super::Packer;
use crate::delta_islands::DeltaIslands;
use crate::diff_delta::DeltaIndex;
use crate::git_zlib::deflate_buffer;
use crate::object::ObjectType;
use crate::odb::{disable_obj_read_lock, enable_obj_read_lock};
use crate::pack_objects::{OE_Z_DELTA_BITS, PackingData};
use crate::progress::{Progress, start_progress};
use crate::qsort::qsort_by;
use crate::usage::io_strerror;
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};

/// `struct unpacked`: an object in the window.
#[derive(Default)]
struct Unpacked {
    entry: Option<usize>,
    data: Option<Rc<Vec<u8>>>,
    index: Option<DeltaIndex<Rc<Vec<u8>>>>,
    depth: u32,
}

/// The best delta of an object. In C, the threads store it in the entry, which no
/// other thread looks at.
struct Delta {
    entry: usize,
    base: usize,
    size: usize,
    /// Compressed if `z_size` is set.
    data: Option<Vec<u8>>,
    z_size: u32,
}

/// `struct thread_params`: a segment of the list of objects or regions.
#[derive(Clone, Copy)]
struct Segment {
    /// The first item that has not been processed yet.
    next: usize,
    remaining: usize,
    working: bool,
    data_ready: bool,
}

/// What is protected by `progress_mutex`.
struct State {
    progress: Option<Progress>,
    processed: u32,
    segments: Vec<Segment>,
}

struct Search<'a> {
    to_pack: &'a PackingData,
    islands: Option<&'a DeltaIslands>,
    reuse_delta: bool,
    /// Whether to compress the deltas that are cached.
    compress: bool,
    compression_level: i32,
    window_memory_limit: u64,
    max_delta_cache_size: usize,
    cache_max_small_delta_size: u64,
    rawsz: usize,
    /// `delta_cache_size`, which is protected by `cache_mutex`
    cache_size: Mutex<usize>,
    state: Mutex<State>,
    progress_cond: Condvar,
}

// SAFETY: the threads use the repository and its packs, which are behind
// `to_pack`, only while they hold the lock of the object database
// (`PackingData::lock()`), and the main thread waits for them in the meantime.
// Nothing else that is reachable from here can be changed without a mutex.
unsafe impl Sync for Search<'_> {}

fn warn_once(warned: &AtomicBool, warning: impl FnOnce()) {
    if !warned.swap(true, Relaxed) {
        warning();
    }
}

impl Search<'_> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn delta_cacheable(&self, cache_size: usize, src_size: usize, trg_size: usize, delta_size: usize) -> bool {
        if self.max_delta_cache_size != 0 && cache_size + delta_size > self.max_delta_cache_size {
            return false;
        }
        // cache delta, if objects are large enough compared to delta size
        (delta_size as u64) < self.cache_max_small_delta_size
            || (src_size >> 20) + (trg_size >> 21) > (delta_size >> 10)
    }

    /// Reads an object of the window, unless that has been done.
    fn load(&self, n: &mut Unpacked, e: usize, size: usize, mem_usage: &mut usize) -> bool {
        if n.data.is_some() {
            return true;
        }
        let oid = &self.to_pack.objects[e].idx.oid;
        self.to_pack.lock();
        let data = self.to_pack.repo.objects().read_object(oid);
        self.to_pack.unlock();
        let Some((_, data)) = data else { return false };
        if data.len() != size {
            die!("object {} inconsistent object length ({} vs {})", oid, data.len(), size);
        }
        *mem_usage += size;
        n.data = Some(Rc::new(data));
        true
    }

    /// Returns `None` if there is no point in trying other objects.
    fn try_delta(
        &self,
        trg: &mut Unpacked,
        best: &mut Option<Delta>,
        src: &mut Unpacked,
        max_depth: u32,
        mem_usage: &mut usize,
    ) -> Option<bool> {
        static WARNED_BASE: AtomicBool = AtomicBool::new(false);
        static WARNED_INDEX: AtomicBool = AtomicBool::new(false);
        let to_pack = self.to_pack;
        let (trg_e, src_e) = (trg.entry.expect("it is in use"), src.entry.expect("it is in use"));
        let (trg_entry, src_entry) = (&to_pack.objects[trg_e], &to_pack.objects[src_e]);

        // Don't bother doing diffs between different types
        if trg_entry.type_ != src_entry.type_ {
            return None;
        }

        // We do not bother to try a delta that we discarded on an
        // earlier try, but only when reusing delta data.  Note that
        // src_entry that is marked as the preferred_base should always
        // be considered, as even if we produce a suboptimal delta against
        // it, we will still save the transfer cost, as we already know
        // the other side has it and we won't send src_entry at all.
        if self.reuse_delta
            && let (Some(trg_pack), Some(src_pack)) = (to_pack.in_pack(trg_e), to_pack.in_pack(src_e))
            && std::ptr::eq(trg_pack, src_pack)
            && !src_entry.preferred_base
            && !matches!(trg_entry.in_pack_type, ObjectType::RefDelta | ObjectType::OfsDelta)
        {
            return Some(false);
        }

        // Let's not bust the allowed depth.
        if src.depth >= max_depth {
            return Some(false);
        }

        // Now some size filtering heuristics.
        let trg_size = to_pack.size(trg_e);
        let (max_size, ref_depth) = match best {
            None => ((trg_size / 2).wrapping_sub(self.rawsz), 1),
            Some(best) => (best.size, trg.depth),
        };
        let max_size = (max_size as u64).wrapping_mul(u64::from(max_depth - src.depth))
            / u64::from(max_depth.wrapping_sub(ref_depth).wrapping_add(1));
        let max_size = max_size as usize;
        if max_size == 0 {
            return Some(false);
        }
        let src_size = to_pack.size(src_e);
        if trg_size.saturating_sub(src_size) >= max_size || trg_size < src_size / 32 {
            return Some(false);
        }

        if !super::in_same_island(self.islands, &trg_entry.idx.oid, &src_entry.idx.oid) {
            return Some(false);
        }

        // Load data if not already done
        if !self.load(trg, trg_e, trg_size, mem_usage) {
            die!("object {} cannot be read", trg_entry.idx.oid);
        }
        if !self.load(src, src_e, src_size, mem_usage) {
            if src_entry.preferred_base {
                // Those objects are not included in the
                // resulting pack.  Be resilient and ignore
                // them if they can't be read, in case the
                // pack could be created nevertheless.
                warn_once(&WARNED_BASE, || warning!("object {} cannot be read", src_entry.idx.oid));
                return Some(false);
            }
            die!("object {} cannot be read", src_entry.idx.oid);
        }
        if src.index.is_none() {
            src.index = src.data.clone().and_then(DeltaIndex::new);
            let Some(index) = &src.index else {
                warn_once(&WARNED_INDEX, || warning!("suboptimal pack - out of memory"));
                return Some(false);
            };
            *mem_usage += index.memsize();
        }

        let (Some(index), Some(data)) = (&src.index, &trg.data) else { BUG!("the objects have been loaded") };
        let Some(delta) = index.create_delta(data, max_size) else { return Some(false) };
        let size = delta.len();

        // Prefer only shallower same-sized deltas.
        if best.as_ref().is_some_and(|best| size == best.size && src.depth + 1 >= trg.depth) {
            return Some(false);
        }

        let mut cache_size = self.cache_size.lock().unwrap();
        if let Some(best) = best.take().filter(|best| best.data.is_some()) {
            *cache_size -= best.size;
        }
        let cacheable = self.delta_cacheable(*cache_size, src_size, trg_size, size);
        if cacheable {
            *cache_size += size;
        }
        drop(cache_size);

        *best = Some(Delta { entry: trg_e, base: src_e, size, data: cacheable.then_some(delta), z_size: 0 });
        trg.depth = src.depth + 1;
        Some(true)
    }

    fn free_unpacked(&self, n: &mut Unpacked) -> usize {
        let n = std::mem::take(n);
        n.index.map_or(0, |index| index.memsize()) + n.data.map_or(0, |data| data.len())
    }

    /// `next` returns the next object of the list.
    fn find_deltas(
        &self,
        next: &mut dyn FnMut(&mut State) -> Option<usize>,
        window: usize,
        depth: i32,
        found: &mut Vec<Delta>,
    ) {
        let to_pack = self.to_pack;
        // More than all objects would never be used.
        let window = window.min(to_pack.objects.len() + 1);
        let mut array: Vec<Unpacked> = std::iter::repeat_with(Unpacked::default).take(window).collect();
        let (mut idx, mut count, mut mem_usage) = (0, 0, 0);

        loop {
            let entry = {
                let state = &mut *self.state();
                let Some(entry) = next(state) else { break };
                if !to_pack.objects[entry].preferred_base {
                    state.processed += 1;
                    if let Some(progress) = &mut state.progress {
                        progress.display(u64::from(state.processed));
                    }
                }
                entry
            };

            mem_usage -= self.free_unpacked(&mut array[idx]);
            array[idx].entry = Some(entry);

            while self.window_memory_limit != 0 && mem_usage as u64 > self.window_memory_limit && count > 1 {
                let tail = (idx + window - count) % window;
                mem_usage -= self.free_unpacked(&mut array[tail]);
                count -= 1;
            }

            // If the current object is at pack edge, take the depth the
            // objects that depend on the current object into account
            // otherwise they would become too deep.
            let mut max_depth = depth;
            if to_pack.objects[entry].delta_child_idx != 0 {
                max_depth -= check_delta_limit(to_pack, entry, 0);
            }

            // We do not compute delta to *create* objects we are not
            // going to pack.
            if !to_pack.objects[entry].preferred_base && max_depth > 0 {
                let mut n = std::mem::take(&mut array[idx]);
                let (mut best, mut best_base) = (None, 0);
                for j in (1..window).rev() {
                    let other_idx = (idx + j) % window;
                    let m = &mut array[other_idx];
                    if m.entry.is_none() {
                        break;
                    }
                    match self.try_delta(&mut n, &mut best, m, max_depth as u32, &mut mem_usage) {
                        None => break,
                        Some(true) => best_base = other_idx,
                        Some(false) => {}
                    }
                }
                let n_depth = n.depth;
                array[idx] = n;

                if let Some(mut delta) = best {
                    // If we decided to cache the delta data, then it is best
                    // to compress it right away.  First because we have to do
                    // it anyway, and doing it here while we're threaded will
                    // save a lot of time in the non threaded write phase,
                    // as well as allow for caching more deltas within
                    // the same cache size limit.
                    // ...
                    // But only if not writing to stdout, since in that case
                    // the network is most likely throttling writes anyway,
                    // and therefore it is best to go to the write phase ASAP
                    // instead, as we can afford spending more time compressing
                    // between writes at that moment.
                    if self.compress
                        && let Some(data) = delta.data.take()
                    {
                        let data = deflate_buffer(&data, self.compression_level);
                        if data.len() < 1 << OE_Z_DELTA_BITS {
                            delta.z_size = data.len() as u32;
                            let mut cache_size = self.cache_size.lock().unwrap();
                            *cache_size = *cache_size - delta.size + data.len();
                            delta.data = Some(data);
                        }
                    }
                    found.push(delta);

                    // if we made n a delta, and if n is already at max
                    // depth, leaving it in the window is pointless.  we
                    // should evict it first.
                    if max_depth as u32 <= n_depth {
                        continue;
                    }

                    // Move the best delta base up in the window, after the
                    // currently deltified object, to keep it longer.  It will
                    // be the first base object to be attempted next.
                    let dist = (window + idx - best_base) % window;
                    for i in best_base..best_base + dist {
                        array.swap(i % window, (i + 1) % window);
                    }
                }
            }

            idx += 1;
            if count + 1 < window {
                count += 1;
            }
            if idx >= window {
                idx = 0;
            }
        }
    }

    /// The main object list is split into smaller lists, each is handed to
    /// one worker.
    ///
    /// The main thread waits on the condition that (at least) one of the workers
    /// has stopped working (which is indicated in the .working member of
    /// [`Segment`]).
    ///
    /// When a work thread has completed its work, it sets .working to false and
    /// signals the main thread and waits on the condition that .data_ready
    /// becomes true.
    ///
    /// The main thread steals half of the work from the worker that has
    /// most work left to hand it to the idle worker.
    ///
    /// `same_path` tells whether an item has the same path as the one before it.
    /// `work` processes the segment of a worker.
    fn run(
        &self,
        threads: usize,
        window: usize,
        same_path: &dyn Fn(usize) -> bool,
        work: &(dyn Fn(usize, &mut Vec<Delta>) + Sync),
    ) -> Vec<Delta> {
        let ready: Vec<Condvar> = std::iter::repeat_with(Condvar::new).take(threads).collect();
        let worker = |i: usize| {
            let mut found = Vec::new();
            while self.state().segments[i].remaining != 0 {
                work(i, &mut found);
                let mut state = self.state();
                state.segments[i].working = false;
                self.progress_cond.notify_one();

                // The main thread may have set this before we get here.
                while !state.segments[i].data_ready {
                    state = ready[i].wait(state).unwrap();
                }
                state.segments[i].data_ready = false;
            }
            // leave .working set so that this doesn't get more work assigned
            found
        };

        enable_obj_read_lock();
        let found = std::thread::scope(|s| {
            // Start work threads.
            let mut handles = Vec::new();
            for i in 0..threads {
                if self.state().segments[i].remaining == 0 {
                    continue;
                }
                match std::thread::Builder::new().spawn_scoped(s, move || worker(i)) {
                    Ok(handle) => handles.push(handle),
                    Err(err) => {
                        die!("unable to create thread: {}", io_strerror(&err))
                    }
                }
            }

            // Now let's wait for work completion.  Each time a thread is done
            // with its work, we steal half of the remaining work from the
            // thread with the largest number of unprocessed objects and give
            // it to that newly idle thread.  This ensure good load balancing
            // until the remaining object list segments are simply too short
            // to be worth splitting anymore.
            let mut active_threads = handles.len();
            while active_threads != 0 {
                let mut state = self.state();
                let target = loop {
                    match state.segments.iter().position(|segment| !segment.working) {
                        Some(target) => break target,
                        None => state = self.progress_cond.wait(state).unwrap(),
                    }
                };

                let mut victim: Option<&mut Segment> = None;
                for segment in &mut state.segments {
                    if segment.remaining > 2 * window
                        && victim.as_ref().is_none_or(|victim| victim.remaining < segment.remaining)
                    {
                        victim = Some(segment);
                    }
                }
                let (mut next, mut sub_size) = (0, 0);
                if let Some(victim) = victim {
                    let end = victim.next + victim.remaining;
                    sub_size = victim.remaining / 2;
                    while sub_size != 0 && same_path(end - sub_size) {
                        sub_size -= 1;
                    }
                    if sub_size == 0 {
                        // It is possible for some "paths" to have
                        // so many objects that no hash boundary
                        // might be found.  Let's just steal the
                        // exact half in that case.
                        sub_size = victim.remaining / 2;
                    }
                    next = end - sub_size;
                    victim.remaining -= sub_size;
                }
                state.segments[target] = Segment { next, remaining: sub_size, working: true, data_ready: true };
                drop(state);
                ready[target].notify_one();
                if sub_size == 0 {
                    active_threads -= 1;
                }
            }
            let mut found = Vec::new();
            for handle in handles {
                match handle.join() {
                    Ok(more) => found.extend(more),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            found
        });
        disable_obj_read_lock();
        found
    }
}

/// Splits `nr` items into segments.
fn partition(nr: usize, threads: usize, min: usize, same_path: &dyn Fn(usize) -> bool) -> Vec<Segment> {
    let mut start = 0;
    (0..threads)
        .map(|i| {
            let mut sub_size = (nr - start) / (threads - i);
            // don't use too small segments or no deltas will be found
            if sub_size < min && i + 1 < threads {
                sub_size = 0;
            }
            // try to split chunks on "path" boundaries
            while sub_size != 0 && start + sub_size < nr && same_path(start + sub_size) {
                sub_size += 1;
            }
            let segment = Segment { next: start, remaining: sub_size, working: true, data_ready: false };
            start += sub_size;
            segment
        })
        .collect()
}

fn check_delta_limit(to_pack: &PackingData, me: usize, n: i32) -> i32 {
    let mut m = n;
    let mut child = to_pack.objects[me].delta_child_idx;
    while child != 0 {
        let c = child as usize - 1;
        m = m.max(check_delta_limit(to_pack, c, n + 1));
        child = to_pack.objects[c].delta_sibling_idx;
    }
    m
}

fn should_attempt_deltas(to_pack: &PackingData, e: usize) -> bool {
    let entry = &to_pack.objects[e];
    // A delta happens if we decided to reuse existing
    // delta from a pack. "reuse_delta &&" is implied.
    if entry.delta_idx != 0 || entry.type_.is_none() || to_pack.size_less_than(e, 50) {
        return false;
    }
    !entry.no_try_delta
}

/// We search for deltas in a list sorted by type, by filename hash, and then
/// by size, so that we see progressively smaller and smaller files.
/// That's because we prefer deltas to be from the bigger file
/// to the smaller -- deletes are potentially cheaper, but perhaps
/// more importantly, the bigger file is likely the more recent
/// one.  The deepest deltas are therefore the oldest objects which are
/// less susceptible to be accessed often.
fn type_size_sort(to_pack: &PackingData, islands: Option<&DeltaIslands>, list: &mut [usize]) {
    let ty = |e: usize| to_pack.objects[e].type_.map_or(-1, |ty| ty as i32);
    let compare = |a: usize, b: usize| {
        let (x, y) = (&to_pack.objects[a], &to_pack.objects[b]);
        ty(b)
            .cmp(&ty(a))
            .then_with(|| y.hash.cmp(&x.hash))
            .then_with(|| y.preferred_base.cmp(&x.preferred_base))
            .then_with(|| islands.map_or(Ordering::Equal, |islands| islands.delta_cmp(&x.idx.oid, &y.idx.oid)))
            .then_with(|| to_pack.size(b).cmp(&to_pack.size(a)))
            .then_with(|| a.cmp(&b)) // newest first
    };
    // Of two objects whose islands are different sets the first comes first, in either
    // order: the result depends on the algorithm.
    if islands.is_some() {
        qsort_by(list, |&a, &b| compare(a, b));
    } else {
        list.sort_unstable_by(|&a, &b| compare(a, b));
    }
}

impl Packer {
    /// Runs a search in `segments`, and stores the deltas that were found.
    fn search(
        &mut self,
        progress: Option<Progress>,
        segments: Vec<Segment>,
        run: impl FnOnce(&Search<'_>) -> Vec<Delta>,
    ) -> (u32, Option<Progress>) {
        let search = Search {
            to_pack: &self.to_pack,
            islands: self.islands.as_ref(),
            reuse_delta: self.opt.reuse_delta,
            compress: !self.opt.pack_to_stdout,
            compression_level: self.r.cfg().pack_compression_level.get(),
            window_memory_limit: self.opt.window_memory_limit,
            max_delta_cache_size: self.opt.max_delta_cache_size,
            cache_max_small_delta_size: self.opt.cache_max_small_delta_size,
            rawsz: self.r.hash_algo().rawsz(),
            cache_size: Mutex::new(self.delta_cache_size),
            state: Mutex::new(State { progress, processed: 0, segments }),
            progress_cond: Condvar::new(),
        };
        let found = run(&search);
        let cache_size = search.cache_size.into_inner().unwrap();
        let State { progress, processed, .. } = search.state.into_inner().unwrap();
        self.delta_cache_size = cache_size;
        for delta in found {
            self.to_pack.set_delta(delta.entry, Some(delta.base));
            self.to_pack.set_delta_size(delta.entry, delta.size);
            let entry = &mut self.to_pack.objects[delta.entry];
            entry.delta_data = delta.data.map(Vec::into_boxed_slice);
            entry.z_delta_size = delta.z_size;
        }
        (processed, progress)
    }

    /// `ll_find_deltas()`: returns how many objects were processed.
    fn ll_find_deltas(&mut self, list: &[usize], window: usize, progress: Option<Progress>) -> u32 {
        let (depth, threads) = (self.opt.depth, self.opt.threads.max(1) as usize);
        if threads > 1 && self.opt.progress > i32::from(self.opt.pack_to_stdout) {
            eprintf_ln!("{}", tr!("Delta compression using up to {} threads", threads));
        }
        let hashes: Vec<u32> = list.iter().map(|&e| self.to_pack.objects[e].hash).collect();
        let same_path = |i: usize| hashes[i] != 0 && hashes[i] == hashes[i - 1];
        let segments = if threads > 1 {
            partition(list.len(), threads, 2 * window, &same_path)
        } else {
            partition(list.len(), 1, 0, &|_| false)
        };
        let (processed, progress) = self.search(progress, segments, |search| {
            let work = |i: usize, found: &mut Vec<Delta>| {
                let mut next = |state: &mut State| {
                    let segment = &mut state.segments[i];
                    segment.remaining = segment.remaining.checked_sub(1)?;
                    segment.next += 1;
                    Some(list[segment.next - 1])
                };
                search.find_deltas(&mut next, window, depth, found);
            };
            if threads > 1 {
                search.run(threads, window, &same_path, &work)
            } else {
                let mut found = Vec::new();
                work(0, &mut found);
                found
            }
        });
        if let Some(progress) = progress {
            progress.stop();
        }
        processed
    }

    /// `ll_find_deltas_by_region()`
    fn ll_find_deltas_by_region(&mut self) {
        let regions = std::mem::take(&mut self.to_pack.regions);
        let Some(last) = regions.last() else { return };
        let progress_nr = (last.start + last.nr) as u64;
        let (window, depth, threads) = (self.opt.window as usize, self.opt.depth, self.opt.threads.max(1) as usize);
        if threads > 1 && self.opt.progress > i32::from(self.opt.pack_to_stdout) {
            let line = trn!(
                threads as u64,
                "Path-based delta compression using up to {} thread",
                "Path-based delta compression using up to {} threads",
                threads
            );
            eprintf_ln!("{}", line);
        }
        let progress =
            (self.opt.progress != 0).then(|| start_progress(self.r, tr!("Compressing objects by path"), progress_nr));

        let segments = partition(regions.len(), threads, 0, &|_| false);
        let (_, progress) = self.search(progress, segments, |search| {
            let find_deltas_for_region = |i: usize, found: &mut Vec<Delta>| {
                let region = regions[i];
                let list = region.start..region.start + region.nr;
                let mut list: Vec<usize> = list.filter(|&e| should_attempt_deltas(search.to_pack, e)).collect();
                type_size_sort(search.to_pack, search.islands, &mut list);
                let mut list = list.into_iter();
                search.find_deltas(&mut |_| list.next(), window, depth, found);
            };
            let work = |i: usize, found: &mut Vec<Delta>| {
                loop {
                    let Segment { next, remaining, .. } = search.state().segments[i];
                    if remaining == 0 {
                        break;
                    }
                    find_deltas_for_region(next, found);
                    let segment = &mut search.state().segments[i];
                    segment.remaining -= 1;
                    segment.next += 1;
                }
            };
            if threads > 1 {
                search.run(threads, window, &|_| false, &work)
            } else {
                let mut found = Vec::new();
                work(0, &mut found);
                found
            }
        });
        if let Some(mut progress) = progress {
            progress.display(progress_nr);
            progress.stop();
        }
    }

    pub(super) fn prepare_deltas(&mut self) {
        if self.path_walk {
            self.ll_find_deltas_by_region();
        }

        let mut delta_list: Vec<usize> =
            (0..self.to_pack.objects.len()).filter(|&e| should_attempt_deltas(&self.to_pack, e)).collect();
        let nr_deltas = delta_list.iter().filter(|&&e| !self.to_pack.objects[e].preferred_base).count();
        if nr_deltas == 0 || delta_list.len() < 2 {
            return;
        }
        let progress =
            (self.opt.progress != 0).then(|| start_progress(self.r, tr!("Compressing objects"), nr_deltas as u64));
        type_size_sort(&self.to_pack, self.islands.as_ref(), &mut delta_list);
        if self.ll_find_deltas(&delta_list, self.opt.window as usize + 1, progress) as usize != nr_deltas {
            die!("inconsistency with delta count");
        }
    }
}
