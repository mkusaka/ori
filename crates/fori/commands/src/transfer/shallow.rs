//! Only the recorded commit's parent edges may be missing; a tag, tree or
//! wanted tip never gets a waiver.
use crate::effects::shallow::{Prepared, prepare};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, History};
use fori_net::protocol::Depth;
use fori_odb::{Connectivity, ObjectStore};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) fn revisions(since: Option<&[u8]>, exclusions: &[&[u8]]) -> Result<Depth> {
    let since = since.map(timestamp).transpose()?;
    let mut exclude = Vec::with_capacity(exclusions.len());
    for &name in exclusions {
        if !Depth::valid_exclusion(name) {
            return Err(Error::invalid("invalid shallow exclusion"));
        }
        exclude.push(name.to_vec());
    }
    Ok(Depth::Revisions { since, exclude })
}

fn timestamp(raw: &[u8]) -> Result<u64> {
    if raw.is_empty() || raw.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid shallow revision"));
    }
    // A bare eight-digit number is below Git's timestamp threshold and
    // too large for a date component. Approxidate leaves the clock at now.
    let text = std::str::from_utf8(raw).map_err(|_| Error::invalid("invalid shallow date"))?;
    let compact = raw.len() == 8 && !raw.starts_with(b"0") && raw.iter().all(u8::is_ascii_digit);
    let now = std::env::var("GIT_TEST_DATE_NOW").ok().and_then(|v| v.parse().ok());
    if compact && let Some(now) = now {
        return Ok(now);
    }
    // Approxidate keeps the current local time of day for a bare calendar date.
    let dated;
    let text = if raw.len() == 10 && raw[4] == b'-' && raw[7] == b'-' {
        let clock = now
            .and_then(|s| jiff::Timestamp::from_second(s.try_into().ok()?).ok())
            .unwrap_or_else(jiff::Timestamp::now)
            .to_zoned_datetime(fori_repo::local_zone());
        dated = format!("{text} {}", clock.strftime("%H:%M:%S"));
        &dated
    } else if compact {
        ""
    } else {
        text
    };
    let date = fori_repo::parse_date(text).map_err(|_| Error::unsupported("shallow date"))?;
    date.split_once(' ')
        .and_then(|(seconds, _)| seconds.parse().ok())
        .ok_or_else(|| Error::invalid("invalid shallow date"))
}

pub(crate) fn number(raw: &[u8]) -> Result<NonZeroU32> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|n| n.parse::<NonZeroU32>().ok())
        .filter(|n| n.get() <= i32::MAX as u32)
        .ok_or_else(|| Error::invalid("depth must be a positive number"))
}

pub(crate) fn read<H: HashKind>(path: &Path) -> Result<Vec<Id<H>>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("read shallow file", path, e)),
    };
    data.split_inclusive(|&b| b == b'\n')
        .map(|line| {
            Id::from_hex(line.strip_suffix(b"\n").unwrap_or(line))
                .ok_or_else(|| Error::corrupt("invalid shallow boundary"))
        })
        .collect()
}

pub(crate) struct Boundary<H: HashKind> {
    path: PathBuf,
    pub original: Vec<Id<H>>,
    current: BTreeSet<Id<H>>,
    // Non-depth requests append new roots in server order, not object ID order.
    additions: Option<Vec<Id<H>>>,
}

