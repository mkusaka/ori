use super::options::Detection;
use crate::stage;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    Change, Item,
    text::{
        is_binary,
        rename::{self, File, MAX_SCORE, Signature},
    },
};
use fori_odb::{Batch, Body, ObjectStore};
use std::ops::Range;

#[derive(Default)]
pub(crate) struct Limit {
    pub needed: usize,
    pub degraded: bool,
    pub checked: bool,
}

#[derive(Clone)]
pub(crate) struct Pair<H: HashKind> {
    pub path: Range<usize>,
    pub from: Option<Range<usize>>,
    pub old: Item<H>,
    pub new: Item<H>,
    pub status: u8,
    pub score: u16,
    pub unknown: bool,
    pub dirty: [u8; 2],
}

impl<H: HashKind> Pair<H> {
    pub(super) fn directory(&self) -> bool {
        self.old.mode == fori_diff::DIRECTORY || self.new.mode == fori_diff::DIRECTORY
    }

    // A rewrite replaces one path. Blob and filesystem comparisons can have two labels.
    pub(super) fn rewrite_candidate(&self) -> bool {
        self.from.is_none() && self.status == b'M' && self.old.mode & 0o170000 == 0o100000 && self.old.id != self.new.id
    }

    fn break_candidate(&self) -> bool {
        self.rewrite_candidate() || self.break_link()
    }

    fn break_link(&self) -> bool {
        self.from.is_none() && self.status == b'T' && (self.old.mode == 0o120000 || self.new.mode == 0o120000)
    }

    pub(super) fn rename_source(&self, mode: Detection) -> bool {
        self.status == b'D'
            || mode == Detection::Copies && self.old.mode != 0 && matches!(self.status, b'M' | b'T' | b'=' | b'U')
    }

    pub(super) fn filter_status(&self) -> u8 {
        if self.status == b'M' && self.score != 0 { b'B' } else { self.status }
    }
}

#[derive(Default)]
pub(crate) struct Queue<H: HashKind> {
    pub paths: Vec<u8>,
    pub pairs: Vec<Pair<H>>,
    bodies: Vec<u8>,
    spans: std::collections::HashMap<Id<H>, Range<usize>>,
}

pub(crate) fn name(bytes: &[u8], span: Range<usize>) -> Result<&[u8]> {
    bytes.get(span).ok_or_else(|| Error::corrupt("missing diff path"))
}

impl<H: HashKind> Queue<H> {
    pub(crate) fn add(&mut self, mut change: Change<'_, H>, reverse: bool) {
        if reverse {
            std::mem::swap(&mut change.before, &mut change.after);
        }
        let empty = Item { mode: 0, id: Id::null() };
        let start = self.paths.len();
        self.paths.extend_from_slice(change.path);
        self.pairs.push(Pair {
            path: start..self.paths.len(),
            from: None,
            old: change.before.unwrap_or(empty),
            new: change.after.unwrap_or(empty),
            status: stage::letter(change),
            score: 0,
            unknown: false,
            dirty: *b"..",
        });
    }

    pub(super) fn blobs(&mut self, from: &[u8], old: Item<H>, to: &[u8], new: Item<H>) {
        fn label(rev: &[u8]) -> &[u8] {
            rev.splitn(2, |&c| c == b':').nth(1).unwrap_or(rev)
        }
        let (from, path) = (label(from), label(to));
        self.add(Change { path, before: Some(old), after: (new.mode != 0).then_some(new), unmerged: false }, false);
        if from != path
            && let Some(pair) = self.pairs.last_mut()
        {
            let start = self.paths.len();
            self.paths.extend_from_slice(from);
            pair.from = Some(start..self.paths.len());
        }
    }

    pub(super) fn filter(&mut self, opts: &super::Options) {
        // Whole-queue decisions need the pickaxe results before filtering by status.
        if opts.pickaxe_all || opts.pickaxe.is_some() && opts.statuses.all_or_none() {
            return;
        }
        self.filter_status(opts);
    }

    pub(super) fn filter_objects(&mut self, opts: &super::Options) {
        if !opts.find_objects.is_empty() {
            self.pairs.retain(|p| {
                // Pickaxe sees the worktree side before patch generation computes its ID.
                [(p.old, opts.reverse), (p.new, !opts.reverse)].into_iter().any(|(item, work)| {
                    let id = if work && p.unknown { Id::null() } else { item.id };
                    item.mode != 0 && opts.find_objects.contains(id.as_bytes())
                })
            });
        }
    }

