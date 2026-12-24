//! Detection of renames and copies. Ported from diffcore-rename.c.
//!
//! Upstream replaces the source of a pair once it knows it. Pairs are shared
//! here, so a renamed pair is a new one, which takes the place of the old one
//! in the queue at the end.
//!
//! Copyright (C) 2005 Junio C Hamano

use crate::cstdlib::strtol;
use crate::diff::*;
use crate::diffcore::*;
use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFMT, S_IFREG};
use crate::object_file::hash_object_file;
use crate::progress::start_delayed_progress;
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::repository::Repository;
use crate::strmap::StrMap;
use crate::trace2;
use crate::wrapper::getenv;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

/// `enum dir_rename_relevance`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DirRenameRelevance {
    #[default]
    NotRelevant,
    RelevantForAncestor,
    RelevantForSelf,
}
use DirRenameRelevance::*;

/// `enum file_rename_relevance`: the reason(s) we want rename information for a
/// file
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileRenameRelevance {
    /// i.e. NOT relevant
    NoMore,
    Content,
    Location,
}

pub type RelevantSources = StrMap<FileRenameRelevance>;
pub type DirsRemoved = StrMap<DirRenameRelevance>;
/// old directory -> {new directory -> count}
pub type DirRenameCount = StrMap<StrMap<i32>>;
/// Known renames; `None` for a known delete.
pub type CachedPairs = StrMap<Option<Vec<u8>>>;

/// placeholder -- short, illegal directory
const UNKNOWN_DIR: &[u8] = b"/";

const NUM_CANDIDATE_PER_DST: usize = 4;

/// Rename/copy destination
struct RenameDst {
    p: Rc<DiffFilepair>,
    /// Position in the queue
    queue_index: usize,
    /// false -> just a create; true -> rename or copy
    is_rename: bool,
}

/// Rename/copy source
struct RenameSrc {
    p: Rc<DiffFilepair>,
    /// to remember the break score
    score: u16,
}

#[derive(Clone, Copy)]
struct DiffScore {
    /// index in the sources
    src: usize,
    /// index in the destinations; `None` if unused
    dst: Option<usize>,
    score: u16,
    name_score: bool,
}

/// The tables of sources and destinations.
struct Tables {
    repo: &'static Repository,
    dst: Vec<RenameDst>,
    src: Vec<RenameSrc>,
    /// Mapping from break source pathname to break destination index
    break_idx: Option<HashMap<Rc<[u8]>, usize>>,
}

fn is_regular(spec: &DiffFilespec) -> bool {
    spec.mode.get() & S_IFMT == S_IFREG
}

fn use_as_source(spec: &DiffFilespec) {
    spec.rename_used.set(spec.rename_used.get() + 1);
}

fn basename_same(src: &DiffFilespec, dst: &DiffFilespec) -> bool {
    let (src, dst) = (src.path(), dst.path());
    let (mut src_len, mut dst_len) = (src.len(), dst.len());
    while src_len > 0 && dst_len > 0 {
        src_len -= 1;
        dst_len -= 1;
        if src[src_len] != dst[dst_len] {
            return false;
        }
        if src[src_len] == b'/' {
            return true;
        }
    }
    (src_len == 0 || src[src_len - 1] == b'/') && (dst_len == 0 || dst[dst_len - 1] == b'/')
}

/// `src` points at a file that existed in the original tree (or
/// optionally a file in the destination tree) and `dst` points
/// at a newly created file. They may be quite similar, in which
/// case we want to say src is renamed to dst or src is copied into
/// dst, and then some edit has been applied to dst.
///
/// Compare them and return how similar they are, representing
/// the score as an integer between 0 and MAX_SCORE.
///
/// When there is an exact match, it is considered a better
/// match than anything else; the destination does not even
/// call into this function in that case.
fn estimate_similarity(
    r: &'static Repository,
    src: &DiffFilespec,
    dst: &DiffFilespec,
    minimum_score: i32,
    prefetch: Option<&dyn Fn()>,
) -> i32 {
    // We deal only with regular files. Symlink renames are handled
    // only when they are exact matches --- in other words, no edits
    // after renaming.
    if !is_regular(src) || !is_regular(dst) {
        return 0;
    }

    // Need to check that source and destination sizes are
    // filled in before comparing them.
    //
    // If we already have "cnt_data" filled in, we know it's
    // all good (avoid checking the size for zero, as that
    // is a possible size - we really should have a flag to
    // say whether the size is valid or not!)
    let populate = |spec: &DiffFilespec, check_size_only| {
        let options = PopulateOptions { check_size_only, missing_object_cb: prefetch, ..Default::default() };
        spec.cnt_data.borrow().is_some() || diff_populate_filespec(r, spec, &options)
    };
    if !populate(src, true) || !populate(dst, true) {
        return 0;
    }

    let (src_size, dst_size) = (src.size.get(), dst.size.get());
    let max_size = src_size.max(dst_size);
    let delta_size = max_size - src_size.min(dst_size);

    // We would not consider edits that change the file size so
    // drastically. delta_size must be smaller than
    // (MAX_SCORE-minimum_score)/MAX_SCORE * min(src->size, dst->size).
    //
    // Note that base_size == 0 case is handled here already
    // and the final score computation below would not have a
    // divide-by-zero issue.
    if max_size as f64 * (MAX_SCORE - f64::from(minimum_score)) < delta_size as f64 * MAX_SCORE {
        return 0;
    }
    if !populate(src, false) || !populate(dst, false) {
        return 0;
    }

    let (src_copied, _) = diffcore_count_changes(r, src, dst);

    // How similar are they?
    // what percentage of material in dst are from source?
    if dst.size.get() == 0 {
        0 // should not happen
    } else {
        (src_copied as f64 * MAX_SCORE / max_size as f64) as i32
    }
}

