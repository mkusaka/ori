use crate::{Context, effects::bitmap::Sidecar, fsck};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, History, Need, Page, Peel, peel};
use fori_odb::{BitmapEncoding, ObjectStore, PackIndex, encode_bitmap_rows};
mod pseudo;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;

fn invalid() -> Error {
    Error::corrupt("incomplete bitmap object graph")
}

// A snapshot replaces live ref selection, not the object set or physical order.
fn snapshot<H: HashKind>(
    store: &ObjectStore<H>,
    path: &Path,
    positions: &HashMap<&Id<H>, usize>,
    tips: &mut Vec<Id<H>>,
) -> Result<HashSet<u32>> {
    let data = std::fs::read_to_string(path).map_err(|e| Error::io("read refs snapshot", path, e))?;
    let mut preferred = HashSet::new();
    let mut scratch = Vec::new();
    for line in data.lines() {
        let raw = line.strip_prefix('+').unwrap_or(line);
        let id = Id::<H>::parse(raw.as_bytes()).map_err(|_| Error::invalid(format!("could not parse line: {line}")))?;
        let (id, kind) = peel(store, id, Peel::Tags, &mut scratch)?;
        if kind == ObjectKind::Commit {
            tips.push(id);
            if line.starts_with('+')
                && let Some(&pos) = positions.get(&id)
            {
                preferred.insert(pos as u32);
            }
        }
    }
    Ok(preferred)
}

// Git selects MIDX samples from refs, not detached HEAD or every packed
// commit. Loose tips can still reach a commit inside the selected packs.
fn live_tips<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, tips: &mut Vec<Id<H>>) -> Result<()> {
    let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
    let mut scratch = Vec::new();
    crate::ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
        for row in page.rows() {
            if let Some(id) = crate::ranges::peel(store, row.id, &mut scratch)? {
                tips.push(id);
            }
        }
        Ok(())
    })
}

fn reachable<H: HashKind>(
    store: &ObjectStore<H>,
    mut tips: Vec<Id<H>>,
    positions: &HashMap<&Id<H>, usize>,
    kinds: &[ObjectKind],
    ends: &[usize],
    edges: &[u32],
) -> Result<Vec<bool>> {
    let mut reached = vec![false; positions.len()];
    let mut pending = Vec::new();
    tips.retain(|id| {
        if let Some(&pos) = positions.get(id) {
            pending.push(pos);
            false
        } else {
            true
        }
    });
    // Reuse the checked graph for indexed tips. fsck::links emits the tree
    // first, then the commit parents. Only outside roots need a history walk.
    while let Some(pos) = pending.pop() {
        if kinds.get(pos) != Some(&ObjectKind::Commit) {
            return Err(invalid());
        }
        if std::mem::replace(reached.get_mut(pos).ok_or_else(invalid)?, true) {
            continue;
        }
        let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
        let end = *ends.get(pos).ok_or_else(invalid)?;
        pending.extend(edges.get(start + 1..end).ok_or_else(invalid)?.iter().map(|&p| p as usize));
    }
    if !tips.is_empty() {
        walk_positions(store, &tips, positions, |pos| {
            *reached.get_mut(pos).ok_or_else(invalid)? = true;
            Ok(())
        })?;
    }
    Ok(reached)
}

// Equal timestamps keep revision walk order, including the order in which
// refs and parents enter the date queue. A topological traversal of all
// objects can instead be ordered by unrelated tags or physical positions.
fn walk_positions<H: HashKind>(
    store: &ObjectStore<H>,
    tips: &[Id<H>],
    positions: &HashMap<&Id<H>, usize>,
    mut visit: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    let mut history = History::new(store, Default::default());
    let mut walk = history.walk(tips, Default::default())?;
    let mut page = Page::default();
    while walk.read_page(Need::Ids, 64, &mut page)? {
        for id in page.ids() {
            if let Some(&pos) = positions.get(id) {
                visit(pos)?;
            }
        }
    }
    Ok(())
}

// Don't reread every commit through History when the indexed graph is
// closed. Prefix-only walks cannot add a fresh row or change their order.
fn indexed_ranks(
    tips: impl Iterator<Item = usize>,
    candidates: &[(u64, u32, bool)],
    base: usize,
    ends: &[usize],
    edges: &[u32],
) -> Result<HashMap<u32, usize>> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let mut pending = BinaryHeap::new();
    let mut unseen = candidates.iter().map(|&(time, row, _)| (row, time)).collect::<HashMap<_, _>>();
    let mut order = HashMap::new();
    let mut enqueue = |pos: usize, queue: &mut BinaryHeap<_>| {
        if pos >= base
            && let Some(time) = unseen.remove(&(pos as u32))
        {
            queue.push((time, Reverse(candidates.len() - unseen.len()), pos));
        }
    };
    for pos in tips {
        enqueue(pos, &mut pending);
    }
    while let Some((_, _, pos)) = pending.pop() {
        order.insert(pos as u32, order.len());
        let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
        let end = *ends.get(pos).ok_or_else(invalid)?;
        for &parent in edges.get(start + 1..end).ok_or_else(invalid)? {
            enqueue(parent as usize, &mut pending);
        }
    }
    Ok(order)
}