    pub(super) fn filter_status(&mut self, opts: &super::Options) {
        let matches = |p: &Pair<H>| opts.statuses.matches(p.filter_status());
        if opts.statuses.all_or_none() {
            if !self.pairs.iter().any(matches) {
                self.clear();
            }
        } else if opts.statuses.active() {
            self.pairs.retain(matches);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pairs.clear();
        self.paths.clear();
        self.spans.clear();
        self.bodies.clear();
    }

    pub(crate) fn remember(&mut self, id: Id<H>, data: &[u8]) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.spans.entry(id) {
            let start = self.bodies.len();
            self.bodies.extend_from_slice(data);
            e.insert(start..self.bodies.len());
        }
    }

    pub(super) fn content(&self, id: Id<H>) -> Option<&[u8]> {
        self.spans.get(&id).and_then(|s| self.bodies.get(s.clone()))
    }

    /// Append unchanged sources only when copies have somewhere to go.
    /// They participate in scoring but never appear as output records.
    pub(super) fn unchanged(
        &mut self,
        trees: &impl fori_diff::ReadTrees<H>,
        tree: Option<Id<H>>,
        includes: impl FnMut(&[u8]) -> Result<bool>,
        opts: &super::Options,
    ) -> Result<()> {
        if !opts.harder || opts.detection != Detection::Copies {
            return Ok(());
        }
        self.collect_sources(trees, tree, includes, opts.max_depth, opts.break_rewrites)
    }

    pub(super) fn copy_source(&mut self, path: &[u8], item: Item<H>) {
        let start = self.paths.len();
        self.paths.extend_from_slice(path);
        self.pairs.push(Pair {
            path: start..self.paths.len(),
            from: None,
            old: item,
            new: item,
            status: b'=',
            score: 0,
            unknown: false,
            dirty: *b"..",
        });
    }

    pub(crate) fn copy_sources(
        &mut self,
        trees: &impl fori_diff::ReadTrees<H>,
        tree: Option<Id<H>>,
        includes: impl FnMut(&[u8]) -> Result<bool>,
        max_depth: usize,
    ) -> Result<()> {
        self.collect_sources(trees, tree, includes, max_depth, false)
    }

    fn collect_sources(
        &mut self,
        trees: &impl fori_diff::ReadTrees<H>,
        tree: Option<Id<H>>,
        mut includes: impl FnMut(&[u8]) -> Result<bool>,
        max_depth: usize,
        rewrites: bool,
    ) -> Result<()> {
        // A later break can create an add even if every input path already existed.
        if tree.is_none() || !self.pairs.iter().any(|p| p.status == b'A' || rewrites && p.break_candidate()) {
            return Ok(());
        }
        let mut changed = std::collections::HashSet::new();
        for p in &self.pairs {
            changed.insert(name(&self.paths, p.path.clone())?.to_vec());
        }
        fori_diff::tree_to_tree_with_limit(trees, tree, None, max_depth, |c| {
            if !changed.contains(c.path)
                && includes(c.path)?
                && let Some(item) = c.before
            {
                self.copy_source(c.path, item);
            }
            Ok(())
        })
    }