impl<H: HashKind> Boundary<H> {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn current(&self) -> &BTreeSet<Id<H>> {
        &self.current
    }
    pub(crate) fn publication_order(&self) -> Vec<Id<H>> {
        let Some(added) = &self.additions else {
            return self.current.iter().copied().collect();
        };
        let mut roots = self.original.clone();
        roots.sort_unstable();
        roots.dedup();
        roots.extend_from_slice(added);
        roots.retain(|id| self.current.contains(id));
        roots
    }
    pub(super) fn open(dir: &Path, depth: Option<Depth>) -> Result<Self> {
        Self::from_file(dir.join("shallow"), depth)
    }
    pub(crate) fn from_file(path: PathBuf, depth: Option<Depth>) -> Result<Self> {
        if path.is_symlink() {
            return Err(Error::invalid("symbolic shallow file"));
        }
        let original = read(&path)?;
        if original.is_empty() && matches!(depth, Some(Depth::Unshallow)) {
            return Err(Error::invalid("--unshallow on a complete repository"));
        }
        let current = original.iter().copied().collect();
        Ok(Self { path, original, current, additions: depth.is_none().then(Vec::new) })
    }
    // Run all staged exchanges against a private copy. Keep the original order
    // from the live file for the lock-time comparison, even after unshallowing.
    pub(crate) fn seed_stage(&self, scratch: &Path, store: &ObjectStore<H>) -> Result<()> {
        if !self.current.is_empty() {
            let seed = Self {
                path: scratch.join("shallow"),
                original: Vec::new(),
                current: self.current.clone(),
                additions: None,
            };
            prepare(&seed)?.commit(store)?;
        }
        Ok(())
    }
    pub(crate) fn finish_stage(&mut self, scratch: &Path, update: bool) -> Result<()> {
        let staged = read(&scratch.join("shallow"))?;
        let next = staged.iter().copied().collect::<BTreeSet<_>>();
        if let Some(added) = &mut self.additions {
            // Only a depth request can expose parents. Even --update-shallow is additive.
            if !self.current.is_subset(&next) || !update && self.current != next {
                return Err(Error::invalid("unexpected staged shallow change"));
            }
            added.extend(staged.into_iter().filter(|id| !self.current.contains(id)));
        }
        self.current = next;
        Ok(())
    }
    pub(super) fn change(&mut self, id: Id<H>, add: bool) -> io::Result<()> {
        if add {
            if self.current.insert(id)
                && let Some(added) = &mut self.additions
            {
                added.push(id);
            }
        } else if !self.current.remove(&id) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown unshallow commit"));
        }
        Ok(())
    }
    pub(crate) fn changed(&self) -> bool {
        self.current.len() != self.original.len() || self.original.iter().any(|id| !self.current.contains(id))
    }

    pub(super) fn source_change(&mut self, id: Id<H>, add: bool) -> io::Result<()> {
        if !add {
            return Err(io::Error::other("unexpected unshallow without a depth request"));
        }
        self.change(id, true)
    }

    pub(super) fn exclude_complete(&mut self, store: &ObjectStore<H>) -> Result<()> {
        // A peer may be shallower than us. Never cut off history we
        // already have merely because the peer advertises that boundary.
        let Some(added) = &mut self.additions else { return Ok(()) };
        let mut present = Vec::new();
        store.probe(added, &mut present)?;
        // Git appends roots already stored locally before roots from the pack.
        let mut incoming = Vec::new();
        for (id, found) in std::mem::take(added).into_iter().zip(present) {
            if !found {
                incoming.push(id);
            } else if reachable(store, id, &self.original, &[], None)? {
                self.current.remove(&id);
            } else {
                added.push(id);
            }
        }
        added.extend(incoming);
        Ok(())
    }
    // A server may report boundaries for branches outside the requested history.
    // Walk all requested tips together, stopping at both old and proposed cuts.
    pub(super) fn retain_requested(
        &mut self,
        store: &ObjectStore<H>,
        tips: impl Iterator<Item = Id<H>>,
        filtered_parents: bool,
    ) -> Result<()> {
        use fori_history::{Peel, peel};
        let mut history = History::new(store, Default::default());
        let mut pending = Vec::new();
        for tip in tips {
            let (commit, kind) = peel(store, tip, Peel::Tags, &mut Vec::new())?;
            if kind == ObjectKind::Commit {
                pending.push(history.position(commit)?);
            }
        }
        let mut seen = HashSet::new();
        let mut keep: BTreeSet<_> = self.original.iter().copied().collect();
        while let Some(pos) = pending.pop() {
            if !seen.insert(pos) {
                continue;
            }
            let id = history.id(pos)?;
            // A type filter may omit a path or the root itself. Neither
            // supplies evidence for publishing a new shallow commit.
            if filtered_parents && !store.stored(&id)? {
                continue;
            }
            if self.current.contains(&id) {
                keep.insert(id);
            } else {
                pending.extend_from_slice(history.get(pos)?.parents);
            }
        }
        self.current = keep;
        Ok(())
    }
    pub(super) fn connected(&self, store: &ObjectStore<H>, tip: Id<H>, haves: &[Id<H>]) -> Result<bool> {
        reachable(store, tip, &self.original, haves, Some(&self.current))
    }
    // A dangling commit or subtree is not evidence that its descendants arrived.
    // Only existing tips stop the walk; shallow commits still require their trees.
    pub(super) fn verify_objects(
        &self,
        store: &ObjectStore<H>,
        tips: &[Id<H>],
        haves: &[Id<H>],
        promised: impl FnMut(&Id<H>, ObjectKind) -> Result<bool>,
    ) -> Result<()> {
        let pending = tips.iter().map(|&id| (id, None, false)).collect();
        self.walk_objects(store, pending, haves, HashSet::new(), Some(promised))
    }
    fn walk_objects(
        &self,
        store: &ObjectStore<H>,
        mut pending: Vec<(Id<H>, Option<ObjectKind>, bool)>,
        haves: &[Id<H>],
        negative_trees: HashSet<Id<H>>,
        mut promised: Option<impl FnMut(&Id<H>, ObjectKind) -> Result<bool>>,
    ) -> Result<()> {
        let mut seen = HashSet::new();
        let mut reader = store.reader();
        let mut data = Vec::new();
        let mut excluded = Vec::new();
        // Only the dedicated work probe pays for per-object clocks. Keep
        // range tracing and the normal walk phase measurement separate.
        let detail = std::env::var_os("FORI_TRACE_FETCH_WORK").is_some();
        if detail {
            reader.measure_tree_work();
        }
        let mut headers = Duration::ZERO;
        let mut bodies = Duration::ZERO;
        let mut links = Duration::ZERO;
        let mut trees = 0usize;
        let mut commits = 0usize;
        let mut blobs = 0usize;
        let mut tree_bytes = 0usize;
        let mut inherited_trees = 0usize;
        let mut negative_edges = 0usize;
        let walk = fori_core::trace::region("fetch", "walk_objects");
        while let Some((id, expected, inherited)) = pending.pop() {
            if haves.binary_search(&id).is_ok() || !seen.insert((id, expected)) {
                continue;
            }
            let direct = expected.filter(|kind| promised.is_none() && *kind != ObjectKind::Blob);
            let kind = if let Some(kind) = direct {
                kind
            } else {
                let start = detail.then(Instant::now);
                let header = reader.stored_header(&id);
                if let Some(start) = start {
                    headers += start.elapsed();
                }
                let (kind, _) = match header {
                    Err(err)
                        if expected == Some(ObjectKind::Blob)
                            && matches!(err.reason(), fori_core::Reason::Missing(_))
                            && let Some(promised) = promised.as_mut()
                            && promised(&id, ObjectKind::Blob)? =>
                    {
                        continue;
                    }
                    other => other?,
                };
                if expected.is_some_and(|want| want != kind) {
                    return Err(Error::corrupt(format!("unexpected object type for {id}")));
                }
                if matches!(kind, ObjectKind::Commit | ObjectKind::Tree)
                    && let Some(promised) = promised.as_mut()
                    && promised(&id, kind)?
                {
                    continue;
                }
                kind
            };
            if detail {
                commits += usize::from(kind == ObjectKind::Commit);
                blobs += usize::from(kind == ObjectKind::Blob);
            }
            if kind != ObjectKind::Blob {
                let start = detail.then(Instant::now);
                let actual =
                    if direct.is_some() { reader.stored_body(&id, &mut data)? } else { reader.read(&id, &mut data)? };
                if actual != kind {
                    return Err(Error::corrupt(format!("unexpected object type for {id}")));
                }
                if let Some(start) = start {
                    bodies += start.elapsed();
                    if kind == ObjectKind::Tree {
                        trees += 1;
                        tree_bytes = tree_bytes.saturating_add(data.len());
                    }
                }
                let start = detail.then(Instant::now);
                // Carry the witness on verified tree edges instead of hashing
                // every descendant twice. Shared trees still use the first
                // typed visit, and an inherited edge never bypasses a read.
                let negative = kind == ObjectKind::Tree && (inherited || negative_trees.contains(&id));
                if detail && inherited {
                    inherited_trees += 1;
                }
                let before = excluded.len();
                crate::fsck::links(kind, &data, self.current.contains(&id), |child, kind| {
                    if negative {
                        if kind == ObjectKind::Blob {
                            excluded.push(child);
                            return;
                        }
                        if detail {
                            negative_edges += 1;
                        }
                    }
                    pending.push((child, Some(kind), negative));
                })?;
                if let Some(start) = start {
                    links += start.elapsed();
                }
                // Sample once, after validating the tree. Subsequent tree reads
                // can share the same index as the deferred blob checks.
                const SAMPLE: usize = 96;
                if before < SAMPLE && excluded.len() >= SAMPLE {
                    match reader.prepare_boundary(&excluded[..SAMPLE]) {
                        Ok(Some(bytes)) => fori_core::trace::number("odb", "boundary_index_bytes", bytes),
                        Ok(None) => (),
                        // A speculative read cannot decide which edge fails first.
                        Err(_) => fori_core::trace::number("odb", "boundary_index_retry", 1),
                    }
                }
            }
        }
        drop(walk);
        if !excluded.is_empty() {
            // Keep the native wrong-kind refusal even on Git-negative edges.
            // Retry individually on non-blobs, damaged chains or pack movement.
            if let Ok(Some(parsed)) = store.packed_blob_headers(&excluded) {
                fori_core::trace::number("fetch", "boundary_headers", parsed);
                fori_core::trace::number("fetch", "boundary_blob_edges", excluded.len());
            } else {
                let _retry = fori_core::trace::region("fetch", "boundary_retry");
                let mut reader = store.reader();
                for id in excluded {
                    if seen.insert((id, Some(ObjectKind::Blob))) && reader.stored_header(&id)?.0 != ObjectKind::Blob {
                        return Err(Error::corrupt(format!("unexpected object type for {id}")));
                    }
                }
            }
        }
        if detail {
            reader.report_tree_work();
            fori_core::trace::number("fetch", "walk_header_ns", headers.as_nanos());
            fori_core::trace::number("fetch", "walk_body_ns", bodies.as_nanos());
            fori_core::trace::number("fetch", "walk_links_ns", links.as_nanos());
            fori_core::trace::number("fetch", "walk_trees", trees);
            fori_core::trace::number("fetch", "walk_commits", commits);
            fori_core::trace::number("fetch", "walk_blobs", blobs);
            fori_core::trace::number("fetch", "walk_tree_bytes", tree_bytes);
            fori_core::trace::number("fetch", "walk_seed_trees", negative_trees.len());
            fori_core::trace::number("fetch", "walk_negative_edges", negative_edges);
            fori_core::trace::number("fetch", "walk_inherited_trees", inherited_trees);
        }
        fori_core::trace::number("fetch", "closure_reused_lookups", reader.reused_lookups());
        fori_core::trace::number("fetch", "closure_objects", seen.len());
        Ok(())
    }
    pub(super) fn prepare_clone(&mut self, store: &ObjectStore<H>) -> Result<Option<Prepared<'_, H>>> {
        // A shallow server advertises roots of unrelated branches as
        // well. Only record roots present in the verified clone pack.
        if self.current.is_empty() {
            return Ok(None);
        }
        let ids: Vec<_> = self.current.iter().copied().collect();
        let mut present = Vec::new();
        store.probe(&ids, &mut present)?;
        for (id, found) in ids.into_iter().zip(present) {
            if !found {
                self.current.remove(&id);
            }
        }
        self.changed().then(|| prepare(self)).transpose()
    }
    pub(crate) fn links<'a>(&'a self, store: &'a ObjectStore<H>) -> Links<'a, H> {
        Links {
            history: History::new(store, Default::default()),
            boundary: &self.current,
            frontier: None,
            parents: HashMap::new(),
            pending_blobs: None,
            external: false,
            deferred: None,
        }
    }
    pub(super) fn verify_frontier(
        &self,
        store: &ObjectStore<H>,
        links: Option<Links<'_, H>>,
        tips: &[Id<H>],
        haves: &[Id<H>],
        (ordinary, existing_promises): (bool, bool),
        mut promised: impl FnMut(&Id<H>, ObjectKind) -> Result<bool>,
    ) -> Result<()> {
        // An older, unchanged shallow cut does not remove this edge. A
        // shallow tip itself has no parent, even if the raw bytes name one.
        let negative = if ordinary
            && !haves.is_empty()
            && let [tip] = tips
            && !self.current.contains(tip)
            && !self.changed()
        {
            negative_trees(store, tip, haves, links.as_ref()).unwrap_or_default()
        } else {
            HashSet::new()
        };
        // An unrelated pack member may lead to an incomplete local subtree.
        // On failure walk only the requested tips, as before.
        if let Some(roots) = links.and_then(|links| links.frontier) {
            let pending = roots.into_iter().map(|(id, kind)| (id, kind, false)).collect();
            if self.walk_objects(store, pending, haves, negative, existing_promises.then_some(&mut promised)).is_ok() {
                return Ok(());
            }
            return self.verify_objects(store, tips, haves, promised);
        }
        let pending = tips.iter().map(|&id| (id, None, false)).collect();
        self.walk_objects(store, pending, haves, negative, existing_promises.then_some(promised))
    }
}