fn samples(candidates: &[(u64, u32, bool)], preferred: &HashSet<u32>) -> Result<Vec<(u64, u32)>> {
    let mut selected = Vec::new();
    let mut start = 0usize;
    while start < candidates.len() {
        let skip = if start <= 20_000 { start.saturating_sub(100).min(100) } else { (start - 20_000).clamp(100, 5000) };
        let Some(window) = candidates.get(start..=start + skip) else { break };
        let chosen = window
            .iter()
            .find(|row| preferred.contains(&row.1))
            .or_else(|| window.iter().rfind(|row| row.2))
            .or_else(|| window.last())
            .ok_or_else(invalid)?;
        selected.push((chosen.0, chosen.1));
        start += skip + 1;
    }
    Ok(selected)
}

// pack.preferBitmapTips matches a hierarchy, not a literal ref, glob or
// unbounded byte prefix. Peel annotated tags before selecting the window.
fn preferred<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    positions: &HashMap<&Id<H>, usize>,
) -> Result<HashSet<u32>> {
    let mut selected = HashSet::new();
    let mut scratch = Vec::new();
    for (_, key, value) in ctx.repo.config.entries() {
        if key != b"pack.preferbitmaptips" {
            continue;
        }
        let Some(value) = value else {
            let _ = writeln!(io::stderr().lock(), "error: missing value for 'pack.preferbitmaptips'");
            return Ok(HashSet::new());
        };
        let mut prefix = value.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
        crate::ranges::ref_pages(refs.as_ref(), &prefix, |page| {
            for row in page.rows() {
                let (id, kind) = peel(store, row.id, Peel::Tags, &mut scratch)?;
                if kind == ObjectKind::Commit
                    && let Some(&pos) = positions.get(&id)
                {
                    selected.insert(pos as u32);
                }
            }
            Ok(())
        })?;
    }
    Ok(selected)
}

// The optional name cache is in OID order, independent of the bitmap
// traversal. Visit newer roots first; repeated objects keep their first
// path hint. Only the rolling hash, not an unbounded path, is stacked.
fn name_cache<H: HashKind>(
    store: &ObjectStore<H>,
    sorted: &[Id<H>],
    positions: &HashMap<&Id<H>, usize>,
    roots: impl Iterator<Item = Result<u32>>,
) -> Result<Vec<u32>> {
    use crate::pack_objects::name_hash;
    let mut names = vec![0; sorted.len()];
    let mut seen = vec![false; sorted.len()];
    let mut stack = Vec::new();
    let mut reader = store.reader();
    let mut data = Vec::new();
    for root in roots {
        stack.push((root? as usize, 0, 0));
        while let Some((pos, hash, prefix)) = stack.pop() {
            let visited = seen.get_mut(pos).ok_or_else(invalid)?;
            if *visited {
                continue;
            }
            *visited = true;
            *names.get_mut(pos).ok_or_else(invalid)? = hash;
            if reader.read(sorted.get(pos).ok_or_else(invalid)?, &mut data)? != ObjectKind::Tree {
                return Err(invalid());
            }
            let start = stack.len();
            for entry in fori_diff::TreeIter::<H>::new(&data) {
                let entry = entry?;
                if entry.item.mode == 0o160000 {
                    continue;
                }
                let child = *positions.get(&entry.item.id).ok_or_else(invalid)?;
                let visited = seen.get_mut(child).ok_or_else(invalid)?;
                if *visited {
                    continue;
                }
                let hash = name_hash(prefix, entry.name);
                if entry.item.mode == 0o040000 {
                    stack.push((child, hash, name_hash(hash, b"/")));
                } else {
                    *visited = true;
                    *names.get_mut(child).ok_or_else(invalid)? = hash;
                }
            }
            stack.get_mut(start..).ok_or_else(invalid)?.reverse();
        }
    }
    Ok(names)
}