/// We sort the rename similarity matrix with the score, in descending
/// order (the most similar first).
fn score_compare(a: &DiffScore, b: &DiffScore) -> Ordering {
    // sink the unused ones to the bottom
    match (a.dst, b.dst) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        _ => b.score.cmp(&a.score).then(b.name_score.cmp(&a.name_score)),
    }
}

fn record_if_better(m: &mut [DiffScore], o: DiffScore) {
    // find the worst one
    let mut worst = 0;
    for i in 1..m.len() {
        if score_compare(&m[i], &m[worst]).is_gt() {
            worst = i;
        }
    }
    // is it better than the worst one?
    if score_compare(&m[worst], &o).is_gt() {
        m[worst] = o;
    }
}

/// The name to look up identical files by.
fn hash_filespec(r: &'static Repository, filespec: &DiffFilespec) -> ObjectId {
    if !filespec.oid_valid.get() && diff_populate_filespec(r, filespec, &PopulateOptions::default()) {
        filespec.oid.set(hash_object_file(r.hash_algo(), &filespec.data(), ObjectType::Blob));
    }
    filespec.oid.get()
}

impl Tables {
    fn register_rename_src(&mut self, p: &Rc<DiffFilepair>) {
        if p.broken_pair.get() {
            self.break_idx.get_or_insert_default().insert(p.one.path(), self.dst.len());
        }
        self.src.push(RenameSrc { p: p.clone(), score: p.score.get() });
    }

    fn locate_rename_dst(&self, p: &DiffFilepair) -> Option<&RenameDst> {
        // Lookup by p->ONE->path
        self.dst.get(*self.break_idx.as_ref()?.get(&p.one.path())?)
    }

    /// `inexact_prefetch()`
    fn inexact_prefetch(&self, skip_unmodified: bool) {
        let mut to_fetch = Vec::new();
        // The loop in diffcore_rename() will not need the blobs that are
        // skipped here.
        for dst in self.dst.iter().filter(|dst| !dst.p.renamed_pair.get()) {
            diff_add_if_missing(self.repo, &mut to_fetch, &dst.p.two);
        }
        for src in self.src.iter().filter(|src| !(skip_unmodified && diff_unmodified_pair(&src.p))) {
            diff_add_if_missing(self.repo, &mut to_fetch, &src.p.one);
        }
        promisor_remote_get_direct(self.repo, &to_fetch);
    }

    fn record_rename_pair(&mut self, dst_index: usize, src_index: usize, score: i32) {
        let src = &self.src[src_index];
        let dst = &mut self.dst[dst_index];
        if dst.p.renamed_pair.get() {
            die!("internal error: dst already matched.");
        }
        use_as_source(&src.p.one);

        let old = &dst.p;
        let new = DiffFilepair::new(src.p.one.clone(), old.two.clone());
        *new.line_ranges.borrow_mut() = old.line_ranges.borrow().clone();
        new.status.set(old.status.get());
        new.broken_pair.set(old.broken_pair.get());
        new.is_unmerged.set(old.is_unmerged.get());
        new.done_skip_stat_unmatch.set(old.done_skip_stat_unmatch.get());
        new.skip_stat_unmatch_result.set(old.skip_stat_unmatch_result.get());
        new.renamed_pair.set(true);
        new.score.set(if new.one.path() == new.two.path() { src.score } else { score as u16 });
        dst.p = new;
        dst.is_rename = true;
    }

    /// Finds the best source match for the specified destination.
    fn find_identical_files(&mut self, srcs: &HashMap<ObjectId, Vec<usize>>, dst_index: usize, copies: bool) -> usize {
        let target = &self.dst[dst_index].p.two;
        let mut best = None;
        let mut best_score = -1;
        let mut left = 100;
        for &index in srcs.get(&hash_filespec(self.repo, target)).into_iter().flatten() {
            let source = &self.src[index].p.one;
            // Non-regular files? If so, the modes must match!
            if (!is_regular(source) || !is_regular(target)) && source.mode.get() != target.mode.get() {
                continue;
            }
            // Give higher scores to sources that haven't been used already
            let used = source.rename_used.get() != 0;
            if used && !copies {
                continue;
            }
            let score = i32::from(!used) + i32::from(basename_same(source, target));
            if score > best_score {
                best = Some(index);
                best_score = score;
                if score == 2 {
                    break;
                }
            }
            // Too many identical alternatives? Pick one
            left -= 1;
            if left == 0 {
                break;
            }
        }
        let Some(best) = best else { return 0 };
        self.record_rename_pair(dst_index, best, MAX_SCORE as i32);
        1
    }

    /// Find exact renames first.
    ///
    /// The first round matches up the up-to-date entries,
    /// and then during the second round we try to match
    /// cache-dirty entries as well.
    fn find_exact_renames(&mut self, copies: bool) -> usize {
        // Upstream adds the sources in reverse order, because
        // later on they will be retrieved in LIFO order.
        let mut file_table: HashMap<ObjectId, Vec<usize>> = HashMap::new();
        for (i, src) in self.src.iter().enumerate() {
            file_table.entry(hash_filespec(self.repo, &src.p.one)).or_default().push(i);
        }
        // Walk the destinations and find best source match
        (0..self.dst.len()).map(|i| self.find_identical_files(&file_table, i, copies)).sum()
    }

