//! Three-way integration. Objects are returned to the caller for publication;
//! even a conflicted result has a complete tree, including conflict markers.
mod collision;
mod directory;
pub use directory::DirectoryRenames;
mod rename;
pub use rename::Renames;
mod tree;
use crate::{
    Item, Trees,
    text::{
        Algorithm, Whitespace,
        merge::{Favor, Merger, Settings, Style},
    },
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use std::collections::BTreeMap;
use tree::{Entries, Scan, trivial};

pub trait Objects<H: HashKind>: Trees<H> {
    fn read_blob(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()>;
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
    RenameDelete,
    RenameRename,
    RenameCollision,
    DirectorySuggested,
    DirectoryApplied,
    DirectorySkipped,
    DirectoryBlocked,
    DirectoryCollision,
    DirectorySplit,
}

#[derive(Debug)]
pub struct Message {
    pub kind: Kind,
    pub paths: Vec<Vec<u8>>,
}

#[derive(Default)]
pub struct Plan<H: HashKind> {
    pub trees: BTreeMap<Id<H>, Vec<u8>>,
    pub blobs: BTreeMap<Id<H>, Vec<u8>>,
    pub conflicts: BTreeMap<Vec<u8>, Stages<H>>,
    pub messages: Vec<Message>,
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
}

pub struct Merged<H: HashKind> {
    pub root: Id<H>,
    pub plan: Plan<H>,
}

#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub renames: Option<Renames>,
    pub labels: [&'a [u8]; 3],
    pub favor: Favor,
    pub style: Style,
    pub whitespace: Whitespace,
}
impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            renames: Some(Renames::default()),
            labels: [b"base", b"ours", b"theirs"],
            favor: Favor::Conflict,
            style: Style::Merge,
            whitespace: Whitespace::Exact,
        }
    }
}

impl<H: HashKind> Plan<H> {
    fn message(&mut self, path: &[u8], kind: Kind) {
        self.messages.push(Message { kind, paths: vec![path.to_vec()] });
    }

    fn load(&self, store: &impl Objects<H>, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = self.blobs.get(&id) {
            out.extend_from_slice(bytes);
            Ok(())
        } else {
            store.read_blob(id, out)
        }
    }

    fn resolve(
        &mut self,
        store: &impl Objects<H>,
        options: &Options<'_>,
        merger: &mut Merger,
        path: &[u8],
        stages: Stages<H>,
        nested: bool,
    ) -> Result<Option<Item<H>>> {
        if let Some(selected) = trivial(stages) {
            return Ok(selected);
        }
        let [base, ours, theirs] = stages;
        let (Some(a), Some(b)) = (ours, theirs) else {
            self.message(path, Kind::ModifyDelete);
            self.conflicts.insert(path.to_vec(), stages);
            return Ok(ours.or(theirs));
        };
        if a.mode & 0o170000 != b.mode & 0o170000 {
            return Err(Error::unsupported("merge across distinct file types"));
        }
        let mode = trivial(stages.map(|s| s.map(|v| v.mode))).flatten();
        let mut conflict = mode.is_none();
        let id = if let Some(id) = trivial(stages.map(|s| s.map(|v| v.id))).flatten() {
            id
        } else if a.mode == 0o120000 {
            conflict |= options.favor == Favor::Conflict;
            if options.favor == Favor::Theirs { b.id } else { a.id }
        } else if a.mode == 0o160000 {
            return Err(Error::unsupported("submodule merge"));
        } else {
            let mut ancestor = Vec::new();
            let mut left = Vec::new();
            let mut right = Vec::new();
            if let Some(old) = base.filter(|v| v.mode & 0o170000 == 0o100000) {
                self.load(store, old.id, &mut ancestor)?;
            }
            self.load(store, a.id, &mut left)?;
            self.load(store, b.id, &mut right)?;
            let [base, ours, theirs] = options.labels;
            let mut settings =
                Settings { base, ours, theirs, style: options.style, favor: options.favor, ..Settings::low_level() };
            settings.marker_size += u16::from(nested);
            settings.diff.algorithm = Algorithm::Histogram;
            settings.diff.whitespace = options.whitespace;
            let result = merger.merge(&ancestor, &left, &right, settings);
            if result.binary && result.conflicts != 0 {
                self.message(path, Kind::Binary);
            }
            self.message(path, Kind::AutoMerging);
            conflict |= result.conflicts != 0;
            let id = hash_object(ObjectKind::Blob, &result.data)?;
            self.blobs.insert(id, result.data);
            id
        };
        if conflict {
            self.message(path, Kind::Contents);
            self.conflicts.insert(path.to_vec(), stages);
        }
        Ok(Some(Item { id, mode: mode.unwrap_or(a.mode) }))
    }
}

/// Merge by path, without rename detection. Roots and labels are in index
/// stage order (ancestor, ours, theirs).
pub fn by_path<H: HashKind>(store: &impl Objects<H>, roots: [Id<H>; 3], options: &Options<'_>) -> Result<Merged<H>> {
    trees(store, roots, &Options { renames: None, ..*options })
}

/// Three-way merge in stage order. The object source is never written to.
pub fn trees<H: HashKind>(store: &impl Objects<H>, roots: [Id<H>; 3], options: &Options<'_>) -> Result<Merged<H>> {
    if options.favor == Favor::Union {
        return Err(Error::unsupported("union strategy option"));
    }
    let mut plan = Plan::default();
    if let Some(root) = trivial(roots) {
        if root != roots[1] {
            plan.checkout.insert(Vec::new(), Some(Item { mode: crate::DIRECTORY, id: root }));
        }
        return Ok(Merged { root, plan });
    }
    let mut scan = Scan::default();
    scan.open(store, &mut Vec::new(), roots.map(Some))?;
    let mut entries = Entries::new();
    let mut merger = Merger::default();
    let moves = rename::apply(&mut scan, store, options, &mut merger, &mut plan)?;
    for (path, &stages) in scan.pending.iter().rev() {
        if let [_, Some(a), Some(b)] = stages
            && a.mode & 0o170000 != b.mode & 0o170000
            && trivial(stages).is_none()
        {
            scan.separate(&mut entries, &mut plan, path, options, stages)?;
            continue;
        }
        let forced = moves.conflicts.contains(path);
        if !forced && stages[1].is_none() && stages[2].is_none() {
            continue;
        }
        let displaced = scan.directory_survives(&entries, path);
        let target = if displaced {
            let branch = if stages[1].is_some() { options.labels[1] } else { options.labels[2] };
            scan.displace(&entries, &mut plan, path, branch)?
        } else {
            path.clone()
        };
        let labels = moves.names.get(path).map(|names| rename::labels(options, names.each_ref().map(Vec::as_slice)));
        let opts =
            Options { labels: labels.as_ref().map_or(options.labels, |v| v.each_ref().map(Vec::as_slice)), ..*options };
        let selected = if forced && stages[0].is_some() && (stages[1].is_none() || stages[2].is_none()) {
            let item = stages[1].or(stages[2]);
            if item.is_some() && item.map(|v| v.id) != stages[0].map(|v| v.id) {
                plan.message(&target, Kind::ModifyDelete);
            }
            item
        } else {
            plan.resolve(store, &opts, &mut merger, &target, stages, false)?
        };
        if let Some(item) = selected {
            if displaced || forced {
                plan.conflicts.entry(target.clone()).or_insert(stages);
            }
            entries.insert(target, item);
        }
    }
    plan.messages.sort_by(|a, b| a.paths.first().cmp(&b.paths.first()));
    let root = scan.finish(entries, &mut plan)?;
    Ok(Merged { root, plan })
}
