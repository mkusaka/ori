//! Bitmaps of groups of reference tips. Ported from pseudo-merge.c.

use crate::alloc::CommitRef;
use crate::bswap::{get_be32, get_be64};
use crate::commit::{list_append, lookup_commit};
use crate::config::{
    config_error_nonbool, git_config_double, git_config_expiry_date, git_config_int, parse_config_key, repo_config,
};
use crate::date::approxidate;
use crate::ewah::{Bitmap, EwahBitmap};
use crate::hash::ObjectId;
use crate::mmap::Mmap;
use crate::pack_bitmap::{BITMAP_PSEUDO_MERGE, read_bitmap};
use crate::pack_bitmap_write::BitmapWriter;
use crate::pack_objects::PackingData;
use crate::progress::start_progress;
use crate::refs::get_main_ref_store;
use crate::regex::Regex;
use crate::repository::Repository;
use crate::string_list::StringList;
use crate::usage::b;
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

const DEFAULT_PSEUDO_MERGE_DECAY: f64 = 1.0;
const DEFAULT_PSEUDO_MERGE_MAX_MERGES: i32 = 64;
const DEFAULT_PSEUDO_MERGE_SAMPLE_RATE: f64 = 1.0;
const DEFAULT_PSEUDO_MERGE_STABLE_SIZE: i32 = 512;

/// `struct pseudo_merge_matches`
#[derive(Default)]
struct PseudoMergeMatches {
    stable: Vec<CommitRef>,
    unstable: Vec<CommitRef>,
}

/// The `struct strmap` from the captured text to its matches. The order of the
/// pseudo-merges in the file is the one in which C walks this table.
struct MatchesMap {
    /// The first entry of the chain in C is the last one here.
    buckets: Vec<Vec<(Vec<u8>, PseudoMergeMatches)>>,
    nr: usize,
}

/// hashmap.c: `strhash()`
fn strhash(s: &[u8]) -> u32 {
    s.iter().fold(0x811c_9dc5, |hash, &c| hash.wrapping_mul(0x0100_0193) ^ u32::from(c))
}

impl MatchesMap {
    fn new() -> MatchesMap {
        MatchesMap { buckets: std::iter::repeat_with(Vec::new).take(64).collect(), nr: 0 }
    }

    fn bucket(&self, name: &[u8]) -> usize {
        strhash(name) as usize & (self.buckets.len() - 1)
    }

    fn get_or_insert(&mut self, name: Vec<u8>) -> &mut PseudoMergeMatches {
        let mut bucket = self.bucket(&name);
        let at = match self.buckets[bucket].iter().position(|(n, _)| *n == name) {
            Some(at) => at,
            None => {
                self.buckets[bucket].push((name.clone(), PseudoMergeMatches::default()));
                self.nr += 1;
                if self.nr > self.buckets.len() * 80 / 100 {
                    let size = self.buckets.len() * 4;
                    let old =
                        std::mem::replace(&mut self.buckets, std::iter::repeat_with(Vec::new).take(size).collect());
                    for entry in old.into_iter().flat_map(|chain| chain.into_iter().rev()) {
                        let to = self.bucket(&entry.0);
                        self.buckets[to].push(entry);
                    }
                    bucket = self.bucket(&name);
                }
                self.buckets[bucket].iter().position(|(n, _)| *n == name).expect("the entry has been added")
            }
        };
        &mut self.buckets[bucket][at].1
    }

    fn into_values(self) -> impl Iterator<Item = PseudoMergeMatches> {
        self.buckets.into_iter().flat_map(|chain| chain.into_iter().rev()).map(|(_, matches)| matches)
    }
}

/// `struct pseudo_merge_group`; see git-config(1) for the parameters.
pub struct PseudoMergeGroup {
    pattern: Option<Regex>,
    /// Whether the pattern has groups (`re_nsub`).
    captures: bool,
    matches: MatchesMap,
    decay: f64,
    max_merges: i32,
    sample_rate: f64,
    stable_size: i32,
    threshold: u64,
    stable_threshold: u64,
}

