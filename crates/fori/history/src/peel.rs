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
    for _ in 0..64 {
        let kind = store.header(&id)?.0;
        visit(id);
        if want == Peel::Object || want == Peel::To(kind) || (want == Peel::Tags && kind != ObjectKind::Tag) {
            return Ok((id, kind));
        }
        match kind {
            ObjectKind::Tag => {
                store.read(&id, scratch)?;
                id = Tag::parse(scratch)?.target;
            }
            ObjectKind::Commit if want == Peel::To(ObjectKind::Tree) => {
                store.read(&id, scratch)?;
                id = Commit::parse(scratch)?.tree;
            }
            _ => return Err(Error::invalid("unexpected object type")),
        }
    }
    Err(Error::corrupt("too many nested tags"))
}