// Only a verified parent edge to a stop can supply a witness, either
// directly from the wanted commit or through its kept, received chain.
fn negative_trees<H: HashKind>(
    store: &ObjectStore<H>,
    tip: &Id<H>,
    haves: &[Id<H>],
    links: Option<&Links<'_, H>>,
) -> Result<HashSet<Id<H>>> {
    let _witness = fori_core::trace::region("fetch", "negative_trees");
    let mut trees = HashSet::new();
    let mut reader = store.reader();
    let mut data = Vec::new();
    if reader.stored_header(tip)?.0 != ObjectKind::Commit || reader.read(tip, &mut data)? != ObjectKind::Commit {
        return Ok(trees);
    }
    let direct = Commit::<H>::parse(&data)?.parents().find(|id| haves.binary_search(id).is_ok());
    let Some(parent) = direct.or_else(|| links?.linear_stop(*tip, haves)) else {
        return Ok(trees);
    };
    if reader.stored_header(&parent)?.0 != ObjectKind::Commit || reader.read(&parent, &mut data)? != ObjectKind::Commit
    {
        return Ok(trees);
    }
    let root = Commit::<H>::parse(&data)?.tree;
    if reader.stored_header(&root)?.0 == ObjectKind::Tree && reader.read(&root, &mut data)? == ObjectKind::Tree {
        trees.insert(root);
        crate::fsck::links(ObjectKind::Tree, &data, false, |id, kind| {
            if kind == ObjectKind::Tree {
                trees.insert(id);
            }
        })?;
    }
    Ok(trees)
}