impl Default for PseudoMergeGroup {
    /// `pseudo_merge_group_init()`
    fn default() -> PseudoMergeGroup {
        PseudoMergeGroup {
            pattern: None,
            captures: false,
            matches: MatchesMap::new(),
            decay: DEFAULT_PSEUDO_MERGE_DECAY,
            max_merges: DEFAULT_PSEUDO_MERGE_MAX_MERGES,
            sample_rate: DEFAULT_PSEUDO_MERGE_SAMPLE_RATE,
            stable_size: DEFAULT_PSEUDO_MERGE_STABLE_SIZE,
            threshold: approxidate(b"1.week.ago"),
            stable_threshold: approxidate(b"1.month.ago"),
        }
    }
}

fn gitexp(mut base: f64, mut exp: i32) -> f64 {
    let mut result = 1.0;
    loop {
        if exp % 2 != 0 {
            result *= base;
        }
        exp >>= 1;
        if exp == 0 {
            return result;
        }
        base *= base;
    }
}

impl PseudoMergeGroup {
    /// The size of pseudo-merge groups decays according to a power series,
    /// which looks like:
    ///
    ///   f(n) = C * n^-k
    ///
    /// , where 'n' is the n-th pseudo-merge group, 'f(n)' is its size, 'k'
    /// is the decay rate, and 'C' is a scaling value.
    ///
    /// The value of C depends on the number of groups, decay rate, and total
    /// number of commits. It is computed such that if there are M and N
    /// total groups and commits, respectively, that:
    ///
    ///   N = f(0) + f(1) + ... f(M-1)
    ///
    /// Rearranging to isolate C, we get:
    ///
    ///   N = \sum_{n=1}^M C / n^k
    ///
    ///   N / C = \sum_{n=1}^M n^-k
    ///
    ///   C = N / \sum_{n=1}^M n^-k
    fn size(&self, unstable_nr: usize, i: i32) -> u32 {
        // gitexp() takes the decay rate as an integer.
        let decay = self.decay as i32;
        let sum: f64 = (0..self.max_merges).map(|n| 1.0 / gitexp(f64::from(n + 1), decay)).sum();
        let c = unstable_nr as f64 / sum;
        (c / gitexp(f64::from(i + 1), decay) + 0.5) as u32
    }
}

