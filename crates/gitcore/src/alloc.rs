//! Slab allocator for parsed objects. Ported from alloc.c.
//!
//! Objects live until exit and are referred to by the `Copy` handles
//! [`ObjectRef`], [`CommitRef`], [`TreeRef`], [`BlobRef`] and [`TagRef`], which
//! compare by address. As in C, an object of unknown type gets room for every
//! type, so that it can take on its type later without moving.
//!
//! This is the only module that converts between the generic and the specific
//! view of an object. Every handle points to the start of a slab node, never to
//! a field, so the conversion keeps the provenance of the whole node.

use crate::blob::Blob;
use crate::commit::Commit;
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType};
use crate::tag::Tag;
use crate::tree::Tree;
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::mem::{MaybeUninit, align_of, size_of};
use std::ops::Deref;
use std::ptr::NonNull;

/// Proofs need a few nodes only.
const BLOCKING: usize = if cfg!(kani) { 4 } else { 1024 };

/// Room for an object of any type; `union any_object`.
#[repr(C)]
union AnyObject {
    commit: std::mem::ManuallyDrop<Commit>,
    tree: std::mem::ManuallyDrop<Tree>,
    tag: std::mem::ManuallyDrop<Tag>,
    blob: std::mem::ManuallyDrop<Blob>,
}

/// The unused nodes of the current slab of nodes of type `T`.
struct Slab<T: 'static>(Cell<&'static mut [MaybeUninit<T>]>);

impl<T: 'static> Default for Slab<T> {
    fn default() -> Self {
        Slab(Cell::new(&mut []))
    }
}

impl<T: 'static> Slab<T> {
    fn node(&self) -> NonNull<T> {
        let mut free = self.0.take();
        if free.is_empty() {
            free = Vec::leak(std::iter::repeat_with(MaybeUninit::uninit).take(BLOCKING).collect());
        }
        let (first, rest) = free.split_first_mut().expect("the slab is not empty");
        self.0.set(rest);
        NonNull::from(first).cast()
    }
}

/// The allocators of one repository.
#[derive(Default)]
pub struct AllocState {
    commits: Slab<Commit>,
    trees: Slab<Tree>,
    blobs: Slab<Blob>,
    tags: Slab<Tag>,
    unknown: Slab<AnyObject>,
}

macro_rules! handles {
    ($($(#[$doc:meta])* $name:ident => $node:ident;)*) => {$(
        $(#[$doc])*
        pub struct $name(NonNull<$node>);

        impl Clone for $name {
            fn clone(&self) -> Self {
                *self
            }
        }
        impl Copy for $name {}
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
        impl Eq for $name {}
        impl Hash for $name {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
        impl Deref for $name {
            type Target = $node;
            fn deref(&self) -> &$node {
                // SAFETY: handles are only made for initialized slab nodes of
                // this type, which are never freed or mutably borrowed.
                unsafe { self.0.as_ref() }
            }
        }
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($node), "({})"), self.obj().oid)
            }
        }
    )*};
}

handles! {
    /// `struct object *`
    ObjectRef => Object;
    /// `struct commit *`
    CommitRef => Commit;
    /// `struct tree *`
    TreeRef => Tree;
    /// `struct blob *`
    BlobRef => Blob;
    /// `struct tag *`
    TagRef => Tag;
}

/// Objects for harnesses, which are in no table.
#[cfg(kani)]
impl CommitRef {
    pub(crate) fn leak(oid: &ObjectId) -> CommitRef {
        let object = Object::new(ObjectType::Commit, *oid);
        CommitRef(NonNull::from(Box::leak(Box::new(Commit { object, body: Default::default() }))))
    }
}

#[cfg(kani)]
impl TreeRef {
    pub(crate) fn leak(oid: &ObjectId) -> TreeRef {
        let object = Object::new(ObjectType::Tree, *oid);
        TreeRef(NonNull::from(Box::leak(Box::new(Tree { object, body: Default::default() }))))
    }
}