    /// Note on reasons why we cull unneeded sources but not destinations:
    ///
    ///   1) Pairings are stored in the destinations (not the sources), which we
    ///      need to keep around. So, we just can't cull them even
    ///      if we wanted to. But doing so wouldn't help because...
    ///
    ///   2) There is a matrix pairwise comparison that follows the
    ///      "Performing inexact rename detection" progress message.
    ///      Iterating over the destinations is done in the outer loop,
    ///      hence we only iterate over each of those once and we can
    ///      easily skip the outer loop early if the destination isn't
    ///      relevant. That's only one check per destination path to
    ///      skip.
    ///
    ///      By contrast, the sources are iterated in the inner loop; if
    ///      we check whether a source can be skipped, then we'll be
    ///      checking it N separate times, once for each destination.
    ///      We don't want to have to iterate over known-not-needed
    ///      sources N times each, so avoid that by removing the sources
    ///      here.
    fn remove_unneeded_paths_from_src(&mut self, detecting_copies: bool, interesting: Option<&RelevantSources>) {
        if self.break_idx.is_some() {
            return; // culling incompatible with break detection
        }
        self.src.retain(|src| {
            // renames are stored in the destinations, so if a rename has
            // already been detected using this source, we can just
            // remove the source knowing the destination has its info.
            (detecting_copies || src.p.one.rename_used.get() == 0)
                // If we don't care about the source path, skip it
                && interesting.is_none_or(|interesting| interesting.contains(&src.p.one.path()))
        });
    }

    /// Returns:
    /// 0 if we are under the limit;
    /// 1 if we need to disable inexact rename detection;
    /// 2 if we would be under the limit if we were given -C instead of -C -C.
    fn too_many_rename_candidates(&self, num_destinations: usize, options: &mut DiffOptions) -> i32 {
        options.needed_rename_limit = 0;

        // This basically does a test for the rename matrix not
        // growing larger than a "rename_limit" square matrix, ie:
        //
        //    num_destinations * num_sources > rename_limit * rename_limit
        if options.rename_limit <= 0 {
            return 0; // treat as unlimited
        }
        let limit = options.rename_limit as usize;
        let is_under_limit = |num_sources: usize| num_destinations.saturating_mul(num_sources) <= limit * limit;
        if is_under_limit(self.src.len()) {
            return 0;
        }

        options.needed_rename_limit = self.src.len().max(num_destinations) as i32;

        // Are we running under -C -C?
        if !options.flags.find_copies_harder {
            return 1;
        }

        // Would we bust the limit if we were running under -C?
        let limited_sources = self.src.iter().filter(|src| !diff_unmodified_pair(&src.p)).count();
        if is_under_limit(limited_sources) { 2 } else { 1 }
    }

    fn find_renames(&mut self, mx: &[DiffScore], minimum_score: i32, copies: bool, counts: &mut DirCounts<'_>) {
        for m in mx {
            let Some(dst) = m.dst.filter(|_| i32::from(m.score) >= minimum_score) else {
                break; // there is no more usable pair.
            };
            if self.dst[dst].is_rename {
                continue; // already done, either exact or fuzzy.
            }
            if !copies && self.src[m.src].p.one.rename_used.get() != 0 {
                continue;
            }
            self.record_rename_pair(dst, m.src, m.score.into());
            counts.update(&self.src[m.src].p.one.path(), &self.dst[dst].p.two.path());
        }
    }

    /// The best sources for each destination that is left, best ones first.
    fn compare_all(&self, minimum_score: i32, options: &DiffOptions, skip_unmodified: bool) -> Vec<DiffScore> {
        let prefetch = || self.inexact_prefetch(skip_unmodified);
        let prefetch: Option<&dyn Fn()> = if repo_has_promisor_remote(self.repo) { Some(&prefetch) } else { None };

        let destinations: Vec<usize> = (0..self.dst.len()).filter(|&i| !self.dst[i].is_rename).collect();
        let num_sources = self.src.len() as u64;
        let mut progress = options.show_rename_progress.then(|| {
            let total = destinations.len() as u64 * num_sources;
            start_delayed_progress(self.repo, tr!("Performing inexact rename detection"), total)
        });

        let mut mx = Vec::with_capacity(destinations.len() * NUM_CANDIDATE_PER_DST);
        for (cnt, &dst) in destinations.iter().enumerate() {
            let two = &self.dst[dst].p.two;
            let mut m = [DiffScore { src: 0, dst: None, score: 0, name_score: false }; NUM_CANDIDATE_PER_DST];
            for (src, RenameSrc { p, .. }) in self.src.iter().enumerate() {
                if skip_unmodified && diff_unmodified_pair(p) {
                    continue;
                }
                let one = &p.one;
                let score = estimate_similarity(self.repo, one, two, minimum_score, prefetch) as u16;
                record_if_better(&mut m, DiffScore { src, dst: Some(dst), score, name_score: basename_same(one, two) });
                // Once we run estimate_similarity,
                // We do not need the text anymore.
                one.free_blob();
                two.free_blob();
            }
            mx.extend_from_slice(&m);
            if let Some(progress) = &mut progress {
                progress.display((cnt as u64 + 1) * num_sources);
            }
        }
        if let Some(progress) = progress {
            progress.stop();
        }

        // cost matrix sorted by most to least similar pair
        mx.sort_by(score_compare);
        mx
    }
}

fn get_dirname(filename: &[u8]) -> &[u8] {
    filename.iter().rposition(|&c| c == b'/').map_or(b"", |p| &filename[..p])
}

/// gitbasename() has to worry about special drives, multiple
/// directory separator characters, trailing slashes, NULL or
/// empty strings, etc. We only work on filenames as stored in
/// git, and thus get to ignore all those complications.
fn get_basename(filename: &[u8]) -> &[u8] {
    filename.iter().rposition(|&c| c == b'/').map_or(filename, |p| &filename[p + 1..])
}

/// `dirname_munge()`: the directory, and what follows it in the buffer once
/// upstream has put a NUL in place of the slash. Without a slash, the NUL
/// replaces the first character.
fn dirname_munge(filename: &[u8]) -> (&[u8], &[u8]) {
    let slash = filename.iter().rposition(|&c| c == b'/').unwrap_or(0);
    (&filename[..slash], filename.get(slash + 1..).unwrap_or(b""))
}