    pub(super) fn detect_changes(&mut self, store: &ObjectStore<H>, opts: &super::Options) -> Result<Limit> {
        if !opts.queue_rewrites() {
            return self.detect_configured(store, opts.detection, opts);
        }
        let mut original = std::collections::HashMap::new();
        let mut reader = store.reader();
        let (mut old, mut new) = (Vec::new(), Vec::new());
        let empty = Item { mode: 0, id: Id::null() };
        for mut p in std::mem::take(&mut self.pairs) {
            let score = if p.break_link() {
                Some(100)
            } else if p.rewrite_candidate() {
                for (id, buf) in [(p.old.id, &mut old), (p.new.id, &mut new)] {
                    if let Some(bytes) = self.content(id) {
                        buf.clear();
                        buf.extend_from_slice(bytes);
                    } else if reader.read(&opts.blob_id(id)?, buf)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected rewrite blob"));
                    }
                }
                super::rewrite::score(&old, &new, opts.break_scores)
            } else {
                None
            };
            if let Some(score) = score {
                p.score = score;
                if opts.detection == Detection::Off {
                    self.pairs.push(p);
                    continue;
                }
                original.insert(p.path.start, p.clone());
                self.pairs.push(Pair { status: b'D', new: empty, ..p.clone() });
                p.status = b'A';
                p.old = empty;
                p.score = 0;
            }
            self.pairs.push(p);
        }
        let needed = self.detect_configured(store, opts.detection, opts)?;
        // The two halves share a path span. Only a matched destination
        // replaces the original; a surviving source was copied, not moved.
        self.pairs.retain_mut(|p| {
            if let Some(saved) = original.get(&p.path.start) {
                match p.status {
                    b'D' => return false,
                    b'R' | b'C' => {
                        original.remove(&p.path.start);
                    }
                    _ => *p = saved.clone(),
                }
            }
            true
        });
        for p in &mut self.pairs {
            if p.status == b'R' && p.from.as_ref().is_some_and(|s| original.contains_key(&s.start)) {
                p.status = b'C';
            }
        }
        Ok(needed)
    }

    pub(crate) fn detect(
        &mut self,
        store: &ObjectStore<H>,
        mode: Detection,
        minimum: u16,
        limit: usize,
    ) -> Result<Limit> {
        self.detect_with(Some(store), mode, minimum, limit, false, None).map(Option::unwrap_or_default)
    }

    pub(super) fn detect_configured(
        &mut self,
        store: &ObjectStore<H>,
        mode: Detection,
        opts: &super::Options,
    ) -> Result<Limit> {
        self.detect_with(Some(store), mode, opts.threshold, opts.limit, opts.no_rename_empty, Some(opts))
            .map(Option::unwrap_or_default)
    }
    // Raw filesystem output includes IDs only when both candidate sets existed.
    pub(super) fn detect_with(
        &mut self,
        store: Option<&ObjectStore<H>>,
        mode: Detection,
        minimum: u16,
        limit: usize,
        no_empty: bool,
        opts: Option<&super::Options>,
    ) -> Result<Option<Limit>> {
        if mode == Detection::Off {
            return Ok(None);
        }
        let empty = no_empty.then(|| fori_core::hash_object::<H>(ObjectKind::Blob, b"")).transpose()?;
        let mut dst = Vec::new();
        let mut sources = Vec::new();
        let mut destinations = Vec::new();
        for (i, p) in self.pairs.iter().enumerate() {
            if empty == Some(if p.status == b'A' { p.new.id } else { p.old.id }) {
                continue;
            }
            if p.rename_source(mode) {
                sources.push(i);
            }
            if p.status == b'A' {
                destinations.push(i);
                dst.push(File { path: name(&self.paths, p.path.clone())?, id: p.new.id, mode: p.new.mode });
            }
        }
        if sources.is_empty() || dst.is_empty() {
            self.pairs.retain(|p| p.status != b'=');
            return Ok(None);
        }
        // Unchanged sources were appended in a second walk. Restore queue order
        // for ties without disturbing output order or destination ordinals.
        if self.pairs.iter().any(|p| p.status == b'=') {
            sources.sort_unstable_by_key(|&i| self.pairs.get(i).and_then(|p| self.paths.get(p.path.clone())));
        }
        let mut src = Vec::with_capacity(sources.len());
        for &i in &sources {
            let p = self.pairs.get(i).ok_or_else(|| Error::corrupt("invalid rename source"))?;
            let path = p.from.as_ref().unwrap_or(&p.path);
            src.push(File { path: name(&self.paths, path.clone())?, id: p.old.id, mode: p.old.mode });
        }
        // Select exact moves without opening any blobs. The score callback
        // discovers candidates after exact matches and rename limits, so a
        // large exact-only rename never populates a signature cache.
        let threshold = if minimum == 0 { MAX_SCORE / 2 } else { minimum };
        let mut sizes = std::collections::HashMap::new();
        let mut size = |id| -> Result<u64> {
            if let Some(bytes) = self.content(id) {
                return Ok(bytes.len() as u64);
            }
            if let Some(&len) = sizes.get(&id) {
                return Ok(len);
            }
            let input = opts.map_or(Ok(id), |opts| opts.blob_id(id))?;
            let (kind, len) = store.ok_or_else(|| Error::corrupt("missing rename input"))?.header(&input)?;
            if kind != ObjectKind::Blob {
                return Err(Error::corrupt("expected rename blob"));
            }
            sizes.insert(id, len);
            Ok(len)
        };
        let mut needed = std::collections::HashSet::new();
        let mut ids = Vec::new();
        let mut signatures = std::collections::HashMap::<Id<H>, Signature>::new();
        let (matches, degraded) = loop {
            ids.clear();
            let mut failure = None;
            let score = |a: usize, b: usize| {
                let (Some(old), Some(new)) = (src.get(a), dst.get(b)) else { return 0 };
                if let (Some(x), Some(y)) = (signatures.get(&old.id), signatures.get(&new.id)) {
                    return x.score_at(y, threshold);
                }
                // Reject impossible pairs before scheduling either body, including streamed blobs.
                if failure.is_some() {
                    return 0;
                }
                match size(old.id).and_then(|a| size(new.id).map(|b| rename::possible(a, b, threshold))) {
                    Ok(true) => (),
                    Ok(false) => return 0,
                    Err(err) => {
                        failure = Some(err);
                        return 0;
                    }
                }
                for id in [old.id, new.id] {
                    if needed.insert(id) {
                        ids.push(id);
                    }
                }
                0
            };
            let selection = if mode == Detection::Copies {
                let kind = |i: usize| match sources.get(i).and_then(|&slot| self.pairs.get(slot)).map(|p| p.status) {
                    Some(b'D') => rename::CopySource::Deleted,
                    Some(b'=') => rename::CopySource::Unchanged,
                    _ => rename::CopySource::Modified,
                };
                rename::select_copies(&src, &dst, minimum, limit, kind, score)
            } else {
                (rename::select(&src, &dst, minimum, limit, score), false)
            };
            if let Some(err) = failure {
                return Err(err);
            }
            if ids.is_empty() {
                break selection;
            }
            ids.retain(|&id| {
                if let Some(bytes) = self.content(id) {
                    signatures.insert(id, Signature::new(bytes, is_binary(bytes)));
                    false
                } else {
                    true
                }
            });
            if ids.is_empty() {
                continue;
            }
            let mut reader = store.ok_or_else(|| Error::corrupt("missing rename input"))?.reader();
            let mut page = Batch::new(4 * 1024 * 1024);
            let mut buf = Vec::new();
            for group in ids.chunks(64) {
                let input = opts.map_or(Ok(std::borrow::Cow::Borrowed(group)), |opts| opts.blob_inputs(group))?;
                for (&id, result) in group.iter().zip(reader.read_into(&input, &mut page)) {
                    let data = match result? {
                        Body::Bytes(ObjectKind::Blob, bytes) => bytes,
                        Body::Stream(key) if reader.read(&key, &mut buf)? == ObjectKind::Blob => &buf,
                        _ => return Err(Error::corrupt("expected rename blob")),
                    };
                    signatures.insert(id, Signature::new(data, is_binary(data)));
                }
            }
        };
        let bad = || Error::corrupt("invalid rename ordinal");
        // A removed source remains available for copies up to its final
        // destination in queue order, which consumes the deletion as a rename.
        for m in matches.pairs.into_iter().rev() {
            let i = *sources.get(m.source).ok_or_else(bad)?;
            let j = *destinations.get(m.destination).ok_or_else(bad)?;
            let old = self.pairs.get_mut(i).ok_or_else(bad)?;
            let (item, path, status) = (old.old, old.from.as_ref().unwrap_or(&old.path).clone(), old.status);
            if status == b'D' {
                old.status = 0;
            }
            let new = self.pairs.get_mut(j).ok_or_else(bad)?;
            new.old = item;
            // Duplicate subtrees can put both halves of one path in the
            // queue. Matching them cancels the change, not a rename to self.
            if status == b'D' && name(&self.paths, path.clone())? == name(&self.paths, new.path.clone())? {
                new.status = if item == new.new { 0 } else { b'M' };
                continue;
            }
            new.from = Some(path);
            new.status = if status == b'D' { b'R' } else { b'C' };
            new.score = ((u32::from(m.score) * 100) / u32::from(MAX_SCORE)) as u16;
        }
        self.pairs.retain(|p| !matches!(p.status, 0 | b'='));
        Ok(Some(Limit { needed: matches.needed_limit, degraded, checked: matches.checked_limit }))
    }
}
