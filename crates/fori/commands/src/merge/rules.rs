//! A private replay has not checked out its new attribute files yet. Only
//! substitute rules that the checkout would have changed. All other rules
//! still come from disk, even when a tracked rules file is missing there.
use super::{Attributes, Source, select};
use fori_core::{HashKind, Id, Result};
use fori_diff::{
    DIRECTORY, ReadTrees, TreeIter,
    merge::{Objects, Plan},
};
use fori_odb::ObjectStore;
use fori_repo::Repository;
use std::cell::RefCell;

pub(super) struct Rules<H: HashKind> {
    disk: Id<H>,
    current: Id<H>,
    layers: Option<fori_repo::Attributes>,
    dirs: Vec<(usize, [Option<Id<H>>; 2])>,
    prefix: Vec<u8>,
    scratch: Vec<u8>,
}
impl<H: HashKind> Rules<H> {
    pub(super) fn new(disk: Id<H>, current: Id<H>) -> Self {
        Self { disk, current, layers: None, dirs: Vec::new(), prefix: Vec::new(), scratch: Vec::new() }
    }
    pub(super) fn query(
        &mut self,
        repo: &Repository,
        objects: &ObjectStore<H>,
        pending: &Plan<H>,
        path: &[u8],
        mut read: impl FnMut(&[u8], &mut Vec<u8>) -> Result<bool>,
    ) -> Result<Attributes<'static>> {
        let store = Source {
            trees: crate::stage::Store(objects),
            driver_root: None,
            objects,
            pending: Some(pending),
            children: None,
            attrs: RefCell::new(|_: &[u8]| Ok(Attributes::default())),
        };
        let attrs = match &mut self.layers {
            Some(layers) => layers,
            None => self.layers.insert(fori_repo::Attributes::open(repo)?),
        };
        while !self.prefix.is_empty()
            && !path.strip_prefix(self.prefix.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
        {
            self.dirs.pop();
            attrs.pop();
            self.prefix.truncate(self.dirs.last().map_or(0, |(len, _)| *len));
        }
        let start = self.prefix.len();
        for end in std::iter::once(0)
            .chain(path.iter().enumerate().filter_map(|(n, c)| (*c == b'/' && n > start).then_some(n)))
        {
            if end == 0 && !self.dirs.is_empty() {
                continue;
            }
            let mut dirs = [Some(self.disk), Some(self.current)];
            if let Some((len, parent)) = self.dirs.last() {
                let name = path.get(*len..end).unwrap_or_default();
                let name = name.strip_prefix(b"/").unwrap_or(name);
                for (dir, &id) in dirs.iter_mut().zip(parent) {
                    *dir = find(&store, id, name, true, &mut self.scratch)?;
                }
            }
            self.prefix.clear();
            self.prefix.extend_from_slice(path.get(..end).unwrap_or_default());
            self.dirs.push((end, dirs));
            if attrs.resume(&self.prefix) {
                continue;
            }
            let [before, after] = dirs;
            let old = find(&store, before, b".gitattributes", false, &mut self.scratch)?;
            let new = find(&store, after, b".gitattributes", false, &mut self.scratch)?;
            self.scratch.clear();
            if old == new {
                if end != 0 {
                    self.prefix.push(b'/');
                }
                self.prefix.extend_from_slice(b".gitattributes");
                read(&self.prefix, &mut self.scratch)?;
                self.prefix.truncate(end);
            } else if let Some(id) = new {
                store.read_blob(id, &mut self.scratch)?;
            }
            attrs.push(&self.prefix, &self.scratch);
        }
        select(&attrs.query(path, false), &repo.config)
    }
}
fn find<H: HashKind>(
    store: &impl ReadTrees<H>,
    dir: Option<Id<H>>,
    name: &[u8],
    directory: bool,
    scratch: &mut Vec<u8>,
) -> Result<Option<Id<H>>> {
    if let Some(id) = dir {
        store.read_tree(id, scratch)?;
        for entry in TreeIter::<H>::new(scratch) {
            let e = entry?;
            if e.name == name && if directory { e.item.mode == DIRECTORY } else { e.item.mode & 0o170000 == 0o100000 } {
                return Ok(Some(e.item.id));
            }
        }
    }
    Ok(None)
}