fn get_highest_rename_path(counts: &StrMap<i32>) -> Option<&[u8]> {
    let mut highest_count = 0;
    let mut highest_destination_dir = None;
    for (destination_dir, &count) in counts.iter() {
        if count > highest_count {
            highest_count = count;
            highest_destination_dir = Some(destination_dir);
        }
    }
    highest_destination_dir
}

fn dir_rename_already_determinable(counts: &StrMap<i32>) -> bool {
    let (mut first, mut second, mut unknown) = (0, 0, 0);
    for (destination_dir, &count) in counts.iter() {
        if destination_dir == UNKNOWN_DIR {
            unknown = count;
        } else if count >= first {
            second = first;
            first = count;
        } else if count >= second {
            second = count;
        }
    }
    first > second + unknown
}

/// `struct dir_rename_info`, with the maps of the caller.
struct DirCounts<'a> {
    /// Without it, there is not enough information to know if directories were
    /// renamed (because `dirs_removed` lets us know about a necessary
    /// prerequisite, namely if they were removed), or it does not matter
    /// because break or copy detection is active.
    setup: bool,
    /// path -> index of the destination
    idx_map: HashMap<Rc<[u8]>, usize>,
    /// old directory -> best new directory
    dir_rename_guess: HashMap<Vec<u8>, Vec<u8>>,
    dir_rename_count: DirRenameCount,
    dirs_removed: Option<&'a mut DirsRemoved>,
    /// Directories of the relevant sources, if there is no `dirs_removed`.
    relevant_source_dirs: Option<StrMap<()>>,
}

