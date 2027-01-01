//! Temporary output of the parallel boundary scan, consumed after joining.
use super::{Link, ObjectKind};
use std::ops::ControlFlow::{self, Break, Continue};

// Byte arrays preserve all 64 bits (including corrupt offsets) without
// padding every slot to two words. These bytes never leave this process.
#[derive(Clone, Copy)]
pub(in crate::pack) enum Slot {
    Whole(ObjectKind),
    Ofs([u8; 8]),
    Ref([u8; 8]),
    Visited([u8; 8]),
}

impl From<Link> for Slot {
    fn from(link: Link) -> Self {
        match link {
            Link::Whole(kind) => Self::Whole(kind),
            Link::Ofs(base) => Self::Ofs(base.to_ne_bytes()),
            Link::Ref(base) => Self::Ref(base.to_ne_bytes()),
        }
    }
}

impl Slot {
    pub(in crate::pack) fn is_blob(self) -> bool {
        matches!(self, Self::Whole(ObjectKind::Blob))
    }

    #[cfg(test)]
    pub(super) fn unvisited(mut self) -> Link {
        self.visit(12, true).continue_value().expect("worker returned a visited row")
    }

    pub(in crate::pack) fn mark(&mut self, start: u64) {
        *self = Self::Visited(start.to_ne_bytes());
    }

    // Roots run in offset order. A previous owner has already proved the
    // rest of this chain; seeing our own mark again means a cycle.
    pub(in crate::pack) fn link(self) -> ControlFlow<u64, Link> {
        match self {
            Self::Whole(kind) => Continue(Link::Whole(kind)),
            Self::Ofs(base) => Continue(Link::Ofs(u64::from_ne_bytes(base))),
            Self::Ref(base) => Continue(Link::Ref(u64::from_ne_bytes(base))),
            Self::Visited(owner) => Break(u64::from_ne_bytes(owner)),
        }
    }

    pub(in crate::pack) fn visit(&mut self, start: u64, root: bool) -> ControlFlow<u64, Link> {
        let link = self.link()?;
        // An OFS-only chain can never return to its root. Defer that
        // write until a REF actually crosses the frontier.
        if !root {
            self.mark(start);
        }
        Continue(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_tags_never_steal_offset_or_owner_bits() {
        // Even a bad REF must reach the bounds check unchanged, never turn
        // into a valid OFS, a traversal mark or a whole blob.
        let offsets = [0, 1, 11, 12, 13, u32::MAX as u64, 1 << 32, 1 << 63, (1 << 63) + 12, u64::MAX];
        for base in offsets {
            for owner in offsets {
                for link in [Link::Ofs(base), Link::Ref(base)] {
                    for root in [false, true] {
                        let mut slot = Slot::from(link);
                        assert_eq!(slot.visit(owner, root), Continue(link));
                        if root {
                            assert_eq!(slot.visit(owner, true), Continue(link));
                            slot.mark(owner);
                        }
                        assert_eq!(slot.visit(owner, false), Break(owner));
                        assert_eq!(slot.visit(!owner, true), Break(owner));
                    }
                }
            }
        }
    }

    #[test]
    fn whole_rows_reached_from_an_earlier_root_keep_the_first_owner() {
        for kind in [ObjectKind::Blob, ObjectKind::Commit, ObjectKind::Tree, ObjectKind::Tag] {
            let link = Link::Whole(kind);
            let mut slot = Slot::from(link);
            assert_eq!(slot.visit(12, true), Continue(link));
            assert_eq!(slot.visit(19, false), Continue(link));
            assert_eq!(slot.visit(19, false), Break(19));
            assert_eq!(slot.visit(20, true), Break(19));
        }
    }
}
