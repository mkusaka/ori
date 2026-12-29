//! Detect both sides against the original snapshot before moving stages.
use super::{
    Kind, Merger, Message, Objects, Options, Plan, Scan, Stages,
    directory::{self, DirectoryRenames},
};
use crate::{DIRECTORY, Item, text::rename::File};
use fori_core::{HashKind, ObjectKind, Result, hash_object};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Renames {
    /// Units of 1/60000; zero selects the default similarity.
    pub minimum: u16,
    /// `merge.renameLimit`, falling back to `diff.renameLimit`. Zero
    /// selects the merge default (7000), not an unlimited comparison.
    pub limit: usize,
    pub directories: DirectoryRenames,
}
impl Default for Renames {
    fn default() -> Self {
        Self { minimum: 0, limit: 7000, directories: DirectoryRenames::Conflict }
    }
}
#[derive(Default)]
pub(super) struct Moves {
    pub(super) conflicts: BTreeSet<Vec<u8>>,
    pub(super) shared_targets: BTreeSet<Vec<u8>>,
    pub(super) names: BTreeMap<Vec<u8>, [Vec<u8>; 3]>,
}

pub(super) type Pairs = BTreeMap<Vec<u8>, [Option<Vec<u8>>; 2]>;

pub(super) fn labels(options: &Options<'_>, names: [&[u8]; 3]) -> [Vec<u8>; 3] {
    std::array::from_fn(|i| [options.labels[i], b":", names[i]].concat())
}

fn expand<H: HashKind>(scan: &mut Scan<H>, store: &impl Objects<H>, wanted: &directory::Wanted) -> Result<()> {
    // A changed or deleted source on the other side makes destinations
    // relevant. Do not open one-sided additions merely to list their files.
    let relevant = [1, 2].map(|side| {
        !wanted[side - 1].is_empty()
            || scan.pending.values().any(|s| s[0].is_some() && s[side].is_none() && s[3 - side] != s[0])
    });
    if !relevant.contains(&true) {
        return Ok(());
    }
    let mut deferred = None;
    loop {
        let dirs: Vec<_> = scan
            .pending
            .iter()
            .filter(|(path, s)| {
                s.iter().flatten().any(|v| v.mode == DIRECTORY)
                    && (wanted.iter().any(|set| directory::under(path, set))
                        || (s[1].is_none() && s[2].is_none())
                        || relevant[0] && s[1].is_some() && s[1] != s[0]
                        || relevant[1] && s[2].is_some() && s[2] != s[0])
            })
            .map(|(p, s)| (p.clone(), *s))
            .collect();
        if dirs.is_empty() {
            break;
        }
        deferred.get_or_insert_with(|| fori_core::trace::region("merge", "collect_merge_info"));
        for (mut path, stages) in dirs {
            if stages[1] != stages[2] {
                scan.deferred.insert(path.clone());
            }
            scan.pending.remove(&path);
            scan.ours.remove(&path);
            scan.open(store, &mut path, stages.map(|v| v.filter(|item| item.mode == DIRECTORY).map(|item| item.id)))?;
            let files = stages.map(|v| v.filter(|item| item.mode != DIRECTORY));
            if files != [None; 3] {
                scan.add(&path, files);
            }
        }
    }
    Ok(())
}