// A previous shallow refusal can leave the entire pack dangling. Object
// presence alone must not turn the next fetch into a successful ref update.
fn reachable<H: HashKind>(
    store: &ObjectStore<H>,
    tip: Id<H>,
    original: &[Id<H>],
    haves: &[Id<H>],
    incoming: Option<&BTreeSet<Id<H>>>,
) -> Result<bool> {
    use fori_history::{Peel, peel};
    let (commit, kind) = peel(store, tip, Peel::Tags, &mut Vec::new())?;
    if kind != ObjectKind::Commit {
        return Ok(true);
    }
    let mut history = History::new(store, Default::default());
    let mut pending = vec![history.position(commit)?];
    let mut seen = std::collections::HashSet::new();
    while let Some(pos) = pending.pop() {
        if !seen.insert(pos) {
            continue;
        }
        let id = history.id(pos)?;
        if haves.binary_search(&id).is_ok() || original.contains(&id) {
            continue;
        }
        // Even a parentless commit can be advertised as a new boundary.
        // A complete pack does not authorize an implicit shallow update.
        if incoming.is_some_and(|roots| roots.contains(&id)) || !store.stored(&id)? {
            return Ok(false);
        }
        pending.extend_from_slice(history.get(pos)?.parents);
    }
    Ok(true)
}

