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
    id: Id<H>,
    want: Peel,
    scratch: &mut Vec<u8>,
    visit: impl FnMut(Id<H>),
) -> Result<(Id<H>, ObjectKind)> {
    match walk(store, id, want, scratch, visit)? {
        Target::Found(id, kind) => Ok((id, kind)),
        Target::Mismatch(id, expected) => {
            Err(Error::corrupt(format!("bad tag pointer to {id}: object is not a {}", expected.name())))
        }
    }
}

/// A reference can name a tag whose declared target type is wrong, but
/// its peel must not be cached. Missing objects and read errors still fail.
pub fn peel_for_cache<H: HashKind>(store: &ObjectStore<H>, id: Id<H>, scratch: &mut Vec<u8>) -> Result<Option<Id<H>>> {
    match walk(store, id, Peel::Tags, scratch, |_| {})? {
        Target::Found(peeled, _) => Ok((peeled != id).then_some(peeled)),
        Target::Mismatch(..) => Ok(None),
    }
}

enum Target<H: HashKind> {
    Found(Id<H>, ObjectKind),
    Mismatch(Id<H>, ObjectKind),
}

fn walk<H: HashKind>(
    store: &ObjectStore<H>,
    mut id: Id<H>,
    want: Peel,
    scratch: &mut Vec<u8>,
    mut visit: impl FnMut(Id<H>),
) -> Result<Target<H>> {
    let mut declared: Option<ObjectKind> = None;
    for _ in 0..64 {
        let kind = store.header(&id)?.0;
        if let Some(expected) = declared
            && expected != kind
        {
            return Ok(Target::Mismatch(id, expected));
        }
        visit(id);
        if want == Peel::Object || want == Peel::To(kind) || (want == Peel::Tags && kind != ObjectKind::Tag) {
            return Ok(Target::Found(id, kind));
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
