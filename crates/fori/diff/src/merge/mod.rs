//! Three-way integration. Objects are returned to the caller for publication;
//! even a conflicted result has a complete tree, including conflict markers.
mod cache;
pub use cache::{RenameCache, trees_with_cache};
mod collision;
mod content;
mod directory;
mod parallel;
mod recursive;
pub use recursive::{Base, recursive};
mod rename;
mod scores;
mod select;
mod submodule;
mod subtree;
mod tree;
use crate::{
    Item, ReadTrees,
    text::{
        Whitespace,
        merge::{Favor, Merger, Outcome, Style},
    },
};
pub use content::{Attributes, DriverInput, MergeDriver};
pub use directory::DirectoryRenames;
use fori_core::{Error, HashKind, Id, Result};
pub use rename::Renames;
use select::trivial;
use std::collections::BTreeMap;
pub use submodule::Submodule;
use tree::{Entries, Scan};

/// Preflight for callers updating an index. Refuse a nonempty list even
/// when the merge would be a no-op. Compare with the supplied side, which
/// need not be the checked-out commit; stat-only differences don't count.
pub fn staged_paths<H: HashKind>(
    store: &impl ReadTrees<H>,
    ours: Id<H>,
    image: &fori_index::Image<H>,
) -> Result<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    crate::staged(store, Some(ours), image, crate::Intent::Show, |change| {
        paths.push(change.path.to_vec());
        Ok(())
    })?;
    Ok(paths)
}

pub trait Objects<H: HashKind>: ReadTrees<H> {
    fn read_blob(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()>;
    /// Select the recursive driver when building a virtual ancestor.
    fn attributes(&self, _path: &[u8], _virtual_base: bool) -> Result<Attributes<'_>> {
        Ok(Attributes::default())
    }
    fn custom(&self, _driver: &[u8], _input: DriverInput<'_>) -> Result<Outcome> {
        Err(Error::unsupported("custom merge driver"))
    }
    fn renormalize(&self, _path: &[u8], _data: &mut Vec<u8>) -> Result<()> {
        Err(Error::unsupported("merge renormalization"))
    }
    fn submodule(&self, _path: &[u8]) -> Result<Option<&dyn Submodule<H>>> {
        Ok(None)
    }
    #[doc(hidden)]
    fn virtual_depth(&self) -> u8 {
        0
    }
}

pub type Stages<H> = [Option<Item<H>>; 3];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    AutoMerging,
    Binary,
    Contents,
    ModifyDelete,
    FileDirectory,
    DistinctModes,
    RenameDelete { ours: bool },
    RenameRename,
    RenameCollision,
    DirectorySuggested,
    DirectoryApplied,
    DirectorySkipped,
    DirectoryBlocked,
    DirectoryCollision,
    DirectorySplit,
    SubmoduleFastForward,
    SubmoduleNotInitialized,
    SubmoduleNoBase,
    SubmoduleMissingHistory,
    SubmoduleRewind,
    SubmoduleResolution,
    SubmoduleConflict,
}

#[derive(Debug)]
pub struct Message {
    pub kind: Kind,
    pub paths: Vec<Vec<u8>>,
}

/// Extra context for the human description, not a third path in the
/// machine-readable directory move record.
#[derive(Debug)]
pub struct Location {
    pub ours: bool,
    pub renamed_from: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Plan<H: HashKind> {
    pub locations: BTreeMap<Vec<u8>, Location>,
    pub trees: BTreeMap<Id<H>, Vec<u8>>,
    pub blobs: BTreeMap<Id<H>, Vec<u8>>,
    pub conflicts: BTreeMap<Vec<u8>, Stages<H>>,
    pub messages: Vec<Message>,
    /// Fast-forward notes also name the selected commit when it is ours
    /// and therefore absent from the checkout delta.
    pub gitlink_forwards: BTreeMap<Vec<u8>, Id<H>>,
    pub needed_rename_limit: usize,
    /// Relative to ours. A directory item replaces the entire subtree;
    /// None removes a file or subtree. The empty path denotes the root.
    /// Apply removals before additions.
    pub checkout: BTreeMap<Vec<u8>, Option<Item<H>>>,
}
impl<H: HashKind> Plan<H> {
    /// A directory conflict need not leave any unmerged index entries.
    pub fn clean(&self) -> bool {
        self.conflicts.is_empty()
            && !self
                .messages
                .iter()
                .any(|m| matches!(m.kind, Kind::DirectoryBlocked | Kind::DirectorySplit | Kind::DirectoryCollision))
    }
    fn message(&mut self, path: &[u8], kind: Kind) {
        self.messages.push(Message { kind, paths: vec![path.to_vec()] });
    }
}

pub struct Merged<H: HashKind> {
    pub root: Id<H>,
    pub plan: Plan<H>,
}

#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub max_depth: usize,
    pub renames: Option<Renames>,
    pub labels: [&'a [u8]; 3],
    pub favor: Favor,
    pub style: Style,
    pub whitespace: Whitespace,
    pub renormalize: bool,
    /// Upper bound on CPU workers. Zero uses the core policy.
    pub workers: usize,
    /// Some(empty) searches both directions; Some(prefix) restricts the match.
    pub subtree: Option<&'a [u8]>,
}
impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            max_depth: 2048,
            renames: Some(Renames::default()),
            labels: [b"base", b"ours", b"theirs"],
            favor: Favor::Conflict,
            style: Style::Merge,
            whitespace: Whitespace::Exact,
            renormalize: false,
            workers: 0,
            subtree: None,
        }
    }
}

