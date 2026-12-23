//! Results that are cached as notes. Ported from notes-cache.c.

use crate::commit::{commit_tree, lookup_commit_reference_gently};
use crate::hash::ObjectId;
use crate::notes::{NOTES_INIT_EMPTY, NOTES_INIT_WRITABLE, NotesTree, combine_notes_overwrite};
use crate::notes_utils::commit_subject;
use crate::object::ObjectType;
use crate::refs::{ActionOnErr, get_main_ref_store};
use crate::repository::{Repository, the_repository};

/// A notes tree whose commit message tells how the notes were made.
pub struct NotesCache {
    tree: NotesTree,
    validity: Vec<u8>,
}

fn match_validity(r: &'static Repository, ref_: &[u8], validity: &[u8]) -> bool {
    get_main_ref_store(the_repository())
        .read_ref(ref_)
        .and_then(|oid| lookup_commit_reference_gently(r, &oid, true))
        .is_some_and(|commit| commit_subject(r, commit) == validity)
}

impl std::fmt::Debug for NotesCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NotesCache({})", crate::usage::b(self.tree.ref_()))
    }
}

impl NotesCache {
    /// `notes_cache_init()`: reads refs/notes/`name`, but starts with an empty
    /// cache unless it was made with the same `validity`.
    pub fn new(r: &'static Repository, name: &[u8], validity: &[u8]) -> NotesCache {
        let ref_ = [b"refs/notes/", name].concat();
        let empty = if match_validity(r, &ref_, validity) { 0 } else { NOTES_INIT_EMPTY };
        let tree = NotesTree::new(Some(&ref_), Some(combine_notes_overwrite), NOTES_INIT_WRITABLE | empty);
        NotesCache { tree, validity: validity.to_vec() }
    }

    /// `notes_cache_write()`: false after an error.
    pub fn write(&mut self) -> bool {
        if !self.tree.dirty {
            return true;
        }
        let Some(tree_oid) = self.tree.write() else { return false };
        let Some(commit_oid) = commit_tree(&self.validity, &tree_oid, None, None, None) else { return false };
        let refs = get_main_ref_store(the_repository());
        refs.update_ref(Some(b"update notes cache"), self.tree.ref_(), &commit_oid, None, 0, ActionOnErr::Quiet) == 0
    }

    /// `notes_cache_get()`
    pub fn get(&mut self, key: &ObjectId) -> Option<Vec<u8>> {
        let value_oid = self.tree.get(key)?;
        the_repository().objects().read_object(&value_oid).map(|(_, value)| value)
    }

    /// `notes_cache_put()`: false after an error.
    pub fn put(&mut self, key: &ObjectId, data: &[u8]) -> bool {
        the_repository()
            .objects()
            .write_object(data, ObjectType::Blob)
            .is_some_and(|value_oid| self.tree.add(key, &value_oid, None) == 0)
    }
}
