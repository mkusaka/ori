//! Resolve children first: a directory whose last child went away no
//! longer competes with the file at the same name.
use super::{
    Kind, Message, Options, Plan, Stages,
    tree::{Entries, Scan, split},
};
use crate::{Item, TreeIter};
use fori_core::{Error, HashKind, Result};

impl<H: HashKind> Scan<H> {
    pub(super) fn occupied(&self, path: &[u8]) -> Result<bool> {
        if self.pending.contains_key(path) || self.common.contains_key(path) {
            return Ok(true);
        }
        let (parent, name) = split(path);
        if let Some(bytes) = self.common.get(parent) {
            for entry in TreeIter::<H>::new(bytes) {
                if entry?.name == name {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn unique(&self, entries: &Entries<H>, path: &[u8], branch: &[u8]) -> Result<Vec<u8>> {
        let mut name = path.to_vec();
        name.push(b'~');
        name.extend(branch.iter().map(|&b| if b == b'/' { b'_' } else { b }));
        let len = name.len();
        for n in 0..=usize::MAX {
            if !self.occupied(&name)? && !entries.contains_key(&name) {
                return Ok(name);
            }
            name.truncate(len);
            name.extend_from_slice(format!("_{n}").as_bytes());
        }
        Err(Error::invalid("no free conflict path"))
    }

    pub(super) fn directory_survives(&self, entries: &Entries<H>, path: &[u8]) -> bool {
        let Some(common) = self.common.get(path) else {
            return false;
        };
        if !common.is_empty() {
            return true;
        }
        let mut prefix = path.to_vec();
        prefix.push(b'/');
        entries.range(prefix.clone()..).next().is_some_and(|(key, _)| key.starts_with(&prefix))
    }

    pub(super) fn displace(
        &self,
        entries: &Entries<H>,
        plan: &mut Plan<H>,
        path: &[u8],
        branch: &[u8],
    ) -> Result<Vec<u8>> {
        let name = self.unique(entries, path, branch)?;
        plan.messages.push(Message { kind: Kind::FileDirectory, paths: vec![name.clone(), path.to_vec()] });
        Ok(name)
    }

    pub(super) fn separate(
        &self,
        entries: &mut Entries<H>,
        plan: &mut Plan<H>,
        path: &[u8],
        options: &Options<'_>,
        [base, ours, theirs]: Stages<H>,
    ) -> Result<()> {
        let kind = |v: Item<H>| v.mode & 0o170000;
        let a = ours.ok_or_else(crate::bad)?;
        let b = theirs.ok_or_else(crate::bad)?;
        let mut paths = vec![path.to_vec()];
        for (side, item, other) in [(1, a, b), (2, b, a)] {
            let dest = if kind(other) == 0o100000 {
                path.to_vec()
            } else {
                let dest = self.unique(entries, path, options.labels[side])?;
                paths.push(dest.clone());
                dest
            };
            let mut stages = [base.filter(|&old| kind(old) == kind(item)), None, None];
            stages[side] = Some(item);
            plan.conflicts.insert(dest.clone(), stages);
            entries.insert(dest, item);
        }
        plan.messages.push(Message { kind: Kind::DistinctModes, paths });
        Ok(())
    }
}