#[cfg(test)]
mod chain;

// Bound both retained edges and speculative work independently of pack size.
const MAX_CHAIN: usize = 64;

pub(crate) struct Links<'a, H: HashKind> {
    history: History<'a, H>,
    boundary: &'a BTreeSet<Id<H>>,
    frontier: Option<HashSet<(Id<H>, Option<ObjectKind>)>>,
    parents: HashMap<Id<H>, Id<H>>,
    pending_blobs: Option<HashSet<Id<H>>>,
    pub(super) external: bool,
    pub(super) deferred: Option<HashSet<(Id<H>, ObjectKind)>>,
}
impl<H: HashKind> Links<'_, H> {
    pub(super) fn batch_blobs(&mut self) {
        self.pending_blobs = Some(HashSet::new());
    }

    pub(super) fn finish_blobs(&mut self, store: &ObjectStore<H>) -> Result<()> {
        let Some(blobs) = self.pending_blobs.take() else { return Ok(()) };
        let _check = fori_core::trace::region("fetch", "check_omitted_blobs");
        let mut ids: Vec<_> = blobs.into_iter().collect();
        ids.sort_unstable();
        let mut present = Vec::new();
        // Keep both observations of absent objects and the stored-type check
        // for any present object, but refresh the pack list once per batch.
        for _ in 0..2 {
            if ids.is_empty() {
                break;
            }
            store.probe(&ids, &mut present)?;
            for (id, &found) in ids.iter().zip(&present) {
                if found {
                    match self.check(id, ObjectKind::Blob) {
                        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => (),
                        result => result?,
                    }
                }
            }
            let mut found = present.iter();
            ids.retain(|_| found.next() == Some(&false));
        }
        Ok(())
    }

    pub(super) fn track(&mut self, tips: &[Id<H>]) {
        self.frontier = Some(tips.iter().map(|&id| (id, None)).collect());
    }

    fn linear_stop(&self, mut id: Id<H>, haves: &[Id<H>]) -> Option<Id<H>> {
        let roots = self.frontier.as_ref()?;
        if self.parents.len() == MAX_CHAIN {
            return None;
        }
        // Pack order need not be ancestry order. Never choose an external
        // parent just because another received commit happens to name it.
        for _ in 0..self.parents.len() {
            let &parent = self.parents.get(&id)?;
            if haves.binary_search(&parent).is_ok() {
                return roots.contains(&(parent, Some(ObjectKind::Commit))).then_some(parent);
            }
            id = parent;
        }
        None
    }
}
impl<H: HashKind> Connectivity<H> for Links<'_, H> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        // The resolver calls check only for links outside the resolved pack.
        self.external = true;
        if let Some(deferred) = &mut self.deferred {
            deferred.insert((*id, expected));
            return Ok(());
        }
        if expected == ObjectKind::Blob
            && let Some(pending) = &mut self.pending_blobs
            && pending.len() < 65_536
        {
            pending.insert(*id);
            return Ok(());
        }
        let edge = (*id, Some(expected));
        if self.frontier.as_ref().is_some_and(|roots| roots.contains(&edge)) {
            return Ok(());
        }
        self.history.check(id, expected)?;
        if let Some(roots) = &mut self.frontier {
            roots.insert(edge);
        }
        Ok(())
    }
    fn received(&mut self, id: Id<H>, kind: ObjectKind, body: Option<&[u8]>) {
        let Some(roots) = &mut self.frontier else { return };
        roots.remove(&(id, None));
        // The receiver can suppress fsck diagnostics (e.g. unsorted trees).
        // Keep the closure walk's structural parser, using the bytes already in hand.
        let Some(data) = body else { return };
        let mut parent = None;
        let mut merge = false;
        let result = crate::fsck::links::<H>(kind, data, self.boundary.contains(&id), |child, expected| {
            if kind == ObjectKind::Commit && expected == ObjectKind::Commit && parent.replace(child).is_some() {
                merge = true;
            }
        });
        if result.is_err() {
            self.frontier = None;
        } else if !merge
            && self.parents.len() < MAX_CHAIN
            && let Some(parent) = parent
        {
            self.parents.insert(id, parent);
        }
    }
    fn check_parent(&mut self, commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        if self.boundary.contains(commit) {
            return Ok(());
        }
        self.check(parent, ObjectKind::Commit)
    }
}