impl DirCounts<'_> {
    fn dir_relevance(&self, dir: &[u8]) -> DirRenameRelevance {
        self.dirs_removed.as_ref().and_then(|dirs| dirs.get(dir)).copied().unwrap_or_default()
    }

    fn is_relevant_source_dir(&self, dir: &[u8]) -> bool {
        match (&self.dirs_removed, &self.relevant_source_dirs) {
            (Some(dirs), _) => dirs.contains(dir),
            (None, Some(dirs)) => dirs.contains(dir),
            (None, None) => true,
        }
    }

    fn increment_count(&mut self, old_dir: &[u8], new_dir: &[u8]) {
        let counts = self.dir_rename_count.get_or_insert_with(old_dir, StrMap::new);
        *counts.get_or_insert_with(new_dir, || 0) += 1;
    }

    /// `update_dir_rename_counts()`
    fn update(&mut self, oldname: &[u8], newname: &[u8]) {
        if !self.setup {
            return;
        }
        let (mut old_dir, mut new_dir) = (oldname, newname);
        let mut first_time_in_loop = true;
        loop {
            // Get old_dir, skip if its directory isn't relevant.
            let old_sub_dir;
            (old_dir, old_sub_dir) = dirname_munge(old_dir);
            if !self.is_relevant_source_dir(old_dir) {
                break;
            }

            // Get new_dir
            let new_sub_dir;
            (new_dir, new_sub_dir) = dirname_munge(new_dir);

            // When renaming
            //   "a/b/c/d/e/foo.c" -> "a/b/some/thing/else/e/foo.c"
            // then this suggests that both
            //   a/b/c/d/e/ => a/b/some/thing/else/e/
            //   a/b/c/d/   => a/b/some/thing/else/
            // so we want to increment counters for both. We do NOT,
            // however, also want to suggest that there was the following
            // rename:
            //   a/b/c/ => a/b/some/thing/
            // so we need to quit at that point.
            //
            // Note the when first_time_in_loop, we only strip off the
            // basename, and we don't care if that's different.
            if !first_time_in_loop {
                let same = if new_dir.is_empty() {
                    // Special case when renaming to root directory,
                    // i.e. when new_dir == "". In this case, we had
                    // something like
                    //    a/b/subdir => subdir
                    // and so dirname_munge() sets things up so that
                    //    old_dir = "a/b\0subdir\0"
                    //    new_dir = "\0ubdir\0"
                    // We didn't have a '/' to overwrite a '\0' onto
                    // in new_dir, so we have to compare differently.
                    old_sub_dir.split_first() == newname.first().map(|first| (first, new_sub_dir))
                } else {
                    old_sub_dir == new_sub_dir
                };
                if !same {
                    break;
                }
            }

            // Above we suggested that we'd keep recording renames for
            // all ancestor directories where the trailing directories
            // matched, i.e. for
            //   "a/b/c/d/e/foo.c" -> "a/b/some/thing/else/e/foo.c"
            // we'd increment rename counts for each of
            //   a/b/c/d/e/ => a/b/some/thing/else/e/
            //   a/b/c/d/   => a/b/some/thing/else/
            // However, we only need the rename counts for directories
            // in dirs_removed whose value is RELEVANT_FOR_SELF.
            // However, we add one special case of also recording it for
            // first_time_in_loop because find_basename_matches() can
            // use that as a hint to find a good pairing.
            let relevance = self.dir_relevance(old_dir);
            if relevance == RelevantForSelf || first_time_in_loop {
                self.increment_count(old_dir, new_dir);
            }

            first_time_in_loop = false;
            if relevance == NotRelevant {
                break;
            }
            // If we hit toplevel directory ("") for old or new dir, quit
            if old_dir.is_empty() || new_dir.is_empty() {
                break;
            }
        }
    }

    /// `initialize_dir_rename_info()`
    fn initialize(
        &mut self,
        tables: &Tables,
        relevant_sources: Option<&RelevantSources>,
        cached_pairs: Option<&CachedPairs>,
    ) {
        if self.dirs_removed.is_none() && relevant_sources.is_none() {
            return;
        }
        self.setup = true;

        if self.dirs_removed.is_none() {
            self.relevant_source_dirs = relevant_sources.map(|sources| {
                let mut dirs = StrMap::new();
                for path in sources.keys() {
                    dirs.put(get_dirname(path), ());
                }
                dirs
            });
        }

        // Loop setting up both idx_map, and doing setup of
        // dir_rename_count.
        for (i, dst) in tables.dst.iter().enumerate() {
            // For non-renamed files, make idx_map contain mapping of
            //   filename -> index of the destination
            if !dst.is_rename {
                self.idx_map.insert(dst.p.two.path(), i);
                continue;
            }

            // For everything else (i.e. renamed files), make
            // dir_rename_count contain a map of a map:
            //   old_directory -> {new_directory -> count}
            // In other words, for every pair look at the directories for
            // the old filename and the new filename and count how many
            // times that pairing occurs.
            self.update(&dst.p.one.path(), &dst.p.two.path());
        }

        // Add cached_pairs to counts
        for (old_name, new_name) in cached_pairs.iter().flat_map(|pairs| pairs.iter()) {
            // ignore known deletes
            if let Some(new_name) = new_name {
                self.update(old_name, new_name);
            }
        }

        // Now we collapse
        //    dir_rename_count: old_directory -> {new_directory -> count}
        // down to
        //    dir_rename_guess: old_directory -> best_new_directory
        // where best_new_directory is the one with the highest count.
        for (source_dir, counts) in self.dir_rename_count.iter() {
            if let Some(best_newdir) = get_highest_rename_path(counts) {
                self.dir_rename_guess.insert(source_dir.to_vec(), best_newdir.to_vec());
            }
        }
    }

    /// Our comparison of files with the same basename (see
    /// `find_basename_matches()` below), is only helpful when after exact
    /// rename detection we have exactly one file with a given basename
    /// among the rename sources and also only exactly one file with
    /// that basename among the rename destinations. When we have
    /// multiple files with the same basename in either set, we do not
    /// know which to compare against. However, there are some
    /// filenames that occur in large numbers (particularly
    /// build-related filenames such as 'Makefile', '.gitignore', or
    /// 'build.gradle' that potentially exist within every single
    /// subdirectory), and for performance we want to be able to quickly
    /// find renames for these files too.
    ///
    /// The reason basename comparisons are a useful heuristic was that it
    /// is common for people to move files across directories while keeping
    /// their filename the same. If we had a way of determining or even
    /// making a good educated guess about which directory these non-unique
    /// basename files had moved the file to, we could check it.
    /// Luckily...
    ///
    /// When an entire directory is in fact renamed, we have two factors
    /// helping us out:
    ///   (a) the original directory disappeared giving us a hint
    ///       about when we can apply an extra heuristic.
    ///   (a) we often have several files within that directory and
    ///       subdirectories that are renamed without changes
    ///
    /// So, rules for a heuristic:
    ///   (0) If there basename matches are non-unique (the condition under
    ///       which this function is called) AND
    ///   (1) the directory in which the file was found has disappeared
    ///       (i.e. dirs_removed is non-NULL and has a relevant entry) THEN
    ///   (2) use exact renames of files within the directory to determine
    ///       where the directory is likely to have been renamed to. IF
    ///       there is at least one exact rename from within that
    ///       directory, we can proceed.
    ///   (3) If there are multiple places the directory could have been
    ///       renamed to based on exact renames, ignore all but one of them.
    ///       Just use the destination with the most renames going to it.
    ///   (4) Check if applying that directory rename to the original file
    ///       would result in a destination filename that is in the
    ///       potential rename set. If so, return the index of the
    ///       destination file.
    ///   (5) Compare the original file and returned destination for
    ///       similarity, and if they are sufficiently similar, record the
    ///       rename.
    ///
    /// This function, `idx_possible_rename()`, is only responsible for (4).
    /// The conditions/steps in (1)-(3) are handled via setting up
    /// dir_rename_count and dir_rename_guess in
    /// `initialize()`. Steps (0) and (5) are handled by
    /// the caller of this function.
    fn idx_possible_rename(&self, filename: &[u8]) -> Option<usize> {
        let new_dir = self.dir_rename_guess.get(get_dirname(filename))?;
        let new_path = [&new_dir[..], b"/", get_basename(filename)].concat();
        self.idx_map.get(&new_path[..]).copied()
    }

    /// `cleanup_dir_rename_info()` for a caller who wants the counts: remove
    /// any counts in the maps associated with UNKNOWN_DIR entries and any data
    /// associated with directories that weren't renamed.
    fn into_counts(mut self) -> DirRenameCount {
        for source_dir in self.dir_rename_count.collect_keys() {
            if self.dir_relevance(&source_dir) == NotRelevant {
                self.dir_rename_count.remove(&source_dir);
            } else if let Some(counts) = self.dir_rename_count.get_mut(&source_dir) {
                counts.remove(UNKNOWN_DIR);
            }
        }
        self.dir_rename_count
    }
}

/// basename -> index if it is unique
type Basenames = HashMap<Vec<u8>, Option<usize>>;

fn unique_basenames(paths: impl Iterator<Item = (usize, Rc<[u8]>)>) -> Basenames {
    let mut names = Basenames::new();
    for (i, path) in paths {
        names.entry(get_basename(&path).to_vec()).and_modify(|index| *index = None).or_insert(Some(i));
    }
    names
}

