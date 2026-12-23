//! Parsed objects and the pool that holds them. Ported from object.c.
//!
//! See [`crate::alloc`] for the handles.

use crate::alloc::{AllocState, ObjectRef};
use crate::blob::lookup_blob;
use crate::commit::lookup_commit;
use crate::hash::ObjectId;
use crate::repository::Repository;
use crate::tag::lookup_tag;
use crate::tree::lookup_tree;
use crate::usage::b;
use std::cell::{Cell, RefCell};

/// `enum object_type`. `OBJ_BAD` is expressed as an absent value.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
#[repr(u8)]
pub enum ObjectType {
    #[default]
    None = 0,
    Commit = 1,
    Tree = 2,
    Blob = 3,
    Tag = 4,
    OfsDelta = 6,
    RefDelta = 7,
    Any = 8,
}

impl ObjectType {
    /// `type_name()`; it is a bug to ask for the name of anything else than the
    /// four kinds of objects.
    pub fn name(self) -> &'static str {
        match self {
            ObjectType::Commit => "commit",
            ObjectType::Tree => "tree",
            ObjectType::Blob => "blob",
            ObjectType::Tag => "tag",
            _ => BUG!("could not get a type name for 'enum object_type' value {}", self as u8),
        }
    }

    /// `type_from_string_gently()`.
    pub fn from_name(name: &[u8]) -> Option<ObjectType> {
        [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag]
            .into_iter()
            .find(|t| t.name().as_bytes() == name)
    }

    /// `type_from_string()`
    pub fn from_name_or_die(name: &[u8]) -> ObjectType {
        ObjectType::from_name(name).unwrap_or_else(|| die!("invalid object type \"{}\"", b(name)))
    }

    /// The type with the given number in a pack entry header.
    pub fn from_pack_type(n: u8) -> Option<ObjectType> {
        Some(match n {
            1 => ObjectType::Commit,
            2 => ObjectType::Tree,
            3 => ObjectType::Blob,
            4 => ObjectType::Tag,
            6 => ObjectType::OfsDelta,
            7 => ObjectType::RefDelta,
            _ => return None,
        })
    }

    /// Whether this is a commit, tree, blob or tag.
    pub fn is_object(self) -> bool {
        matches!(self, ObjectType::Commit | ObjectType::Tree | ObjectType::Blob | ObjectType::Tag)
    }

    /// `object_type(mode)`: the type of a tree entry.
    pub fn from_mode(mode: u32) -> ObjectType {
        match mode & S_IFMT {
            S_IFDIR => ObjectType::Tree,
            S_IFGITLINK => ObjectType::Commit,
            _ => ObjectType::Blob,
        }
    }
}

pub const S_IFMT: u32 = 0o170000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFLNK: u32 = 0o120000;
/// A "directory link" is a link to another git directory.
pub const S_IFGITLINK: u32 = 0o160000;
/// Unknown mode (impossible combination `S_IFIFO|S_IFCHR`).
pub const S_IFINVALID: u32 = 0o030000;

/// `S_ISDIR()` for the mode of a tree entry.
pub fn s_isdir(mode: u32) -> bool {
    mode & S_IFMT == S_IFDIR
}

pub fn s_isgitlink(mode: u32) -> bool {
    mode & S_IFMT == S_IFGITLINK
}

pub fn s_issparsedir(mode: u32) -> bool {
    mode == S_IFDIR
}

pub fn ce_permissions(mode: u32) -> u32 {
    if mode & 0o100 != 0 { 0o755 } else { 0o644 }
}

/// The mode that the index records for a file with the given `st_mode`.
pub fn create_ce_mode(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFLNK => S_IFLNK,
        _ if s_issparsedir(mode) => S_IFDIR,
        S_IFDIR | S_IFGITLINK => S_IFGITLINK,
        _ => S_IFREG | ce_permissions(mode),
    }
}

pub fn canon_mode(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFREG => S_IFREG | ce_permissions(mode),
        S_IFLNK => S_IFLNK,
        S_IFDIR => S_IFDIR,
        _ => S_IFGITLINK,
    }
}

/// `parse_mode()`: the octal mode and what follows the space after it.
pub fn parse_mode(s: &[u8]) -> Option<(u16, &[u8])> {
    if s.first() == Some(&b' ') {
        return None;
    }
    let mut mode = 0u32;
    for (i, &c) in s.iter().enumerate() {
        match c {
            b' ' => return Some((mode as u16, &s[i + 1..])),
            b'0'..=b'7' => mode = (mode << 3).wrapping_add(u32::from(c - b'0')),
            _ => return None,
        }
    }
    None
}

pub const FLAG_BITS: u32 = 29;
const ALL_FLAGS: u32 = (1 << FLAG_BITS) - 1;