/// Merge by path, without rename detection. Roots and labels are in index
/// stage order (ancestor, ours, theirs).
pub fn by_path<H: HashKind>(store: &impl Objects<H>, roots: [Id<H>; 3], options: &Options<'_>) -> Result<Merged<H>> {
    trees(store, roots, &Options { renames: None, ..*options })
}

/// Three-way merge in stage order. The object source is never written to.
pub fn trees<H: HashKind>(store: &impl Objects<H>, roots: [Id<H>; 3], options: &Options<'_>) -> Result<Merged<H>> {
    validate(options)?;
    match options.subtree {
        Some(prefix) => subtree::shifted(store, roots, prefix, options),
        None => integrate(store, roots, options, None),
    }
}

fn validate(options: &Options<'_>) -> Result<()> {
    if options.favor == Favor::Union {
        return Err(Error::unsupported("union strategy option"));
    }
    if options.renames.is_some_and(|r| r.minimum > crate::text::rename::MAX_SCORE) {
        return Err(Error::invalid("rename similarity exceeds 100%"));
    }
    Ok(())
}

fn integrate<H: HashKind>(
    store: &impl Objects<H>,
    roots: [Id<H>; 3],
    options: &Options<'_>,
    reuse: Option<&mut cache::Reuse>,
) -> Result<Merged<H>> {
    let mut plan = Plan::default();
    if let Some(root) = trivial(roots) {
        if root != roots[1] {
            plan.checkout.insert(Vec::new(), Some(Item { mode: crate::DIRECTORY, id: root }));
        }
        return Ok(Merged { root, plan });
    }
    let mut scan = Scan { max_depth: options.max_depth, ..Scan::default() };
    {
        let _collect = fori_core::trace::region("merge", "collect_merge_info");
        scan.open(store, &mut Vec::new(), roots.map(Some))?;
    }
    let mut entries = Entries::new();
    let mut merger = Merger::default();
    let moves = rename::apply(&mut scan, store, options, &mut merger, &mut plan, reuse)?;
    let _process = fori_core::trace::region("merge", "process_entries");
    let mut completed = plan.batch(store, options, &scan, &moves)?;
    for (path, &stages) in scan.pending.iter().rev() {
        if let [base, Some(a), Some(b)] = stages
            && a.mode & 0o170000 != b.mode & 0o170000
            && trivial(stages).is_none()
        {
            if store.virtual_depth() != 0 {
                if let Some(item) = base {
                    entries.insert(path.clone(), item);
                }
            } else {
                scan.separate(&mut entries, &mut plan, path, options, stages)?;
            }
            continue;
        }
        let forced = moves.conflicts.contains(path);
        if !forced && stages[1].is_none() && stages[2].is_none() {
            continue;
        }
        let displaced = scan.directory_survives(&entries, path);
        let file_side = if scan.dirs.get(path).is_some_and(|dirs| dirs[1]) { 2 } else { 1 };
        let target = if displaced {
            let branch = options.labels[file_side];
            scan.displace(&entries, &mut plan, path, branch)?
        } else {
            path.clone()
        };
        let labels = moves.names.get(path).map(|names| rename::labels(options, names.each_ref().map(Vec::as_slice)));
        let opts =
            Options { labels: labels.as_ref().map_or(options.labels, |v| v.each_ref().map(Vec::as_slice)), ..*options };
        let selected = if moves.shared_targets.contains(path) {
            stages[1]
        } else if forced && stages[0].is_some() && (stages[1].is_none() || stages[2].is_none()) {
            let item = stages[1].or(stages[2]);
            if item.is_some() && item.map(|v| v.id) != stages[0].map(|v| v.id) {
                plan.message(&target, Kind::ModifyDelete);
            }
            if store.virtual_depth() != 0 { stages[0] } else { item }
        } else {
            let work = completed.remove(path.as_slice()).map_or(content::Work::Normal, content::Work::Done);
            plan.resolve(store, &opts, &mut merger, &target, stages, work)?
        };
        if let Some(item) = selected {
            if displaced || forced {
                let mut recorded = stages;
                if displaced && stages[1].is_some() && stages[2].is_some() && moves.names.contains_key(path) {
                    recorded = [None; 3];
                    recorded[file_side] = Some(item);
                }
                plan.conflicts.entry(target.clone()).or_insert(recorded);
            }
            entries.insert(target, item);
        }
    }
    plan.messages.sort_by(|a, b| a.paths.first().cmp(&b.paths.first()));
    let root = scan.finish(entries, &mut plan)?;
    Ok(Merged { root, plan })
}