/// The destination to compare the source with.
fn basename_candidate(
    tables: &Tables,
    src_index: usize,
    relevant_sources: Option<&RelevantSources>,
    sources: &Basenames,
    dests: &Basenames,
    info: &DirCounts<'_>,
) -> Option<usize> {
    let filename = tables.src[src_index].p.one.path();
    // Skip irrelevant sources
    if relevant_sources.is_some_and(|relevant| !relevant.contains(&filename)) {
        return None;
    }

    // If the basename is unique among remaining sources, then
    // we can attempt to match it
    // to a unique basename in the destinations. Otherwise,
    // use directory rename heuristics, if possible.
    let base = get_basename(&filename);
    let dst_index = match (sources.get(base).copied().flatten(), *dests.get(base)?) {
        (Some(_), Some(dst_index)) => dst_index,
        _ => info.idx_possible_rename(&filename)?,
    };
    // Ignore this dest if already used in a rename
    (!tables.dst[dst_index].is_rename).then_some(dst_index)
}

/// When I checked in early 2020, over 76% of file renames in linux
/// just moved files to a different directory but kept the same
/// basename. gcc did that with over 64% of renames, gecko did it
/// with over 79%, and WebKit did it with over 89%.
///
/// Therefore we can bypass the normal exhaustive NxM matrix
/// comparison of similarities between all potential rename sources
/// and destinations by instead using file basename as a hint (i.e.
/// the portion of the filename after the last '/'), checking for
/// similarity between files with the same basename, and if we find
/// a pair that are sufficiently similar, record the rename pair and
/// exclude those two from the NxM matrix.
///
/// This *might* cause us to find a less than optimal pairing (if
/// there is another file that we are even more similar to but has a
/// different basename). Given the huge performance advantage
/// basename matching provides, and given the frequency with which
/// people use the same basename in real world projects, that's a
/// trade-off we are willing to accept when doing just rename
/// detection.
///
/// If someone wants copy detection that implies they are willing to
/// spend more cycles to find similarities between files, so it may
/// be less likely that this heuristic is wanted. If someone is
/// doing break detection, that means they do not want filename
/// similarity to imply any form of content similarity, and thus
/// this heuristic would definitely be incompatible.
fn find_basename_matches(
    tables: &mut Tables,
    minimum_score: i32,
    info: &mut DirCounts<'_>,
    relevant_sources: Option<&RelevantSources>,
) {
    let r = tables.repo;
    // Create maps of basename -> fullname(s) for remaining sources and
    // dests.
    let sources = unique_basenames(tables.src.iter().map(|src| src.p.one.path()).enumerate());
    let is_left = |(_, dst): &(usize, &RenameDst)| !dst.is_rename;
    let dests = unique_basenames(tables.dst.iter().enumerate().filter(is_left).map(|(i, dst)| (i, dst.p.two.path())));

    // Now look for basename matchups and do similarity estimation
    for src_index in 0..tables.src.len() {
        let candidate = |tables: &Tables, info: &DirCounts<'_>, i| {
            basename_candidate(tables, i, relevant_sources, &sources, &dests, info)
        };
        let Some(dst_index) = candidate(tables, info, src_index) else { continue };
        let one = tables.src[src_index].p.one.clone();
        let two = tables.dst[dst_index].p.two.clone();

        // Estimate the similarity
        let score = {
            // `basename_prefetch()`
            let prefetch = || {
                let mut to_fetch = Vec::new();
                for i in 0..tables.src.len() {
                    if let Some(dst) = candidate(tables, info, i) {
                        diff_add_if_missing(r, &mut to_fetch, &tables.dst[dst].p.two);
                        diff_add_if_missing(r, &mut to_fetch, &tables.src[i].p.one);
                    }
                }
                promisor_remote_get_direct(r, &to_fetch);
            };
            let prefetch: Option<&dyn Fn()> = if repo_has_promisor_remote(r) { Some(&prefetch) } else { None };
            estimate_similarity(r, &one, &two, minimum_score, prefetch)
        };

        // If sufficiently similar, record as rename pair
        if score < minimum_score {
            continue;
        }
        tables.record_rename_pair(dst_index, src_index, score);
        info.update(&one.path(), &two.path());

        // Found a rename so don't need text anymore; if we
        // didn't find a rename, the filespec_blob would get
        // re-used when doing the matrix of comparisons.
        one.free_blob();
        two.free_blob();
    }
}

/// Directory renames are determined via an aggregate of all renames
/// under them and using a "majority wins" rule. The fact that
/// "majority wins", though, means we don't need all the renames
/// under the given directory, we only need enough to ensure we have
/// a majority.
fn handle_early_known_dir_renames(
    tables: &mut Tables,
    info: &mut DirCounts<'_>,
    relevant_sources: Option<&mut RelevantSources>,
) {
    let Some(relevant_sources) = relevant_sources else { return };
    if info.dirs_removed.is_none() || tables.break_idx.is_some() {
        return; // nothing to cull, or culling incompatible with break detection
    }

    // Supplement dir_rename_count with number of potential renames,
    // marking all potential rename sources as mapping to UNKNOWN_DIR.
    for src in &tables.src {
        let path = src.p.one.path();
        let mut old_dir = get_dirname(&path);
        while !old_dir.is_empty() && info.dir_relevance(old_dir) != NotRelevant {
            info.increment_count(old_dir, UNKNOWN_DIR);
            old_dir = get_dirname(old_dir);
        }
    }

    // For any directory which we need a potential rename detected for
    // (i.e. those marked as RELEVANT_FOR_SELF in dirs_removed), check
    // whether we have enough renames to satisfy the "majority rules"
    // requirement such that detecting any more renames of files under
    // it won't change the result. For any such directory, mark that
    // we no longer need to detect a rename for it. However, since we
    // might need to still detect renames for an ancestor of that
    // directory, use RELEVANT_FOR_ANCESTOR.
    if let Some(dirs_removed) = &mut info.dirs_removed {
        for (source_dir, counts) in info.dir_rename_count.iter() {
            if let Some(relevance @ RelevantForSelf) = dirs_removed.get_mut(source_dir)
                && dir_rename_already_determinable(counts)
            {
                *relevance = RelevantForAncestor;
            }
        }
    }

    tables.src.retain(|src| {
        let path = src.p.one.path();
        // sources that were not found in relevant_sources should
        // have already been removed by a prior call to
        // remove_unneeded_paths_from_src()
        let Some(relevance @ FileRenameRelevance::Location) = relevant_sources.get_mut(&path) else { return true };
        // Search upwards until a directory is not found or irrelevant. If one
        // is RELEVANT_FOR_SELF, can't remove.
        let mut dir = get_dirname(&path);
        loop {
            match info.dir_relevance(dir) {
                NotRelevant => break,
                RelevantForSelf => return true,
                // Upstream has no other end for the search, since the top
                // level is never RELEVANT_FOR_ANCESTOR.
                RelevantForAncestor if dir.is_empty() => break,
                RelevantForAncestor => dir = get_dirname(dir),
            }
        }
        *relevance = FileRenameRelevance::NoMore;
        false
    });
}