// MIDX construction inherits name hints, not reachability, from pack
// bitmaps. Both caches are indexed in their own lexicographic OID order.
fn inherited<H: HashKind>(packs: &[super::Pack<H>], positions: &HashMap<&Id<H>, usize>) -> Result<Vec<u32>> {
    use std::io::{BufReader, Read, Seek, SeekFrom};
    let mut hashes = vec![0; positions.len()];
    for pack in packs {
        let path = pack.path.with_extension("bitmap");
        let Some(stamp) = super::Stamp::get(&path)? else { continue };
        let io = |e| Error::io("read bitmap cache", &path, e);
        let (file, _) = fori_core::open_regular(&path).map_err(io)?;
        let mut input = BufReader::new(file);
        let mut header = [0; 12];
        input.read_exact(&mut header).map_err(io)?;
        if !header.starts_with(b"BITM\0\x01") {
            return Err(invalid());
        }
        if header[7] & 4 == 0 {
            continue;
        }
        let mut id = H::Bytes::default();
        input.read_exact(id.as_mut()).map_err(io)?;
        if id.as_ref() != pack.catalog.checksum().as_bytes() {
            return Err(invalid());
        }
        fori_odb::verify_bitmap_checksum::<H>(&path)?;
        let bytes = (pack.catalog.count() as u64).checked_mul(4).ok_or_else(invalid)?;
        let start = stamp.len.checked_sub(H::LEN as u64).and_then(|end| end.checked_sub(bytes)).ok_or_else(invalid)?;
        if start < (12 + H::LEN) as u64 {
            return Err(invalid());
        }
        input.seek(SeekFrom::Start(start)).map_err(io)?;
        for pos in 0..pack.catalog.count() {
            let mut raw = [0; 4];
            input.read_exact(&mut raw).map_err(io)?;
            let row = *positions.get(&pack.catalog.id(pos)?).ok_or_else(invalid)?;
            let hash = hashes.get_mut(row).ok_or_else(invalid)?;
            if *hash == 0 {
                *hash = u32::from_be_bytes(raw);
            }
        }
        if !stamp.matches(&path) || !pack.unchanged() {
            return Err(Error::invalid("bitmap source changed"));
        }
    }
    Ok(hashes)
}

/// A checksummed bitmap is still untrusted. During the existing topological
/// sort, compare each claimed membership (bit 0) with the disjunction of
/// actual incoming reachability (bit 1). All predecessors have been checked
/// before this row. This proves both absence of extra bits and full closure.
struct Anchor {
    root: usize,
    members: Vec<u8>,
}

impl Anchor {
    fn candidate<H: HashKind>(
        pack: &super::Pack<H>,
        positions: &HashMap<&Id<H>, usize>,
        kinds: &[ObjectKind],
    ) -> Option<Self> {
        let path = pack.path.with_extension("bitmap");
        let stamp = super::Stamp::get(&path).ok()??;
        let (root, mut members) = pack.catalog.bitmap_anchor(&path, |id| positions.get(&id).copied(), kinds.len())?;
        if !stamp.matches(&path) || kinds.get(root)? != &ObjectKind::Commit {
            return None;
        }
        *members.get_mut(root)? |= 2;
        Some(Self { root, members })
    }

    fn check(&mut self, pos: usize, children: &[u32]) -> bool {
        match self.members.get(pos) {
            Some(0) => true,
            Some(3) => {
                for &child in children {
                    let Some(slot) = self.members.get_mut(child as usize) else { return false };
                    *slot |= 2;
                }
                true
            }
            _ => false,
        }
    }
}

struct LayerSamples {
    commits: Vec<u32>,
    ties: Vec<std::ops::Range<usize>>,
    alternatives: Vec<(std::ops::Range<usize>, Vec<u32>)>,
    groups: Option<Vec<Vec<u32>>>,
}

impl LayerSamples {
    // A date sort can exchange any two candidates with identical selection
    // priority. Keep every window's preferred/merge/fallback decision fixed.
    fn reorder(&mut self, offsets: &HashMap<u32, u64>) -> Result<bool> {
        if self.commits.len() != offsets.len() {
            return Ok(false);
        }
        let mut proposed = self.commits.clone();
        for (range, candidates) in &self.alternatives {
            let mut matching = candidates.iter().filter(|row| offsets.contains_key(row));
            for row in proposed.get_mut(range.clone()).ok_or_else(invalid)? {
                let Some(next) = matching.next() else { return Ok(false) };
                *row = *next;
            }
            if matching.next().is_some() {
                return Ok(false);
            }
        }
        if !proposed.iter().all(|row| offsets.contains_key(row)) {
            return Ok(false);
        }
        for range in &self.ties {
            let rows = proposed.get_mut(range.clone()).ok_or_else(invalid)?;
            if !rows.is_sorted_by_key(|row| offsets.get(row)) {
                rows.sort_unstable_by_key(|row| offsets.get(row));
            }
        }
        if proposed == self.commits {
            return Ok(false);
        }
        self.commits = proposed;
        Ok(true)
    }
}