/// `struct object`. Flags are allocated as described in upstream's object.h.
pub struct Object {
    flags: Cell<u32>,
    parsed: Cell<bool>,
    type_: Cell<ObjectType>,
    pub oid: ObjectId,
}

impl Object {
    pub(crate) fn new(type_: ObjectType, oid: ObjectId) -> Object {
        Object { flags: Cell::new(0), parsed: Cell::new(false), type_: Cell::new(type_), oid }
    }

    pub fn type_(&self) -> ObjectType {
        self.type_.get()
    }

    /// Only for [`ObjectRef::set_type`].
    pub(crate) fn set_type_field(&self, ty: ObjectType) {
        self.type_.set(ty);
    }

    pub fn parsed(&self) -> bool {
        self.parsed.get()
    }

    pub fn set_parsed(&self, parsed: bool) {
        self.parsed.set(parsed);
    }

    pub fn flags(&self) -> u32 {
        self.flags.get()
    }

    /// Whether any of the given flags is set.
    pub fn has(&self, flags: u32) -> bool {
        self.flags.get() & flags != 0
    }

    /// `flags |= ...`
    pub fn set_flags(&self, flags: u32) {
        self.flags.set((self.flags.get() | flags) & ALL_FLAGS);
    }

    /// `flags &= ~...`
    pub fn clear_flags(&self, flags: u32) {
        self.flags.set(self.flags.get() & !flags);
    }

    /// `flags = ...`
    pub fn replace_flags(&self, flags: u32) {
        self.flags.set(flags & ALL_FLAGS);
    }
}

/// `struct parsed_object_pool`
#[derive(Default)]
pub struct ParsedObjectPool {
    /// Open addressing; the size is zero or a power of two.
    obj_hash: RefCell<Vec<Option<ObjectRef>>>,
    nr_objs: Cell<usize>,
    alloc: AllocState,
    pub(crate) grafts: crate::commit::CommitGrafts,
    pub(crate) shallow: crate::shallow::ShallowState,
}

fn insert_obj_hash(obj: ObjectRef, hash: &mut [Option<ObjectRef>]) {
    let mask = hash.len() - 1;
    let mut j = obj.oid.bucket_hash() as usize & mask;
    while hash[j].is_some() {
        j = (j + 1) & mask;
    }
    hash[j] = Some(obj);
}

impl ParsedObjectPool {
    /// `create_object()`: adds the object made by `alloc`.
    pub(crate) fn create(&self, alloc: impl FnOnce(&AllocState) -> ObjectRef) -> ObjectRef {
        let obj = alloc(&self.alloc);
        let mut hash = self.obj_hash.borrow_mut();
        if hash.len() <= self.nr_objs.get() * 2 + 1 {
            let size = if hash.len() < 32 { 32 } else { 2 * hash.len() };
            let old = std::mem::replace(&mut *hash, vec![None; size]);
            for obj in old.into_iter().flatten() {
                insert_obj_hash(obj, &mut hash);
            }
        }
        insert_obj_hash(obj, &mut hash);
        self.nr_objs.set(self.nr_objs.get() + 1);
        obj
    }

    fn lookup(&self, oid: &ObjectId) -> Option<ObjectRef> {
        let mut hash = self.obj_hash.borrow_mut();
        if hash.is_empty() {
            return None;
        }
        let mask = hash.len() - 1;
        let first = oid.bucket_hash() as usize & mask;
        let mut i = first;
        while let Some(obj) = hash[i] {
            if obj.oid == *oid {
                // Move object to where we started to look for it so
                // that we do not need to walk the hash table the next
                // time we look for it.
                hash.swap(i, first);
                return Some(obj);
            }
            i = (i + 1) & mask;
        }
        None
    }

    /// `alloc_commit_node()`: a commit without a name that is not found by a lookup.
    pub(crate) fn alloc_commit_node(&self, null: &ObjectId) -> crate::alloc::CommitRef {
        self.alloc.alloc_commit_node(null)
    }

    /// `get_max_object_index()`: the number of buckets.
    pub fn max_index(&self) -> usize {
        self.obj_hash.borrow().len()
    }

    /// `get_indexed_object()`
    pub fn indexed(&self, idx: usize) -> Option<ObjectRef> {
        self.obj_hash.borrow()[idx]
    }

    /// `clear_object_flags()`
    pub fn clear_flags(&self, flags: u32) {
        for obj in self.obj_hash.borrow().iter().flatten() {
            obj.clear_flags(flags);
        }
    }

    /// `repo_clear_commit_marks()`
    pub fn clear_commit_marks(&self, flags: u32) {
        for obj in self.obj_hash.borrow().iter().flatten() {
            if obj.type_() == ObjectType::Commit {
                obj.clear_flags(flags);
            }
        }
    }
}

pub const PARSE_OBJECT_SKIP_HASH_CHECK: u32 = 1 << 0;
pub const PARSE_OBJECT_DISCARD_TREE: u32 = 1 << 1;