/// Whether an extended regular expression has a group.
fn has_groups(pattern: &[u8]) -> bool {
    let mut i = 0;
    while let Some(&c) = pattern.get(i) {
        match c {
            b'(' => return true,
            b'\\' => i += 1,
            b'[' => {
                i += 1;
                if pattern.get(i) == Some(&b'^') {
                    i += 1;
                }
                if pattern.get(i) == Some(&b']') {
                    i += 1;
                }
                while pattern.get(i).is_some_and(|&c| c != b']') {
                    // [:alpha:], [.x.] and [=x=]
                    if pattern[i] == b'['
                        && let Some(&kind @ (b':' | b'.' | b'=')) = pattern.get(i + 1)
                        && let Some(len) = pattern[i + 2..].windows(2).position(|w| w == [kind, b']'])
                    {
                        i += len + 3;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn pseudo_merge_config(
    var: &[u8],
    value: Option<&[u8]>,
    kvi: &crate::config::KeyValueInfo,
    list: &mut StringList<PseudoMergeGroup>,
) -> i32 {
    let Some((Some(sub), key)) = parse_config_key(var, b"bitmappseudomerge") else { return 0 };
    if sub.is_empty() {
        return 0;
    }
    let group = list.insert(sub).util.get_or_insert_default();
    match key {
        b"pattern" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let mut re = value.to_vec();
            if !re.starts_with(b"^") {
                re.insert(0, b'^');
            }
            group.captures = has_groups(&re);
            group.pattern = Some(Regex::new(&re, libc::REG_EXTENDED).unwrap_or_else(|_| {
                die!(
                    "failed to load pseudo-merge regex for {}: '{}'",
                    b(&var[var.len() - sub.len() - key.len() - 1..]),
                    b(&re)
                )
            }));
        }
        b"decay" => {
            group.decay = git_config_double(var, value, kvi);
            if group.decay < 0.0 {
                warning!("{} must be non-negative, using default", b(var));
                group.decay = DEFAULT_PSEUDO_MERGE_DECAY;
            }
        }
        b"samplerate" => {
            group.sample_rate = git_config_double(var, value, kvi);
            if !(0.0 < group.sample_rate && group.sample_rate <= 1.0) {
                warning!("{} must be between 0 (exclusive) and 1, using default", b(var));
                group.sample_rate = DEFAULT_PSEUDO_MERGE_SAMPLE_RATE;
            }
        }
        b"threshold" => {
            if git_config_expiry_date(&mut group.threshold, var, value) != 0 {
                return -1;
            }
        }
        b"maxmerges" => {
            group.max_merges = git_config_int(var, value, kvi);
            if group.max_merges < 0 {
                warning!("{} must be non-negative, using default", b(var));
                group.max_merges = DEFAULT_PSEUDO_MERGE_MAX_MERGES;
            }
        }
        b"stablethreshold" => {
            if git_config_expiry_date(&mut group.stable_threshold, var, value) != 0 {
                return -1;
            }
        }
        b"stablesize" => {
            group.stable_size = git_config_int(var, value, kvi);
            if group.stable_size <= 0 {
                warning!("{} must be positive, using default", b(var));
                group.stable_size = DEFAULT_PSEUDO_MERGE_STABLE_SIZE;
            }
        }
        _ => {}
    }
    0
}

/// `load_pseudo_merges_from_config()`
pub fn load_pseudo_merges_from_config(r: &'static Repository) -> StringList<PseudoMergeGroup> {
    let mut list = StringList::new();
    repo_config(Some(r), &mut |var, value, kvi| pseudo_merge_config(var, value, kvi, &mut list));
    for item in &list.items {
        let group = item.util.as_ref().expect("each item has a group");
        if group.pattern.is_none() {
            die!("pseudo-merge group '{}' missing required pattern", b(&item.string));
        }
        if group.threshold < group.stable_threshold {
            die!("pseudo-merge group '{}' has unstable threshold before stable one", b(&item.string));
        }
    }
    list
}

fn find_pseudo_merge_group_for_ref(
    writer: &BitmapWriter,
    to_pack: &PackingData,
    groups: &mut StringList<PseudoMergeGroup>,
    name: &[u8],
    oid: &ObjectId,
) {
    const MAX_CAPTURES: usize = 16;
    let r = writer.repo;
    let Some(c) = lookup_commit(r, oid) else { return };
    if c.parse(r) != 0 || to_pack.find(oid).is_none() {
        return;
    }
    let has_bitmap = writer.has_bitmapped_object_id(oid);

    for group in groups.items.iter_mut().filter_map(|item| item.util.as_mut()) {
        let mut captures = [None; MAX_CAPTURES];
        if !group.pattern.as_ref().is_some_and(|p| p.exec_buf(name, &mut captures, 0)) {
            continue;
        }
        if captures[MAX_CAPTURES - 1].is_some() {
            warning!("pseudo-merge regex from config has too many capture groups (max={})", MAX_CAPTURES - 2);
        }
        let mut group_name = Vec::new();
        for m in captures[usize::from(group.captures)..].iter().flatten() {
            if !group_name.is_empty() {
                group_name.push(b'-');
            }
            group_name.extend_from_slice(&name[m.start..m.end]);
        }
        let matches = group.matches.get_or_insert(group_name);
        if c.date() <= group.stable_threshold {
            matches.stable.push(c);
        } else if c.date() <= group.threshold && !has_bitmap {
            matches.unstable.push(c);
        }
    }
}

const MIN_PSEUDO_MERGE_SIZE: u32 = 8;

fn select_pseudo_merges_1(writer: &mut BitmapWriter, group: &PseudoMergeGroup, matches: &PseudoMergeMatches) {
    // Creates a pseudo-merge of the commits, unless there are none, and keeps our
    // mapping of commits -> pseudo-merge(s) which include them up-to-date.
    let mut push = |commits: &mut dyn Iterator<Item = CommitRef>| {
        let merge = writer.repo.parsed_objects.alloc_commit_node(&writer.repo.hash_algo().null_oid());
        merge.object.set_parsed(true);
        merge.object.set_flags(BITMAP_PSEUDO_MERGE);
        let mut p = merge.parents_cell();
        for c in commits {
            writer.pseudo_merge_commits.entry(c.object.oid).or_default().push(writer.pseudo_merges_nr);
            p = list_append(c, p);
        }
        if merge.parents().is_some() {
            writer.push_commit(merge, true);
            writer.pseudo_merges_nr += 1;
        }
    };

    // make pseudo merges for stable commits
    for chunk in matches.stable.chunks(group.stable_size as usize) {
        push(&mut chunk.iter().copied());
    }

    // make up to group.max_merges pseudo merges for unstable commits
    if matches.stable.is_empty() && matches.unstable.is_empty() {
        return; // all tips in this group already have bitmaps
    }
    let nr = matches.unstable.len();
    let rate = (1.0 / group.sample_rate) as u32 as usize;
    let mut j = 0;
    for i in 0..group.max_merges {
        let size = group.size(nr, i);
        let end = if size < MIN_PSEUDO_MERGE_SIZE { nr } else { j + size as usize };
        // Account for the sample rate, since not every candidate from
        // the set of stable commits will be included as a pseudo-merge
        // parent.
        push(&mut (j..end.min(nr)).filter(|j| j % rate == 0).map(|j| matches.unstable[j]));
        j = end;
        if end >= nr {
            break;
        }
    }
}

/// `select_pseudo_merges()`
pub fn select_pseudo_merges(writer: &mut BitmapWriter, to_pack: &PackingData) {
    if writer.pseudo_merge_groups.is_empty() {
        return;
    }
    let r = writer.repo;
    let mut groups = std::mem::take(&mut writer.pseudo_merge_groups);
    let mut progress =
        writer.show_progress.then(|| start_progress(r, "Selecting pseudo-merge commits", groups.len() as u64));

    get_main_ref_store(r).for_each_ref(&mut |ref_| {
        let oid = ref_.get_peeled_oid(r).unwrap_or(ref_.oid);
        find_pseudo_merge_group_for_ref(writer, to_pack, &mut groups, ref_.name, &oid);
        0
    });

    for (i, item) in (1..).zip(&mut groups.items) {
        let group = item.util.as_mut().expect("each item has a group");
        for mut matches in std::mem::replace(&mut group.matches, MatchesMap::new()).into_values() {
            matches.stable.sort_by_key(|c| c.date());
            matches.unstable.sort_by_key(|c| c.date());
            select_pseudo_merges_1(writer, group, &matches);
        }
        if let Some(progress) = &mut progress {
            progress.display(i);
        }
    }
    if let Some(progress) = progress {
        progress.stop();
    }
    writer.pseudo_merge_groups = groups;
}

/// `struct pseudo_merge`: a pseudo-merge in a bitmap file.
pub struct PseudoMerge {
    pub at: u64,
    /// The bitmap of its parents and the position of the one of its objects;
    /// `Some(None)` if it is damaged.
    commits: OnceCell<Option<(EwahBitmap, usize)>>,
    bitmap: OnceCell<Option<Rc<EwahBitmap>>>,
    /// Whether the pseudo-merge has been used.
    pub satisfied: Cell<bool>,
}

/// `struct pseudo_merge_map`: the pseudo-merges of a bitmap file, which are read
/// when needed.
#[derive(Default)]
pub struct PseudoMergeMap {
    pub v: Vec<PseudoMerge>,
    map: Option<Rc<Mmap>>,
    /// The commit index: where it starts in the file and its length.
    commits: usize,
    commits_nr: usize,
}

const PSEUDO_MERGE_COMMIT_RAWSZ: usize = 4 + 8;

impl PseudoMergeMap {
    /// Takes over the positions of the pseudo-merges. `None` if the commit index
    /// goes beyond `end`, which C does not check.
    pub(crate) fn new(
        map: &Rc<Mmap>,
        at: impl Iterator<Item = u64>,
        commits: usize,
        commits_nr: usize,
        end: usize,
    ) -> Option<PseudoMergeMap> {
        if commits.checked_add(commits_nr * PSEUDO_MERGE_COMMIT_RAWSZ)? > end {
            return None;
        }
        let new =
            |at| PseudoMerge { at, commits: OnceCell::new(), bitmap: OnceCell::new(), satisfied: Cell::new(false) };
        Some(PseudoMergeMap { v: at.map(new).collect(), map: Some(Rc::clone(map)), commits, commits_nr })
    }

    fn data(&self) -> &[u8] {
        self.map.as_ref().map_or(&[], |map| map)
    }

    /// `use_pseudo_merge()`: the bitmap of the parents. Unlike in C, a damaged one
    /// is not used.
    pub fn commits<'a>(&self, merge: &'a PseudoMerge) -> Option<&'a EwahBitmap> {
        let load = || {
            let mut pos = usize::try_from(merge.at).unwrap_or(usize::MAX);
            Some((read_bitmap(self.data(), &mut pos)?, pos))
        };
        merge.commits.get_or_init(load).as_ref().map(|(commits, _)| commits)
    }

    /// `pseudo_merge_bitmap()`
    pub fn bitmap(&self, merge: &PseudoMerge) -> Option<Rc<EwahBitmap>> {
        self.commits(merge)?;
        let load = || {
            let mut pos = merge.commits.get()?.as_ref()?.1;
            read_bitmap(self.data(), &mut pos).map(Rc::new)
        };
        merge.bitmap.get_or_init(load).clone()
    }

    fn pseudo_merge_at(&self, oid: &ObjectId, want: u64) -> Option<&PseudoMerge> {
        match self.v.binary_search_by_key(&want, |merge| merge.at) {
            Ok(i) => Some(&self.v[i]),
            Err(_) => {
                warning!("could not find pseudo-merge for commit {} at offset {}", oid, want);
                None
            }
        }
    }

    /// `pseudo_merge_ext_at()`: the number of pseudo-merges of a commit, whose
    /// positions follow.
    fn pseudo_merge_ext_at(&self, at: u64) -> Option<u32> {
        let size = self.data().len() as u64;
        if at >= size {
            error!("extended pseudo-merge read out-of-bounds ({} >= {})", at, size);
            return None;
        }
        if at + 4 >= size {
            error!("extended pseudo-merge entry is too short ({} >= {})", at + 4, size);
            return None;
        }
        Some(get_be32(self.data(), at as usize))
    }

    fn nth_pseudo_merge_ext(&self, ext: u64, n: u32) -> Option<u64> {
        let size = self.data().len() as u64;
        let at = ext + 4 + 8 * u64::from(n);
        // C does not check where the position itself is.
        let ofs = if at + 8 <= size { get_be64(self.data(), at as usize) } else { at };
        if ofs >= size {
            error!("out-of-bounds read: ({} >= {})", ofs, size);
            return None;
        }
        Some(ofs)
    }

    fn apply_pseudo_merge(&self, merge: &PseudoMerge, result: &mut Bitmap, roots: Option<&mut Bitmap>) -> bool {
        if merge.satisfied.get() {
            return false;
        }
        let of = roots.as_deref().unwrap_or(result);
        if !self.commits(merge).is_some_and(|commits| commits.is_subset(of)) {
            return false;
        }
        let Some(bitmap) = self.bitmap(merge) else { return false };
        result.or_ewah(&bitmap);
        if let Some(roots) = roots {
            roots.or_ewah(&bitmap);
        }
        merge.satisfied.set(true);
        true
    }

    /// Where the pseudo-merges of a commit are, given by its bit position.
    fn find_pseudo_merge(&self, pos: u32) -> Option<u64> {
        let (table, _) = self.data().get(self.commits..)?.as_chunks::<PSEUDO_MERGE_COMMIT_RAWSZ>();
        let table = &table[..self.commits_nr];
        table.binary_search_by_key(&pos, |entry| get_be32(entry, 0)).ok().map(|i| get_be64(&table[i], 4))
    }

    /// `apply_pseudo_merges_for_commit()`: the number of pseudo-merges that were
    /// added to the result.
    pub fn apply_pseudo_merges_for_commit(&self, result: &mut Bitmap, oid: &ObjectId, commit_pos: u32) -> u32 {
        const EXTENDED: u64 = 1 << 63;
        let Some(at) = self.find_pseudo_merge(commit_pos) else { return 0 };
        let mut ret = 0;
        if at & EXTENDED != 0 {
            let ext = at & !EXTENDED;
            let Some(nr) = self.pseudo_merge_ext_at(ext) else {
                warning!("could not read extended pseudo-merge table for commit {}", oid);
                return ret;
            };
            for i in 0..nr {
                let merge = self.nth_pseudo_merge_ext(ext, i).and_then(|at| self.pseudo_merge_at(oid, at));
                let Some(merge) = merge else { return ret };
                ret += u32::from(self.apply_pseudo_merge(merge, result, None));
            }
        } else if let Some(merge) = self.pseudo_merge_at(oid, at) {
            ret += u32::from(self.apply_pseudo_merge(merge, result, None));
        }
        if ret > 0 {
            self.cascade_pseudo_merges(result, None);
        }
        ret
    }

    /// `cascade_pseudo_merges()`: applies pseudo-merges until none of the others
    /// is covered by the roots or else the result.
    pub fn cascade_pseudo_merges(&self, result: &mut Bitmap, mut roots: Option<&mut Bitmap>) -> u32 {
        let mut ret = 0;
        loop {
            let before = ret;
            for merge in &self.v {
                ret += u32::from(self.apply_pseudo_merge(merge, result, roots.as_deref_mut()));
            }
            if ret == before {
                return ret;
            }
        }
    }

    /// `pseudo_merge_for_parents()`
    ///
    /// NOTE: this loop is quadratic in the worst-case (where no
    /// matching pseudo-merge bitmaps are found), but in practice
    /// this is OK for a few reasons:
    ///
    ///   - Rejecting pseudo-merge bitmaps that do not match the
    ///     given commit is done quickly (i.e. `equals_ewah()`
    ///     returns early when we know the two bitmaps aren't equal.
    ///
    ///   - Already matched pseudo-merge bitmaps (which we track with
    ///     the `satisfied` bit here) are skipped as potential
    ///     candidates.
    ///
    ///   - The number of pseudo-merges should be small (in the
    ///     hundreds for most repositories).
    pub fn pseudo_merge_for_parents(&self, parents: &Bitmap) -> Option<&PseudoMerge> {
        let found = self.v.iter().find(|merge| {
            !merge.satisfied.get() && self.commits(merge).is_some_and(|commits| parents.equals_ewah(commits))
        })?;
        found.satisfied.set(true);
        Some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_in_patterns() {
        for (pattern, want) in [
            ("^refs/", false),
            ("^refs/(heads|tags)/", true),
            ("^a\\(b", false),
            ("^[(]", false),
            ("^[](]x", false),
            ("^[^](]x(y)", true),
            ("^[[:alpha:](]", false),
            ("^[[:alpha:]](x)", true),
        ] {
            assert_eq!(has_groups(pattern.as_bytes()), want, "{pattern}");
        }
    }

    #[test]
    fn sizes_of_groups() {
        let mut group = PseudoMergeGroup { max_merges: 6, decay: 2.0, ..Default::default() };
        assert_eq!([0, 1, 2, 3, 4, 5].map(|i| group.size(10_000, i)), [6705, 1676, 745, 419, 268, 186]);
        group.decay = 0.0;
        assert_eq!(group.size(600, 3), 100);
    }
}