/// Retain the graph in topological order, not the closures. Each batch
/// replays the same edge ranges using one word of scratch per object.
pub(crate) struct Bitmaps {
    kinds: Vec<ObjectKind>,
    ends: Vec<usize>,
    edges: Vec<u32>,
    traversal: Vec<u32>,
    commits: Vec<u32>,
    midx_commits: Option<Vec<u32>>,
    dated: Option<LayerSamples>,
    anchor: Option<Anchor>,
    group_anchor: Option<Anchor>,
    lookup: bool,
    groups: Vec<Vec<u32>>,
    hashes: Option<Vec<u32>>,
}
enum Source<'a, H: HashKind> {
    Repack(Option<&'a super::Pack<H>>),
    Planned(&'a [super::Pack<H>]),
    Multi(&'a [super::Pack<H>], Option<&'a Path>),
    Layer(&'a [Id<H>], Option<&'a Path>),
}

impl Bitmaps {
    pub(super) fn prepare<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        old: &[super::Old<H>],
    ) -> Result<Self> {
        // Reuse the largest already-verified pack's blob classifications.
        // Positive hits have no outgoing edges. Misses still read the store.
        let hint = old.iter().map(|old| &old.pack).max_by_key(|p| p.catalog.count());
        let current = || hint.is_none_or(super::Pack::source_unchanged);
        if !current() {
            return Err(Error::invalid("bitmap source changed"));
        }
        let result = Self::build(ctx, store, ids, Source::Repack(hint))?.ok_or_else(invalid)?;
        if !current() {
            return Err(Error::invalid("bitmap source changed"));
        }
        Ok(result)
    }

    // Repack and pack-objects supply their own candidate set before publication.
    pub(crate) fn for_plan<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        packs: &[super::Pack<H>],
    ) -> Result<Option<Self>> {
        Self::build(ctx, store, ids, Source::Planned(packs))
    }

    pub(crate) fn for_midx<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        packs: &[super::Pack<H>],
        snapshot: Option<&Path>,
    ) -> Result<Option<Self>> {
        Self::build(ctx, store, ids, Source::Multi(packs, snapshot))
    }

    pub(crate) fn layer<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        base: &[Id<H>],
        ids: &[Id<H>],
        path: Option<&Path>,
    ) -> Result<Option<Self>> {
        Self::build(ctx, store, ids, Source::Layer(base, path))
    }

    fn build<H: HashKind>(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        ids: &[Id<H>],
        source: Source<'_, H>,
    ) -> Result<Option<Self>> {
        let _phase = fori_core::trace::region("fori-repack", "bitmap-build");
        let prefix = if let Source::Layer(prefix, _) = source { prefix } else { &[] };
        let base = prefix.len();
        let mut sorted = [prefix, ids].concat();
        sorted.get_mut(base..).ok_or_else(invalid)?.sort_unstable();
        let count = sorted.len();
        let positions = sorted.iter().enumerate().map(|(i, id)| (id, i)).collect::<HashMap<_, _>>();
        if positions.len() != count || u32::try_from(count).is_err() {
            return Err(invalid());
        }
        let mut incoming = vec![0usize; count];
        let mut ends = Vec::with_capacity(count);
        let mut kinds = Vec::with_capacity(count);
        let mut edges = Vec::new();
        let mut reader = store.reader();
        let mut scratch = Vec::new();
        let mut candidates = Vec::new();
        for (pos, id) in sorted.iter().enumerate() {
            let kind = if let Source::Repack(Some(pack)) = source
                && let Some(kind) = pack.catalog.repack_kind(id)?
            {
                kind
            } else {
                reader.header(id)?.0
            };
            kinds.push(kind);
            if kind != ObjectKind::Blob {
                if reader.read(id, &mut scratch)? != kind {
                    return Err(invalid());
                }
                if kind == ObjectKind::Commit && pos >= base {
                    let commit = Commit::<H>::parse(&scratch)?;
                    candidates.push((commit.time, pos as u32, commit.parents().nth(1).is_some()));
                }
                let mut missing = None;
                let mut parent = None;
                fsck::links(kind, &scratch, false, |child, child_kind| {
                    if let Some(&pos) = positions.get(&child)
                        && let Some(n) = incoming.get_mut(pos)
                    {
                        *n += 1;
                        edges.push(pos as u32);
                    } else {
                        missing.get_or_insert(child);
                        if child_kind == ObjectKind::Commit {
                            parent.get_or_insert(child);
                        }
                    }
                })?;
                // Git walks commit ancestry before traversing the trees.
                if let Some(child) = parent.or(missing) {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "warning: Failed to write bitmap index. Packfile doesn't have full closure (object {child} is missing)"
                    );
                    return Ok(None);
                }
            }
            ends.push(edges.len());
        }
        drop(reader);
        drop(scratch);
        // Pseudo-merges use live refs into this layer, even when a snapshot
        // restricts the ordinary samples. Preserve dates before filtering.
        let group_dates = ctx
            .repo
            .config
            .entries()
            .any(|(_, key, _)| key.starts_with(b"bitmappseudomerge."))
            .then(|| candidates.iter().map(|&(time, row, _)| (row, time)).collect::<HashMap<_, _>>());
        candidates.sort_unstable_by_key(|&(time, pos, _)| (std::cmp::Reverse(time), pos));
        let mut ranks = None;
        let preferred = match source {
            Source::Multi(_, path) | Source::Layer(_, path) => {
                let mut tips = Vec::new();
                let selected = if let Some(path) = path {
                    snapshot(store, path, &positions, &mut tips)?
                } else {
                    live_tips(ctx, store, &mut tips)?;
                    preferred(ctx, store, &positions)?
                };
                let tied = candidates.windows(2).any(|pair| pair[0].0 == pair[1].0);
                let prefix_end = base.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
                if tied
                    && (!tips.iter().all(|id| positions.contains_key(id))
                        || edges.get(..prefix_end).ok_or_else(invalid)?.iter().any(|&row| row as usize >= base))
                {
                    // External roots and paths back into the new layer must
                    // enter the same date queue as the indexed roots.
                    let mut order = HashMap::new();
                    walk_positions(store, &tips, &positions, |pos| {
                        if pos >= base {
                            order.insert(pos as u32, order.len());
                        }
                        Ok(())
                    })?;
                    candidates.retain(|&(_, pos, _)| order.contains_key(&pos));
                    ranks = Some(order);
                } else {
                    let roots =
                        tied.then(|| tips.iter().filter_map(|id| positions.get(id).copied()).collect::<Vec<_>>());
                    let reached = reachable(store, tips, &positions, &kinds, &ends, &edges)?;
                    candidates.retain(|&(_, pos, _)| reached.get(pos as usize) == Some(&true));
                    if let Some(roots) = roots {
                        ranks = Some(indexed_ranks(roots.into_iter(), &candidates, base, &ends, &edges)?);
                    }
                }
                selected
            }
            _ => preferred(ctx, store, &positions)?,
        };
        let hashes = if !ctx.repo.config.boolean("pack.writebitmaphashcache", true)? {
            None
        } else if base != 0 {
            // The previous MIDX has no name hints for newly indexed IDs.
            Some(vec![0; ids.len()])
        } else if let Source::Multi(packs, _) | Source::Planned(packs) = source {
            Some(inherited(packs, &positions)?)
        } else {
            let roots = candidates.iter().map(|&(_, pos, _)| {
                let start = pos.checked_sub(1).and_then(|i| ends.get(i as usize)).copied().unwrap_or_default();
                edges.get(start).copied().ok_or_else(invalid)
            });
            Some(name_cache(store, &sorted, &positions, roots)?)
        };
        let mut anchor = match source {
            Source::Repack(Some(pack)) if candidates.len() >= 128 => Anchor::candidate(pack, &positions, &kinds),
            _ => None,
        };
        let mut selected = samples(&candidates, &preferred)?;
        let commits = selected.iter().rev().map(|&(_, row)| row).collect::<Vec<_>>();
        let select_groups = |rows: &[u32]| -> Result<Vec<Vec<u32>>> {
            let Some(dates) = &group_dates else { return Ok(Vec::new()) };
            let mut groups = pseudo::select(ctx, store, &positions, dates, rows)?;
            for group in &mut groups {
                group.sort_unstable();
                group.dedup();
            }
            Ok(groups)
        };
        let groups = select_groups(&commits)?;
        let dated = if let Some(ranks) = ranks {
            // Resolve ties before sampling: beyond 100 commits even the set
            // of selected rows can change. Preserve ties in the oldest-first stream.
            for run in candidates.chunk_by_mut(|a, b| a.0 == b.0) {
                run.sort_unstable_by_key(|&(_, row, _)| ranks.get(&row));
            }
            let mut ordered = samples(&candidates, &preferred)?;
            ordered.sort_by_key(|&(time, _)| time);
            let mut ties = Vec::new();
            let mut alternatives = Vec::new();
            let mut rows = Vec::with_capacity(ordered.len());
            let mut dates = candidates.chunk_by(|a, b| a.0 == b.0).rev();
            // Pseudo-merge membership may depend on precisely which tips were sampled.
            let exchange = group_dates.is_none() && ordered.len() < candidates.len();
            for run in ordered.chunk_by(|a, b| a.0 == b.0) {
                let start = rows.len();
                rows.extend(run.iter().map(|&(_, row)| row));
                if run.len() > 1 {
                    ties.push(start..rows.len());
                }
                if exchange {
                    let date = run.first().ok_or_else(invalid)?.0;
                    let pool = dates.find(|set| set.first().is_some_and(|r| r.0 == date)).ok_or_else(invalid)?;
                    if pool.len() > run.len() {
                        let priority = |&(_, row, merge): &(u64, u32, bool)| (preferred.contains(&row), merge);
                        let first = priority(pool.first().ok_or_else(invalid)?);
                        if pool.iter().all(|row| priority(row) == first) {
                            alternatives.push((start..rows.len(), pool.iter().map(|r| r.1).collect()));
                        }
                    }
                }
            }
            let changed = group_dates.is_some() && rows.len() != candidates.len() && {
                let prior = commits.iter().copied().collect::<HashSet<_>>();
                rows.iter().any(|row| !prior.contains(row))
            };
            Some(LayerSamples {
                groups: changed.then(|| select_groups(&rows)).transpose()?,
                commits: rows,
                ties,
                alternatives,
            })
        } else {
            None
        };
        // Bound extra scratch to one byte per object regardless of group count.
        let mut group_anchor = match source {
            Source::Repack(Some(pack)) if !groups.is_empty() => fori_history::Bitmap::group_candidate(
                &pack.path.with_extension("bitmap"),
                &pack.catalog,
                |id| positions.get(&id).copied(),
                count,
                &groups,
            )
            .map(|(root, members)| Anchor { root, members }),
            _ => None,
        };
        drop(positions);
        drop(sorted);
        drop(candidates);
        let mut ready = incoming.iter().enumerate().filter_map(|(i, &n)| (n == 0).then_some(i)).collect::<Vec<_>>();
        let mut traversal = Vec::with_capacity(count);
        while let Some(pos) = ready.pop() {
            traversal.push(pos as u32);
            let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
            let end = *ends.get(pos).ok_or_else(invalid)?;
            let children = edges.get(start..end).ok_or_else(invalid)?;
            if anchor.as_mut().is_some_and(|hint| !hint.check(pos, children)) {
                anchor = None;
            }
            if group_anchor.as_mut().is_some_and(|hint| !hint.check(pos, children)) {
                group_anchor = None;
            }
            for &child in children {
                let child = child as usize;
                let count = incoming.get_mut(child).ok_or_else(invalid)?;
                *count = count.checked_sub(1).ok_or_else(invalid)?;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
        if traversal.len() != count {
            return Err(invalid());
        }
        if fori_core::trace::wants_metrics() {
            // In the first-parent forest a selected tip or a join of two
            // independent walks starts a new maximal commit mask.
            let mut paths = vec![0u8; count];
            for &pos in &commits {
                *paths.get_mut(pos as usize).ok_or_else(invalid)? = 2;
            }
            let mut maximal = 0;
            for &pos in &traversal {
                let pos = pos as usize;
                let n = *paths.get(pos).ok_or_else(invalid)?;
                if n == 0 {
                    continue;
                }
                maximal += usize::from(n >= 2);
                let start = pos.checked_sub(1).and_then(|i| ends.get(i)).copied().unwrap_or_default();
                if start + 1 < *ends.get(pos).ok_or_else(invalid)? {
                    let parent = *edges.get(start + 1).ok_or_else(invalid)? as usize;
                    let count = paths.get_mut(parent).ok_or_else(invalid)?;
                    *count = count.saturating_add(1);
                }
            }
            fori_core::trace::number("pack-bitmap-write", "num_selected_commits", commits.len());
            fori_core::trace::number("pack-bitmap-write", "num_maximal_commits", maximal);
        }
        let lookup = ctx.repo.config.boolean("pack.writebitmaplookuptable", false)?;
        // Earlier layers broke date ties by topological graph position.
        let midx_commits = if dated.is_some() && selected.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            for (rank, &pos) in traversal.iter().enumerate() {
                *incoming.get_mut(pos as usize).ok_or_else(invalid)? = rank;
            }
            selected.sort_unstable_by_key(|&(date, pos)| (date, incoming.get(pos as usize).copied()));
            Some(selected.into_iter().map(|(_, pos)| pos).collect())
        } else {
            None
        };
        Ok(Some(Self {
            kinds,
            ends,
            edges,
            traversal,
            commits,
            midx_commits,
            dated,
            anchor,
            group_anchor,
            lookup,
            groups,
            hashes,
        }))
    }

    pub(crate) fn encode<H: HashKind>(&self, sum: Id<H>, order: impl Iterator<Item = usize>) -> Result<Vec<u8>> {
        self.encode_from(sum, order, 0, BitmapEncoding::Full, true)
    }

    // Git uses the platform qsort, which need not preserve equal-date runs.
    // Use offsets only as sort keys within those runs, never as read addresses.
    pub(crate) fn reorder_ties(&mut self, offsets: &HashMap<u32, u64>) -> Result<bool> {
        let Some(samples) = &mut self.dated else { return Ok(false) };
        samples.reorder(offsets)
    }

    pub(crate) fn tied_rows(&self) -> Option<usize> {
        self.dated.as_ref().filter(|s| !s.ties.is_empty() || !s.alternatives.is_empty()).map(|s| s.commits.len())
    }

    pub(crate) fn use_legacy_order(&mut self) -> bool {
        self.dated.take().is_some_and(|samples| {
            samples.commits != *self.midx_commits.as_ref().unwrap_or(&self.commits)
                || samples.groups.is_some_and(|groups| groups != self.groups)
        })
    }

    pub(crate) fn encode_layer<H: HashKind>(
        &self,
        sum: Id<H>,
        rows: &[usize],
        encoding: BitmapEncoding,
        cache: bool,
    ) -> Result<Vec<u8>> {
        let base = self.kinds.len().checked_sub(rows.len()).ok_or_else(invalid)?;
        let order = (0..base).chain(rows.iter().map(|&row| base + row));
        self.encode_from(sum, order, base, encoding, cache)
    }

    fn encode_from<H: HashKind>(
        &self,
        sum: Id<H>,
        order: impl Iterator<Item = usize>,
        base: usize,
        encoding: BitmapEncoding,
        cache: bool,
    ) -> Result<Vec<u8>> {
        let _phase = fori_core::trace::region("fori-repack", "bitmap-encode");
        let mut kinds = Vec::with_capacity(self.kinds.len());
        let mut offsets = vec![u32::MAX; self.kinds.len()];
        for pos in order {
            let slot = offsets.get_mut(pos).ok_or_else(invalid)?;
            if *slot != u32::MAX {
                return Err(invalid());
            }
            *slot = kinds.len() as u32;
            kinds.push(*self.kinds.get(pos).ok_or_else(invalid)?);
        }
        if kinds.len() != self.kinds.len() {
            return Err(invalid());
        }
        let offset = |row: u32| offsets.get(row as usize).map(|&n| n as usize).ok_or_else(invalid);
        let dated = self.dated.as_ref().filter(|_| encoding == BitmapEncoding::Layer);
        let groups = dated
            .and_then(|s| s.groups.as_ref())
            .unwrap_or(&self.groups)
            .iter()
            .map(|group| group.iter().map(|&row| offsets.get(row as usize).copied().ok_or_else(invalid)).collect())
            .collect::<Result<Vec<_>>>()?;
        let mut first_group = 0;
        let mut reused = 0;
        let propagate = |batch: &[u32], masks: &mut [u64]| {
            for (bit, &row) in batch.iter().enumerate() {
                *masks.get_mut(offset(row)?).ok_or_else(invalid)? = 1 << bit;
            }
            let mut reuse = None;
            if batch.is_empty() {
                if let Some(hint) = &self.group_anchor
                    && let Some(bit) = hint.root.checked_sub(first_group).filter(|&bit| bit < 64)
                {
                    reuse = Some((hint, 1u64 << bit));
                    reused += 1;
                }
                first_group += 64;
            }
            let mut inherited = 0;
            for &row in &self.traversal {
                let pos = row as usize;
                let slot = masks.get_mut(offset(row)?).ok_or_else(invalid)?;
                let mut mask = *slot;
                if let Some((hint, bit)) = reuse {
                    mask &= !bit;
                    if hint.members.get(pos) == Some(&3) {
                        *slot |= bit;
                    }
                }
                if let Some(anchor) = &self.anchor {
                    if pos == anchor.root {
                        inherited = mask;
                        continue;
                    }
                    // Rows in the old closure follow its root. Inherit the
                    // root's entire batch at once; only propagate independent
                    // paths (including tips selected inside that closure).
                    if inherited != 0 && anchor.members.get(pos) == Some(&3) {
                        *slot |= inherited;
                        mask &= !inherited;
                    }
                }
                if mask == 0 {
                    continue;
                }
                let start = pos.checked_sub(1).and_then(|i| self.ends.get(i)).copied().unwrap_or_default();
                let end = *self.ends.get(pos).ok_or_else(invalid)?;
                for &child in self.edges.get(start..end).ok_or_else(invalid)? {
                    *masks.get_mut(offset(child)?).ok_or_else(invalid)? |= mask;
                }
            }
            Ok(())
        };
        let kinds = kinds.get(base..).ok_or_else(invalid)?;
        let commits = if let Some(samples) = dated {
            &samples.commits
        } else if encoding == BitmapEncoding::Full {
            &self.commits
        } else {
            self.midx_commits.as_ref().unwrap_or(&self.commits)
        };
        let bytes = encode_bitmap_rows(
            sum,
            (base, &groups, encoding),
            kinds,
            commits,
            self.lookup,
            self.hashes.as_deref().filter(|_| cache),
            propagate,
        )?;
        if !groups.is_empty() {
            fori_core::trace::number("pack-bitmap-write", "building_bitmaps_pseudo_merge_reused", reused);
        }
        Ok(bytes)
    }

    pub(super) fn publish<H: HashKind>(
        &self,
        dir: &Path,
        index: &PackIndex<H>,
        sync: Option<fori_core::FsyncMethod>,
        prior: Option<super::Stamp>,
    ) -> Result<()> {
        let sum = index.checksum();
        let bytes = self.encode(sum, index.reverse()?.iter().map(|&(_, row)| row))?;
        let path = dir.join(format!("pack-{sum}.bitmap"));
        Sidecar::stage(&path, prior, &bytes, sync)?.publish()
    }
}