fn detect<H: HashKind>(
    scan: &Scan<H>,
    store: &impl Objects<H>,
    config: Renames,
    workers: usize,
    plan: &mut Plan<H>,
    wanted: &directory::Wanted,
    mut reuse: Option<&mut super::cache::Reuse>,
) -> Result<Pairs> {
    let mut pairs = Pairs::new();
    let empty = hash_object(ObjectKind::Blob, b"")?;
    let mut scores = super::scores::Scores::default();
    for side in [1, 2] {
        let mut sources = Vec::new();
        let mut targets = Vec::new();
        for (path, s) in &scan.pending {
            let (list, file) = match (s[0], s[side]) {
                (Some(file), None) if s[3 - side] != s[0] || directory::under(path, &wanted[side - 1]) => {
                    (&mut sources, file)
                }
                (None, Some(file)) => (&mut targets, file),
                _ => continue,
            };
            if file.mode != DIRECTORY && file.id != empty {
                list.push(File { path, id: file.id, mode: file.mode });
            }
        }
        if let Some(cache) = reuse.as_deref_mut() {
            let known = &mut cache.sides[side - 1];
            let mut reserved = BTreeSet::new();
            for (source, dest) in known.iter() {
                if let Some(target) = dest
                    && scan.pending.get(target).is_some_and(|s| s[0].is_none() && s[side].is_some())
                {
                    reserved.insert(target.as_slice());
                    if scan.pending.get(source).is_some_and(|s| s[0].is_some() && s[side].is_none()) {
                        pairs.entry(source.clone()).or_default()[side - 1] = Some(target.clone());
                    }
                }
            }
            targets.retain(|f| !reserved.contains(f.path));
            sources.retain(|f| {
                let hit =
                    known.get(f.path).is_some_and(|dest| dest.as_ref().is_none_or(|d| reserved.contains(d.as_slice())));
                cache.reused = cache.reused.saturating_add(usize::from(hit));
                !hit
            });
            for f in &sources {
                known.insert(f.path.to_vec(), None);
            }
        }
        if sources.is_empty() || targets.is_empty() {
            continue;
        }
        // The first traversal queues shared targets. One-sided directory
        // additions follow in the deferred pass; exact ties keep this order.
        targets.sort_by_key(|file| {
            let mut parent = super::tree::split(file.path).0;
            while !parent.is_empty() {
                if scan.deferred.contains(parent) {
                    return true;
                }
                parent = super::tree::split(parent).0;
            }
            false
        });
        let found = {
            let _rename = fori_core::trace::region("diff", "diffcore_rename");
            scores.choose(store, &sources, &targets, config, workers)?
        };
        plan.needed_rename_limit = plan.needed_rename_limit.max(found.needed_limit);
        for pair in found.pairs {
            let from = sources.get(pair.source).ok_or_else(crate::bad)?;
            let to = targets.get(pair.destination).ok_or_else(crate::bad)?;
            pairs.entry(from.path.to_vec()).or_default()[side - 1] = Some(to.path.to_vec());
        }
    }
    Ok(pairs)
}

impl<H: HashKind> Plan<H> {
    fn nested(
        &mut self,
        store: &impl Objects<H>,
        options: &Options<'_>,
        merger: &mut Merger,
        names: [&[u8]; 3],
        stages: Stages<H>,
    ) -> Result<(Item<H>, bool)> {
        let names_with_labels = labels(options, names);
        let opts = Options { labels: names_with_labels.each_ref().map(Vec::as_slice), ..*options };
        let mut inner = Self::default();
        let item = inner
            .resolve(store, &opts, merger, names[0], stages, super::content::Work::Nested)?
            .ok_or_else(crate::bad)?;
        self.blobs.append(&mut inner.blobs);
        self.messages.extend(inner.messages.into_iter().filter(|m| m.kind != Kind::Contents));
        Ok((item, !inner.conflicts.is_empty()))
    }
}

