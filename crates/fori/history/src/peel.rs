use crate::{Commit, Tag};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

/// Stop at the first object (`^{object}`), the first non-tag (`^{}`), or a requested type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Peel {
    Object,
    Tags,
    To(ObjectKind),
}

pub fn peel<H: HashKind>(
    store: &ObjectStore<H>,
    id: Id<H>,
    want: Peel,
    scratch: &mut Vec<u8>,
) -> Result<(Id<H>, ObjectKind)> {
    peel_with(store, id, want, scratch, |_| {})
}

/// `--points-at` tests every intermediate tag too. Only read bodies on the way to the target.
pub fn peel_with<H: HashKind>(
    store: &ObjectStore<H>,
    mut id: Id<H>,
    want: Peel,
    scratch: &mut Vec<u8>,
    mut visit: impl FnMut(Id<H>),
) -> Result<(Id<H>, ObjectKind)> {
    let mut declared: Option<ObjectKind> = None;
    for _ in 0..64 {
        let kind = store.header(&id)?.0;
        if let Some(expected) = declared
            && expected != kind
        {
            return Err(Error::corrupt(format!("object {id} is not a {}", expected.name())));
        }
        visit(id);
        if want == Peel::Object || want == Peel::To(kind) || (want == Peel::Tags && kind != ObjectKind::Tag) {
            return Ok((id, kind));
        }
        match kind {
            ObjectKind::Tag => {
                store.read(&id, scratch)?;
                let tag = Tag::parse(scratch)?;
                declared = Some(tag.kind);
                id = tag.target;
            }
            ObjectKind::Commit if want == Peel::To(ObjectKind::Tree) => {
                store.read(&id, scratch)?;
                declared = None;
                id = Commit::parse(scratch)?.tree;
            }
            _ => return Err(Error::invalid("unexpected object type")),
        }
    }
    Err(Error::corrupt("too many nested tags"))
}