/// What merge-ort knows, to do no more work than needed.
#[derive(Default)]
pub struct RenameHints<'a> {
    /// The sources worth to be considered
    pub relevant_sources: Option<&'a mut RelevantSources>,
    pub dirs_removed: Option<&'a mut DirsRemoved>,
    /// Filled in; must be empty.
    pub dir_rename_count: Option<&'a mut DirRenameCount>,
    pub cached_pairs: Option<&'a CachedPairs>,
}

/// `diffcore_rename_extended()`
pub fn diffcore_rename_extended(options: &mut DiffOptions, hints: RenameHints<'_>) {
    let r = options.repo;
    let RenameHints { relevant_sources, dirs_removed, dir_rename_count, cached_pairs } = hints;
    let queue = std::mem::take(&mut options.queue);
    let want_copies = options.detect_rename == DIFF_DETECT_COPY;

    trace2::region_enter("diff", "setup", Some(r));
    assert!(dir_rename_count.as_ref().is_none_or(|counts| counts.is_empty()));
    if dirs_removed.is_some() && want_copies {
        BUG!("dirs_removed incompatible with break/copy detection");
    }
    let mut tables = Tables { repo: r, dst: Vec::new(), src: Vec::new(), break_idx: None };
    let mut info = DirCounts {
        setup: false,
        idx_map: HashMap::new(),
        dir_rename_guess: HashMap::new(),
        dir_rename_count: StrMap::new(),
        dirs_removed,
        relevant_source_dirs: None,
    };

    let is_skipped_empty = |spec: &DiffFilespec| !options.flags.rename_empty && spec.oid.get().is_empty_blob();
    for (queue_index, p) in queue.iter().enumerate() {
        if !p.one.valid() {
            let is_unwanted = options.single_follow.as_ref().is_some_and(|path| path[..] != p.two.path()[..]);
            if p.two.valid() // or unmerged
                && !is_unwanted
                && !is_skipped_empty(&p.two)
            {
                tables.dst.push(RenameDst { p: p.clone(), queue_index, is_rename: false });
            }
        } else if is_skipped_empty(&p.one) {
            // not a source
        } else if !p.is_unmerged.get() && !p.two.valid() {
            // If the source is a broken "delete", and
            // they did not really want to get broken,
            // that means the source actually stays.
            // So we increment the "rename_used" score
            // by one, to indicate ourselves as a user
            if p.broken_pair.get() && p.score.get() == 0 {
                use_as_source(&p.one);
            }
            tables.register_rename_src(p);
        } else if want_copies {
            // Increment the "rename_used" score by
            // one, to indicate ourselves as a user.
            use_as_source(&p.one);
            tables.register_rename_src(p);
        }
    }
    trace2::region_leave("diff", "setup", Some(r));

    find_all_renames(&mut tables, &mut info, options, relevant_sources, cached_pairs, want_copies);

    // At this point, we have found some renames and copies and they
    // are recorded in the destinations. The original list is still in the queue.
    trace2::region_enter("diff", "write back to queue", Some(r));
    let mut destinations = tables.dst.iter().peekable();
    for (queue_index, p) in queue.iter().enumerate() {
        let dst = destinations.next_if(|dst| dst.queue_index == queue_index);
        let p = dst.map_or(p, |dst| &dst.p);

        let keep = if p.is_unmerged.get() || dst.is_some() || !p.one.valid() && p.two.valid() {
            // Unmerged, or creation
            true
        } else if p.one.valid() && !p.two.valid() {
            // Deletion
            //
            // We would output this delete record if:
            //
            // (1) this is a broken delete and the counterpart
            //     broken create remains in the output; or
            // (2) this is not a broken delete, and rename_dst
            //     does not have a rename/copy to move p->one->path
            //     out of existence.
            //
            // Otherwise, the counterpart broken create
            // has been turned into a rename-edit; or
            // delete did not have a matching create to
            // begin with.
            if p.is_broken() {
                // broken delete
                let dst = tables
                    .locate_rename_dst(p)
                    .filter(|dst| options.single_follow.is_none() || dst.p.two.path() == p.two.path());
                // counterpart is now rename/copy
                !dst.is_some_and(|dst| dst.is_rename)
            } else {
                // this path remains
                p.one.rename_used.get() == 0
            }
        } else {
            // all the usual ones need to be kept, but
            // no need to keep unmodified pairs
            !diff_unmodified_pair(p)
        };
        if keep {
            options.queue.push(p.clone());
        }
    }

    if let Some(counts) = dir_rename_count
        && info.setup
    {
        *counts = info.into_counts();
    }
    trace2::region_leave("diff", "write back to queue", Some(r));
}