#[cfg(test)]
mod tests {
    use super::{Anchor, Bitmaps};
    use fori_core::{Id, ObjectKind, Sha1};

    #[test]
    fn date_queue_deduplicates_tips_and_keeps_parent_insertion_order() -> fori_core::Result<()> {
        // Two tips share a parent. The newer tip is popped first, but its
        // equal-date parents follow the other tip already in the queue.
        let candidates = [(7, 1, false), (7, 2, false), (7, 3, false), (9, 4, true)];
        let ranks =
            super::indexed_ranks([0, 4, 4, 3].into_iter(), &candidates, 1, &[0, 1, 2, 4, 7], &[0, 0, 0, 1, 0, 2, 1])?;
        assert_eq!(ranks, [(4, 0), (3, 1), (2, 2), (1, 3)].into());
        Ok(())
    }

    #[test]
    fn tied_sample_exchange_preserves_each_date_quota() -> fori_core::Result<()> {
        let mut samples = super::LayerSamples {
            commits: vec![2, 4, 5, 9],
            ties: std::iter::once(1..3).collect(),
            alternatives: vec![(0..1, vec![1, 2]), (1..3, vec![3, 4, 5])],
            groups: None,
        };
        // Neither matching the total nor being a reachable commit is sufficient.
        for rows in [[1, 2, 3, 9], [3, 4, 5, 9], [1, 3, 4, 8], [1, 3, 3, 9]] {
            let offsets = rows.into_iter().zip(0..).collect();
            assert!(!samples.reorder(&offsets)?);
            assert_eq!(samples.commits, [2, 4, 5, 9]);
        }
        let offsets = [1, 5, 3, 9].into_iter().zip(0..).collect();
        assert!(samples.reorder(&offsets)?);
        assert_eq!(samples.commits, [1, 5, 3, 9]);
        assert!(!samples.reorder(&offsets)?);
        Ok(())
    }

