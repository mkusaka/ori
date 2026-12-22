//! Ordered sets of packs. Ported from packfile-list.c.

use crate::hash::ObjectId;
use crate::packfile::PackedGit;

/// `struct packfile_list`
#[derive(Default, Clone)]
pub struct PackfileList(Vec<&'static PackedGit>);

impl PackfileList {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn as_slice(&self) -> &[&'static PackedGit] {
        &self.0
    }

    fn position(&self, pack: &PackedGit) -> Option<usize> {
        self.0.iter().position(|p| std::ptr::eq(*p, pack))
    }

    pub fn remove(&mut self, pack: &PackedGit) {
        if let Some(i) = self.position(pack) {
            self.0.remove(i);
        }
    }

    /// Moves the pack to the front, or adds it there.
    pub fn prepend(&mut self, pack: &'static PackedGit) {
        match self.position(pack) {
            Some(i) => self.0[..=i].rotate_right(1),
            None => self.0.insert(0, pack),
        }
    }

    pub fn append(&mut self, pack: &'static PackedGit, skip_dup_check: bool) {
        if !skip_dup_check {
            self.remove(pack);
        }
        self.0.push(pack);
    }

    pub(crate) fn sort_by(&mut self, cmp: impl FnMut(&&'static PackedGit, &&'static PackedGit) -> std::cmp::Ordering) {
        self.0.sort_by(cmp);
    }
}

/// `packfile_list_find_oid()`: the pack among `packs` whose index contains the
/// object. For general object lookups, you probably don't want this.
pub fn packfile_list_find_oid(packs: &[&'static PackedGit], oid: &ObjectId) -> Option<&'static PackedGit> {
    packs.iter().copied().find(|p| p.find_pack_entry_one(oid).is_some())
}