impl ObjectRef {
    /// So that all handles have the same method.
    pub fn obj(self) -> ObjectRef {
        self
    }
}

macro_rules! typed {
    ($name:ident, $node:ident, $body:ident, $slab:ident, $alloc:ident, $cast:ident) => {
        const _: () =
            assert!(size_of::<$node>() <= size_of::<AnyObject>() && align_of::<$node>() <= align_of::<AnyObject>());

        impl $name {
            /// `&item->object`
            pub fn obj(self) -> ObjectRef {
                ObjectRef(self.0.cast())
            }
        }

        impl ObjectRef {
            /// The C cast to the specific type; `None` for other types.
            pub fn $cast(self) -> Option<$name> {
                (self.type_() == ObjectType::$node).then(|| $name(self.0.cast()))
            }
        }

        impl AllocState {
            pub(crate) fn $alloc(&self, oid: &ObjectId) -> $name {
                let node = self.$slab.node();
                let object = Object::new(ObjectType::$node, *oid);
                // SAFETY: `node` is an unused node of this type.
                unsafe { node.write($node { object, body: Default::default() }) };
                $name(node)
            }
        }
    };
}

typed!(CommitRef, Commit, CommitBody, commits, alloc_commit_node, as_commit);
typed!(TreeRef, Tree, TreeBody, trees, alloc_tree_node, as_tree);
typed!(BlobRef, Blob, BlobBody, blobs, alloc_blob_node, as_blob);
typed!(TagRef, Tag, TagBody, tags, alloc_tag_node, as_tag);

impl AllocState {
    /// `alloc_object_node()`
    pub(crate) fn alloc_object_node(&self, oid: &ObjectId) -> ObjectRef {
        let node = self.unknown.node().cast::<Object>();
        // SAFETY: `node` is unused and large enough, and every object type
        // starts with an `Object`.
        unsafe { node.write(Object::new(ObjectType::None, *oid)) };
        ObjectRef(node)
    }
}

impl ObjectRef {
    /// Gives an object of unknown type its type.
    pub(crate) fn set_type(self, ty: ObjectType) {
        assert!(self.type_() == ObjectType::None);
        // SAFETY: an object without a type is an `AnyObject` node whose body is
        // unused: no handle to its body exists before the type is set.
        unsafe {
            match ty {
                ObjectType::Commit => (&raw mut (*self.0.cast::<Commit>().as_ptr()).body).write(Default::default()),
                ObjectType::Tree => (&raw mut (*self.0.cast::<Tree>().as_ptr()).body).write(Default::default()),
                ObjectType::Blob => {}
                ObjectType::Tag => (&raw mut (*self.0.cast::<Tag>().as_ptr()).body).write(Default::default()),
                _ => BUG!("not the type of an object: {:?}", ty),
            }
        }
        self.set_type_field(ty);
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HashAlgo;

    #[test]
    fn handles_convert_and_unknown_objects_take_a_type() {
        let state = AllocState::default();
        let oid = HashAlgo::Sha1.null_oid();
        let c = state.alloc_commit_node(&oid);
        assert_eq!(c.obj().as_commit(), Some(c));
        assert!(c.obj().as_tree().is_none());
        let others: Vec<_> = (0..2 * BLOCKING).map(|_| state.alloc_object_node(&oid)).collect();
        for (i, o) in others.iter().enumerate() {
            let ty = [ObjectType::Commit, ObjectType::Tree, ObjectType::Blob, ObjectType::Tag][i % 4];
            assert!(o.as_commit().is_none());
            o.set_flags(i as u32);
            o.set_type(ty);
            assert_eq!((o.type_(), o.flags()), (ty, i as u32));
        }
        let (a, b) = (others[0].as_commit().unwrap(), others[4].as_commit().unwrap());
        assert_ne!(a.index(), b.index());
        assert_eq!(a.obj(), others[0]);
        assert!(others[1].as_tree().unwrap().buffer().is_none());
        assert!(others[3].as_tag().unwrap().tagged().is_none());
    }
}
