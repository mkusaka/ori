//! A branch starts with just its root ID. Open directories on the edited
//! path, and collapse children back to IDs when writing the new root.
mod notes;
use super::Objects;
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_diff::{Item, TreeEntry, TreeIter, append_entry, base_name_compare};
pub(super) use notes::Notes;
use std::collections::BTreeMap;

const DIR: u32 = 0o040000;

enum Node<H: HashKind> {
    Stored(Item<H>),
    Changed(Tree<H>),
}

pub(super) enum Tree<H: HashKind> {
    Stored(Id<H>),
    Changed(Directory<H>),
}

#[derive(Default)]
pub(super) struct Directory<H: HashKind>(BTreeMap<Vec<u8>, Node<H>>);

fn split(path: &[u8]) -> Result<(&[u8], Option<&[u8]>)> {
    let mut parts = path.splitn(2, |&b| b == b'/');
    let name = parts.next().ok_or_else(|| Error::invalid("empty path"))?;
    Ok((name, parts.next()))
}

fn validate(path: &[u8]) -> Result<()> {
    RepoPath::new(path)?;
    if path.iter().filter(|&&b| b == b'/').count() >= 128 {
        return Err(Error::invalid("fast-import path too deep"));
    }
    Ok(())
}

impl<H: HashKind> Tree<H> {
    pub(super) fn empty() -> Self {
        Self::Changed(Directory::default())
    }

    fn directory(&mut self, objects: &mut Objects<'_, H>) -> Result<&mut Directory<H>> {
        if let Self::Stored(id) = self {
            let mut data = Vec::new();
            if objects.read(id, &mut data)? != ObjectKind::Tree {
                return Err(Error::invalid("expected tree"));
            }
            let mut entries = BTreeMap::new();
            for entry in TreeIter::<H>::new(&data) {
                let entry = entry?;
                entries.insert(entry.name.to_vec(), Node::Stored(entry.item));
            }
            *self = Self::Changed(Directory(entries));
        }
        match self {
            Self::Changed(dir) => Ok(dir),
            _ => Err(Error::corrupt("unopened import tree")),
        }
    }

    pub(super) fn set(&mut self, objects: &mut Objects<'_, H>, path: &[u8], item: Option<Item<H>>) -> Result<()> {
        if path.is_empty() {
            *self = match item {
                None => Self::empty(),
                Some(item) if item.mode == DIR => Self::Stored(item.id),
                _ => return Err(Error::invalid("root requires a tree")),
            };
            return Ok(());
        }
        validate(path)?;
        if item.is_some_and(|entry| entry.mode == 0o120000)
            && path.rsplit(|&b| b == b'/').next().is_some_and(|file| file.eq_ignore_ascii_case(b".gitmodules"))
        {
            return Err(Error::invalid(".gitmodules cannot be a symbolic link"));
        }
        self.edit(objects, path, item)
    }

    fn edit(&mut self, objects: &mut Objects<'_, H>, path: &[u8], item: Option<Item<H>>) -> Result<()> {
        let (name, tail) = split(path)?;
        let dir = &mut self.directory(objects)?.0;
        let Some(tail) = tail else {
            if let Some(value) = item {
                if let Some(node) = dir.get_mut(name) {
                    *node = Node::Stored(value);
                } else {
                    dir.insert(name.to_vec(), Node::Stored(value));
                }
            } else {
                dir.remove(name);
            }
            return Ok(());
        };
        if item.is_none() && !dir.contains_key(name) {
            return Ok(());
        }
        let entry = dir.entry(name.to_vec()).or_insert_with(|| Node::Changed(Self::empty()));
        if let Node::Stored(old) = entry {
            if old.mode != DIR && item.is_none() {
                return Ok(());
            }
            *entry = Node::Changed(if old.mode == DIR { Self::Stored(old.id) } else { Self::empty() });
        }
        if let Node::Changed(child) = entry {
            child.edit(objects, tail, item)?;
            if matches!(child, Self::Changed(entries) if entries.0.is_empty()) {
                dir.remove(name);
            }
        }
        Ok(())
    }

    pub(super) fn lookup(&mut self, objects: &mut Objects<'_, H>, path: &[u8]) -> Result<Option<Item<H>>> {
        if !path.is_empty() {
            validate(path)?;
        }
        self.find(objects, path)
    }

    fn find(&mut self, objects: &mut Objects<'_, H>, path: &[u8]) -> Result<Option<Item<H>>> {
        if path.is_empty() {
            return Ok(Some(Item { mode: DIR, id: self.write(objects)? }));
        }
        let (name, tail) = split(path)?;
        let Some(entry) = self.directory(objects)?.0.get_mut(name) else {
            return Ok(None);
        };
        match (entry, tail) {
            (Node::Stored(item), None) => Ok(Some(*item)),
            (Node::Stored(item), Some(rest)) if item.mode == DIR => Self::Stored(item.id).find(objects, rest),
            (Node::Stored(_), Some(_)) => Ok(None),
            (Node::Changed(child), rest) => child.find(objects, rest.unwrap_or_default()),
        }
    }

    pub(super) fn write(&mut self, objects: &mut Objects<'_, H>) -> Result<Id<H>> {
        let dir = match self {
            Self::Stored(id) => return Ok(*id),
            Self::Changed(dir) => dir,
        };
        let mut sorted = Vec::with_capacity(dir.0.len());
        for (name, node) in &mut dir.0 {
            let item = match node {
                Node::Stored(item) => *item,
                Node::Changed(child) => {
                    let item = Item { mode: DIR, id: child.write(objects)? };
                    *node = Node::Stored(item);
                    item
                }
            };
            sorted.push(TreeEntry { name, item });
        }
        sorted.sort_unstable_by(|a, b| base_name_compare(a.name, a.item.mode, b.name, b.item.mode));
        objects.encoded.clear();
        for entry in sorted {
            append_entry(&mut objects.encoded, entry)?;
        }
        objects.pack.append(ObjectKind::Tree, &objects.encoded)
    }
}