    #[test]
    fn anchor_exact_closure_and_independent_paths() -> fori_core::Result<()> {
        // A merge (0) reaches the shared ancestor (3) both through the
        // cached root (1) and through a separate selected parent (2).
        let graph: [&[u32]; 5] = [&[1, 2], &[3], &[3], &[4], &[]];
        for wrong in [0, 1, 2, 3, 4] {
            let mut anchor = Anchor { root: 1, members: vec![0, 3, 0, 1, 1] };
            anchor.members[wrong] ^= 1;
            assert!(!graph.iter().enumerate().all(|(i, children)| anchor.check(i, children)));
        }
        let mut anchor = Anchor { root: 1, members: vec![0, 3, 0, 1, 1] };
        assert!(graph.iter().enumerate().all(|(i, children)| anchor.check(i, children)));
        let mut bitmap = Bitmaps {
            kinds: vec![ObjectKind::Commit; 5],
            ends: vec![2, 3, 4, 5, 5],
            edges: vec![1, 2, 3, 3, 4],
            traversal: (0..5).collect(),
            commits: (0..5).collect(),
            midx_commits: None,
            dated: None,
            anchor: Some(anchor),
            lookup: true,
            groups: Vec::new(),
            group_anchor: None,
            hashes: None,
        };
        let encode = |bitmap: &Bitmaps| bitmap.encode(Id::<Sha1>::null(), [4, 1, 3, 0, 2].into_iter());
        let reused = encode(&bitmap)?;
        bitmap.anchor = None;
        assert_eq!(reused, encode(&bitmap)?);
        Ok(())
    }
}
