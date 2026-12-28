use super::*;
use crate::hash::HashAlgo;
use ObjectType::{Blob, Commit, None, Tag, Tree};

fn check(o: ObjectRef, t: ObjectType, mark: u32) {
    assert!(o.type_() == t, "node type");
    assert!(o.flags() == mark, "distinct slots");
    assert!(o.as_commit().is_some() == (t == Commit));
    assert!(o.as_tree().is_some() == (t == Tree));
    assert!(o.as_tag().is_some() == (t == Tag));
    assert!(o.as_blob().is_some() == (t == Blob));
    match t {
        Commit => assert!(o.as_commit().unwrap().date() == 0),
        Tree => assert!(o.as_tree().unwrap().buffer().is_none()),
        Tag => assert!(o.as_tag().unwrap().tagged().is_none()),
        Blob => assert!(o.as_blob().unwrap().object.flags() == mark),
        _ => (),
    }
}

fn kind() -> ObjectType {
    [Commit, Tree, Tag, Blob][usize::from(kani::any::<u8>() % 4)]
}

fn allocate(s: &AllocState, mark: u32) -> (ObjectRef, ObjectType) {
    let id = HashAlgo::Sha1.null_oid();
    let t = if kani::any() { kind() } else { None };
    let o = match t {
        Commit => s.alloc_commit_node(&id).obj(),
        Tree => s.alloc_tree_node(&id).obj(),
        Tag => s.alloc_tag_node(&id).obj(),
        Blob => s.alloc_blob_node(&id).obj(),
        _ => s.alloc_object_node(&id),
    };
    o.set_flags(mark);
    (o, t)
}

fn specialize((o, t): &mut (ObjectRef, ObjectType)) {
    kani::assume(*t == None);
    *t = kind();
    o.set_type(*t);
}

// The first operation must allocate. A specialization at step two leaves
// no untyped node, so the third operation must then allocate again.
#[kani::proof]
#[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
#[kani::unwind(6)]
fn u03_orders() {
    let s = AllocState::default();
    let mut a = allocate(&s, 1);
    let early = kani::any::<bool>();
    if early {
        specialize(&mut a);
    }
    let mut b = allocate(&s, 2);
    if !early {
        if kani::any() {
            specialize(if kani::any() { &mut a } else { &mut b });
        } else {
            let c = allocate(&s, 3);
            check(c.0, c.1, 3);
        }
    }
    check(a.0, a.1, 1);
    check(b.0, b.1, 2);
    kani::cover!(true, "the end is reached");
}

macro_rules! boundary {
    ($proof:ident, $alloc:ident, $ty:expr) => {
        #[kani::proof]
        #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
        #[kani::unwind(7)]
        fn $proof() {
            let s = AllocState::default();
            let mut nodes = Vec::with_capacity(5);
            for i in 1..=5 {
                let o = s.$alloc(&HashAlgo::Sha1.null_oid()).obj();
                o.set_flags(i);
                nodes.push(o);
            }
            for (i, o) in nodes.into_iter().enumerate() {
                let mut t = $ty;
                if t == None {
                    t = kind();
                    o.set_type(t);
                }
                check(o, t, i as u32 + 1);
            }
            kani::cover!(true, "the end is reached");
        }
    };
}
boundary!(u03_commit, alloc_commit_node, Commit);
boundary!(u03_tree, alloc_tree_node, Tree);
boundary!(u03_blob, alloc_blob_node, Blob);
boundary!(u03_tag, alloc_tag_node, Tag);
boundary!(u03_unknown, alloc_object_node, None);