/// Always verify the object type of the tagged object, even in the case where
/// the looked-up object already has an object type.
pub const PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE: u32 = 1 << 0;

/// `enum peel_status`; `Peeled` carries the resulting object and its type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeelStatus {
    Peeled(ObjectId, ObjectType),
    /// The named object, or an object referred to by a tag in the peel chain,
    /// does not exist.
    Invalid,
    /// Not a tag; carries the type.
    NonTag(ObjectType),
    /// The entry contains no peeled value because it is a symref.
    IsSymref,
    /// The symbolic reference cannot even be resolved to an object name.
    Broken,
}

impl ObjectRef {
    /// `object_as_type()`
    pub fn as_type(self, ty: ObjectType, quiet: bool) -> Option<ObjectRef> {
        if self.type_() == ty {
            Some(self)
        } else if self.type_() == ObjectType::None {
            self.set_type(ty);
            Some(self)
        } else {
            if !quiet {
                error!("object {} is a {}, not a {}", self.oid, self.type_().name(), ty.name());
            }
            None
        }
    }
}

impl Repository {
    /// `lookup_object()`: the object, possibly half-initialized, if it has been
    /// heard of before.
    pub fn lookup_object(&self, oid: &ObjectId) -> Option<ObjectRef> {
        self.parsed_objects.lookup(oid)
    }

    /// `lookup_unknown_object()`
    pub fn lookup_unknown_object(&self, oid: &ObjectId) -> ObjectRef {
        self.lookup_object(oid).unwrap_or_else(|| self.parsed_objects.create(|a| a.alloc_object_node(oid)))
    }

    /// `lookup_object_by_type()`
    pub fn lookup_object_by_type(&'static self, oid: &ObjectId, ty: ObjectType) -> Option<ObjectRef> {
        match ty {
            ObjectType::Commit => lookup_commit(self, oid).map(|o| o.obj()),
            ObjectType::Tree => lookup_tree(self, oid).map(|o| o.obj()),
            ObjectType::Tag => lookup_tag(self, oid).map(|o| o.obj()),
            ObjectType::Blob => lookup_blob(self, oid).map(|o| o.obj()),
            _ => BUG!("unknown object type {:?}", ty),
        }
    }

    /// `peel_object_ext()`
    pub fn peel_object(&'static self, name: &ObjectId, flags: u32) -> PeelStatus {
        let mut o = self.lookup_unknown_object(name);
        let resolve = |o: ObjectRef| self.objects().object_type(&o.oid).and_then(|ty| o.as_type(ty, false)).is_some();
        if o.type_() == ObjectType::None && !resolve(o) {
            return PeelStatus::Invalid;
        }
        if o.type_() != ObjectType::Tag {
            return PeelStatus::NonTag(o.type_());
        }
        while o.type_() == ObjectType::Tag {
            let Some(tagged) = self.parse_object(&o.oid).and_then(ObjectRef::as_tag).and_then(|t| t.tagged()) else {
                return PeelStatus::Invalid;
            };
            o = tagged;
            if flags & PEEL_OBJECT_VERIFY_TAGGED_OBJECT_TYPE != 0 && !resolve(o) {
                return PeelStatus::Invalid;
            }
        }
        PeelStatus::Peeled(o.oid, o.type_())
    }

    /// `parse_object_buffer()`
    pub fn parse_object_buffer(&'static self, oid: &ObjectId, ty: ObjectType, buffer: Vec<u8>) -> Option<ObjectRef> {
        match ty {
            ObjectType::Blob => {
                let blob = lookup_blob(self, oid)?;
                blob.parse_buffer();
                Some(blob.obj())
            }
            ObjectType::Tree => {
                let tree = lookup_tree(self, oid)?;
                if tree.buffer().is_none() {
                    tree.object.set_parsed(false);
                }
                if !tree.object.parsed() && tree.parse_buffer(buffer) != 0 {
                    return None;
                }
                Some(tree.obj())
            }
            ObjectType::Commit => {
                let commit = lookup_commit(self, oid)?;
                if commit.parse_buffer(self, &buffer, true) != 0 {
                    return None;
                }
                crate::commit::save_buffer(commit, buffer);
                Some(commit.obj())
            }
            ObjectType::Tag => {
                let tag = lookup_tag(self, oid)?;
                (tag.parse_buffer(self, &buffer) == 0).then(|| tag.obj())
            }
            _ => {
                warning!("object {} has unknown type id {}", oid, ty as u8);
                None
            }
        }
    }

    /// `parse_object_or_die()`
    pub fn parse_object_or_die(&'static self, oid: &ObjectId, name: Option<&[u8]>) -> ObjectRef {
        self.parse_object(oid).unwrap_or_else(|| match name {
            Some(name) => die!("unable to parse object: {}", b(name)),
            None => die!("unable to parse object: {}", oid),
        })
    }