pub(super) fn apply<H: HashKind>(
    scan: &mut Scan<H>,
    store: &impl Objects<H>,
    options: &Options<'_>,
    merger: &mut Merger,
    plan: &mut Plan<H>,
    mut reuse: Option<&mut super::cache::Reuse>,
) -> Result<Moves> {
    let mut moves = Moves::default();
    let config = options.renames.unwrap_or_default();
    // A virtual tree must not choose a location for additions on behalf
    // of the outer merge. Still detect individual file renames there.
    let directories = store.virtual_depth() == 0;
    let wanted = if directories { directory::wanted(scan) } else { directory::Wanted::default() };
    expand(scan, store, &wanted)?;
    if options.renames.is_none() {
        return Ok(moves);
    }
    let mut pairs = detect(scan, store, config, options.workers, plan, &wanted, reuse.as_deref_mut())?;
    if directories && config.directories != DirectoryRenames::Disabled {
        directory::apply(scan, &mut pairs, &wanted, config.directories, &mut moves, plan, reuse.as_deref_mut())?;
    }
    if let Some(cache) = reuse {
        for (source, targets) in &pairs {
            if targets.iter().all(Option::is_some) {
                cache.invalid = true;
                break;
            }
            for (known, dest) in cache.sides.iter_mut().zip(targets) {
                if let Some(path) = dest {
                    known.insert(source.clone(), Some(path.clone()));
                }
            }
        }
    }
    for (source, targets) in pairs {
        if targets.iter().flatten().any(|p| p == &source) && targets.iter().flatten().count() == 1 {
            let stages = scan.pending.get(&source).ok_or_else(crate::bad)?;
            if (stages[1].is_none() || stages[2].is_none()) && moves.conflicts.insert(source.clone()) {
                plan.message(&source, Kind::ModifyDelete);
            }
            continue;
        }
        let mut old = scan.pending.remove(&source).ok_or_else(crate::bad)?;
        let (side, dest) = match targets {
            [Some(a), Some(b)] if a == b => {
                scan.pending.get_mut(&a).ok_or_else(crate::bad)?[0] = old[0];
                continue;
            }
            [Some(a), Some(b)] => {
                // A shared addition was resolved by the initial walk. Keep
                // that decision even if the split updates one of its stages.
                for path in [&a, &b] {
                    let stages = scan.pending.get(path).ok_or_else(crate::bad)?;
                    if stages[1] == stages[2] {
                        moves.shared_targets.insert(path.clone());
                    }
                }
                let left = scan.pending.get(&a).ok_or_else(crate::bad)?[1];
                let right = scan.pending.get(&b).ok_or_else(crate::bad)?[2];
                let (item, conflict) = plan.nested(store, options, merger, [&source, &a, &b], [old[0], left, right])?;
                scan.pending.get_mut(&a).ok_or_else(crate::bad)?[1] = Some(item);
                if !conflict || Some(item) != left {
                    scan.pending.get_mut(&b).ok_or_else(crate::bad)?[2] = Some(item);
                }
                moves.conflicts.extend([a.clone(), b.clone()]);
                plan.conflicts.insert(source.clone(), old);
                plan.messages.push(Message { kind: Kind::RenameRename, paths: vec![source, a, b] });
                continue;
            }
            [Some(dest), None] => (1, dest),
            [None, Some(dest)] => (2, dest),
            _ => return Err(crate::bad()),
        };
        let other = 3 - side;
        let new = scan.pending.get_mut(&dest).ok_or_else(crate::bad)?;
        let mut names = [source.as_slice(); 3];
        names[side] = &dest;
        let changed_type = old[other].zip(new[side]).is_some_and(|(x, y)| x.mode & 0o170000 != y.mode & 0o170000);
        if old[other].is_none() {
            if new[other].is_none() {
                new[0] = old[0];
            }
            moves.conflicts.insert(dest.clone());
            plan.messages.push(Message { kind: Kind::RenameDelete { ours: side == 1 }, paths: vec![dest, source] });
        } else if changed_type {
            new[0] = old[0];
            old[0] = None;
            scan.pending.insert(source, old);
        } else if new[other].is_some() {
            if new[1] == new[2] {
                moves.shared_targets.insert(dest.clone());
            }
            old[side] = new[side];
            let (merged, conflict) = plan.nested(store, options, merger, names, old)?;
            new[side] = Some(merged);
            if conflict {
                plan.messages.push(Message { kind: Kind::RenameCollision, paths: vec![dest, source] });
            }
        } else {
            new[0] = old[0];
            new[other] = old[other];
            let paths = moves.names.entry(dest.clone()).or_insert_with(|| names.map(<[u8]>::to_vec));
            paths[0] = source.clone();
            paths[other] = source;
        }
    }
    Ok(moves)
}