/// The part of `diffcore_rename_extended()` up to `cleanup`.
fn find_all_renames(
    tables: &mut Tables,
    info: &mut DirCounts<'_>,
    options: &mut DiffOptions,
    relevant_sources: Option<&mut RelevantSources>,
    cached_pairs: Option<&CachedPairs>,
    want_copies: bool,
) {
    let r = tables.repo;
    let minimum_score = if options.rename_score == 0 { DEFAULT_RENAME_SCORE } else { options.rename_score };
    if tables.dst.is_empty() || tables.src.is_empty() {
        return; // nothing to do
    }

    trace2::region_enter("diff", "exact renames", Some(r));
    // We really want to cull the candidates list early
    // with cheap tests in order to avoid doing deltas.
    tables.find_exact_renames(want_copies);
    trace2::region_leave("diff", "exact renames", Some(r));

    // Did we only want exact renames?
    if minimum_score == MAX_SCORE as i32 {
        return;
    }

    if want_copies || tables.break_idx.is_some() {
        // Cull sources:
        //   - remove ones corresponding to exact renames
        //   - remove ones not found in relevant_sources
        trace2::region_enter("diff", "cull after exact", Some(r));
        tables.remove_unneeded_paths_from_src(want_copies, relevant_sources.as_deref());
        trace2::region_leave("diff", "cull after exact", Some(r));
    } else {
        // Determine minimum score to match basenames
        let factor = getenv("GIT_BASENAME_FACTOR").map_or(0.5, |factor| strtol(&factor).0 as f64 / 100.0);
        assert!((0.0..=1.0).contains(&factor));
        let min_basename_score = minimum_score + (factor * (MAX_SCORE - f64::from(minimum_score))) as i32;

        // Cull sources:
        //   - remove ones involved in renames (found via exact match)
        trace2::region_enter("diff", "cull after exact", Some(r));
        tables.remove_unneeded_paths_from_src(want_copies, None);
        trace2::region_leave("diff", "cull after exact", Some(r));

        // Preparation for basename-driven matching.
        trace2::region_enter("diff", "dir rename setup", Some(r));
        info.initialize(tables, relevant_sources.as_deref(), cached_pairs);
        trace2::region_leave("diff", "dir rename setup", Some(r));

        // Utilize file basenames to quickly find renames.
        trace2::region_enter("diff", "basename matches", Some(r));
        find_basename_matches(tables, min_basename_score, info, relevant_sources.as_deref());
        trace2::region_leave("diff", "basename matches", Some(r));

        // Cull sources, again:
        //   - remove ones involved in renames (found via basenames)
        //   - remove ones not found in relevant_sources
        // and
        //   - remove ones in relevant_sources which are needed only
        //     for directory renames IF no ancestry directory
        //     actually needs to know any more individual path
        //     renames under them
        trace2::region_enter("diff", "cull basename", Some(r));
        tables.remove_unneeded_paths_from_src(want_copies, relevant_sources.as_deref());
        handle_early_known_dir_renames(tables, info, relevant_sources);
        trace2::region_leave("diff", "cull basename", Some(r));
    }

    // Calculate how many rename destinations are left
    let num_destinations = tables.dst.iter().filter(|dst| !dst.is_rename).count();

    // All done?
    if num_destinations == 0 || tables.src.is_empty() {
        return;
    }

    let mut skip_unmodified = false;
    match tables.too_many_rename_candidates(num_destinations, options) {
        1 => return,
        2 => {
            options.degraded_cc_to_c = true;
            skip_unmodified = true;
        }
        _ => {}
    }

    trace2::region_enter("diff", "inexact renames", Some(r));
    let mx = tables.compare_all(minimum_score, options, skip_unmodified);
    tables.find_renames(&mx, minimum_score, false, info);
    if want_copies {
        tables.find_renames(&mx, minimum_score, true, info);
    }
    trace2::region_leave("diff", "inexact renames", Some(r));
}

pub fn diffcore_rename(options: &mut DiffOptions) {
    diffcore_rename_extended(options, RenameHints::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_counts() {
        let mut dirs = DirsRemoved::new();
        for dir in ["a", "a/b", "a/b/c"] {
            dirs.put(dir.as_bytes(), RelevantForSelf);
        }
        let mut info = DirCounts {
            setup: true,
            idx_map: HashMap::new(),
            dir_rename_guess: HashMap::new(),
            dir_rename_count: StrMap::new(),
            dirs_removed: Some(&mut dirs),
            relevant_source_dirs: None,
        };
        info.update(b"a/b/c/f", b"x/y/c/f");
        info.update(b"a/b/c/g", b"c/g");
        let count = |info: &DirCounts<'_>, old: &str, new: &str| {
            info.dir_rename_count.get(old.as_bytes()).and_then(|c| c.get(new.as_bytes())).copied()
        };
        assert_eq!(count(&info, "a/b/c", "x/y/c"), Some(1));
        assert_eq!(count(&info, "a/b", "x/y"), Some(1));
        assert_eq!(count(&info, "a", "x"), None);
        assert_eq!(count(&info, "a/b/c", "c"), Some(1));
        assert_eq!(count(&info, "a/b", ""), Some(1));
        assert_eq!(count(&info, "a", ""), None);
    }

    #[test]
    fn better_scores_replace_worse_ones() {
        let mut m = [DiffScore { src: 0, dst: None, score: 0, name_score: false }; NUM_CANDIDATE_PER_DST];
        for (src, score) in [5u16, 9, 1, 7, 3, 9].into_iter().enumerate() {
            record_if_better(&mut m, DiffScore { src, dst: Some(0), score, name_score: src == 5 });
        }
        m.sort_by(score_compare);
        assert_eq!(m.map(|m| m.src), [5, 1, 3, 0]);
    }
}