    pub fn parse_object(&'static self, oid: &ObjectId) -> Option<ObjectRef> {
        self.parse_object_with_flags(oid, 0)
    }

    /// `parse_object_with_flags()`
    pub fn parse_object_with_flags(&'static self, oid: &ObjectId, flags: u32) -> Option<ObjectRef> {
        let skip_hash = flags & PARSE_OBJECT_SKIP_HASH_CHECK != 0;
        let discard_tree = flags & PARSE_OBJECT_DISCARD_TREE != 0;
        let odb = self.objects();
        let repl = crate::replace_object::lookup_replace_object(self, oid);

        let obj = self.lookup_object(oid);
        if let Some(obj) = obj.filter(|o| o.parsed()) {
            return Some(obj);
        }
        if skip_hash && let Some(commit) = crate::commit_graph::lookup_commit_in_graph(self, &repl) {
            return Some(commit.obj());
        }

        let known = obj.map_or(ObjectType::None, |o| o.type_());
        if matches!(known, ObjectType::None | ObjectType::Blob) && odb.object_type(oid) == Some(ObjectType::Blob) {
            if !skip_hash {
                let Some(mut stream) = odb.stream_object(oid, None) else {
                    error!("unable to open object stream for {}", oid);
                    return None;
                };
                if !crate::object_file::stream_object_signature(self, &mut stream, &repl) {
                    error!("hash mismatch {}", oid);
                    return None;
                }
            }
            let blob = lookup_blob(self, oid)?;
            blob.parse_buffer();
            return Some(blob.obj());
        }

        // If the caller does not care about the tree buffer and does not
        // care about checking the hash, we can simply verify that we
        // have the on-disk object with the correct type.
        if skip_hash
            && discard_tree
            && matches!(known, ObjectType::None | ObjectType::Tree)
            && odb.object_type(oid) == Some(ObjectType::Tree)
        {
            return lookup_tree(self, oid).map(|t| t.obj());
        }

        let (ty, buffer) = odb.read_object(oid)?;
        if !skip_hash && !crate::object_file::check_object_signature(self, &repl, &buffer, ty) {
            error!("hash mismatch {}", repl);
            return None;
        }
        let obj = self.parse_object_buffer(oid, ty, buffer)?;
        if discard_tree && let Some(tree) = obj.as_tree() {
            tree.free_buffer();
        }
        Some(obj)
    }
}

/// `struct object_array_entry`
#[derive(Clone, Debug)]
pub struct ObjectArrayEntry {
    pub item: ObjectRef,
    pub name: Option<Vec<u8>>,
    pub path: Option<Vec<u8>>,
    pub mode: u32,
}

/// `struct object_array`: pop, filter and clear are those of `Vec`.
pub type ObjectArray = Vec<ObjectArrayEntry>;

/// `add_object_array()`
pub fn add_object_array(obj: ObjectRef, name: Option<&[u8]>, array: &mut ObjectArray) {
    array.push(ObjectArrayEntry { item: obj, name: name.map(<[u8]>::to_vec), path: None, mode: S_IFINVALID });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    #[test]
    fn pool_finds_what_it_creates() {
        let r = Repository::alloc();
        let oid = |i: u32| {
            let mut raw = [0; 20];
            // Few distinct buckets, to exercise collisions.
            raw[0] = i as u8 & 3;
            raw[16..].copy_from_slice(&i.to_be_bytes());
            ObjectId::from_raw(&raw, HashAlgo::Sha1)
        };
        let made: Vec<_> = (0..1000).map(|i| lookup_blob(r, &oid(i)).unwrap()).collect();
        for (i, blob) in made.iter().enumerate() {
            assert_eq!(r.lookup_object(&oid(i as u32)), Some(blob.obj()));
        }
        assert!(r.lookup_object(&oid(1000)).is_none());
        assert_eq!(r.parsed_objects.max_index(), 2048);
        assert!(made[0].obj().as_type(ObjectType::Commit, true).is_none());
        let unknown = r.lookup_unknown_object(&oid(1000));
        assert_eq!(unknown.type_(), ObjectType::None);
        assert_eq!(lookup_commit(r, &oid(1000)).map(|c| c.obj()), Some(unknown));
    }

    #[test]
    fn modes() {
        assert_eq!(parse_mode(b"100644 a"), Some((0o100644, &b"a"[..])));
        assert_eq!(parse_mode(b" a"), None);
        assert_eq!(parse_mode(b"108 a"), None);
        assert_eq!(create_ce_mode(0o100664), 0o100644);
        assert_eq!(create_ce_mode(0o040755), S_IFGITLINK);
        assert_eq!(canon_mode(0o040755), S_IFDIR);
    }
}
