use super::{Position, Row};
use fori_core::HashKind;

// Keep ordinary short walks contiguous. Later positions may be far apart:
// first-parent walks name side parents without necessarily loading them.
const PAGE: usize = 256;

#[derive(Default)]
pub(super) struct Rows<H: HashKind> {
    first: Vec<Option<Row<H>>>,
    later: Vec<Vec<Option<Row<H>>>>,
    pub(super) loaded: usize,
}

impl<H: HashKind> Rows<H> {
    pub(super) fn get(&self, pos: Position) -> Option<&Row<H>> {
        let i = pos.0 as usize;
        let page = if i < PAGE { &self.first } else { self.later.get(i / PAGE - 1)? };
        page.get(i % PAGE)?.as_ref()
    }

    pub(super) fn get_mut(&mut self, pos: Position) -> Option<&mut Row<H>> {
        let i = pos.0 as usize;
        let page = if i < PAGE { &mut self.first } else { self.later.get_mut(i / PAGE - 1)? };
        page.get_mut(i % PAGE)?.as_mut()
    }

    // The caller has already checked the position against the interned names.
    pub(super) fn insert(&mut self, pos: Position, row: Row<H>) {
        let i = pos.0 as usize;
        let page = if i < PAGE {
            &mut self.first
        } else {
            let number = i / PAGE;
            if self.later.len() < number {
                self.later.resize_with(number, Vec::new);
            }
            let page = &mut self.later[number - 1];
            if page.is_empty() {
                page.reserve_exact(PAGE);
            }
            page
        };
        let slot = i % PAGE;
        if page.len() <= slot {
            page.resize_with(slot + 1, || None);
        }
        if page[slot].replace(row).is_none() {
            self.loaded += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{Id, Sha1, Sha256};

    fn row<H: HashKind>(n: u32) -> Row<H> {
        Row {
            tree: Id::null(),
            time: n.into(),
            author: None,
            generation: 1,
            edges: n..n + 1,
            display_offset: None,
            graph_position: None,
        }
    }

    #[test]
    fn untouched_parent_pages_cost_only_directory_entries() {
        fn check<H: HashKind>() {
            let mut rows = Rows::<H>::default();
            let mut previous = Vec::<Option<Row<H>>>::new();
            let count = 16 * PAGE + 1;
            for i in [0, count - 1, 1] {
                let value = row(i as u32);
                previous.resize(count, None);
                previous[i] = Some(value.clone());
                rows.insert(Position(i as u32), value);
            }
            let slots = rows.first.capacity() + rows.later.iter().map(Vec::capacity).sum::<usize>();
            assert_eq!(rows.loaded, 3);
            assert!(slots <= PAGE + 4);
            assert_eq!(rows.later.iter().filter(|p| !p.is_empty()).count(), 1);
            eprintln!(
                "{}: {} names, {} loaded, {} -> {slots} row slots, {} directory bytes",
                H::FORMAT.name(),
                count,
                rows.loaded,
                previous.capacity(),
                rows.later.capacity() * size_of::<Vec<Option<Row<H>>>>()
            );
            for (i, expected) in previous.into_iter().enumerate() {
                assert_eq!(rows.get(Position(i as u32)).map(|r| r.time), expected.map(|r| r.time));
            }
            assert!(rows.get(Position(u32::MAX)).is_none());
            assert!(rows.get_mut(Position(u32::MAX)).is_none());
        }
        check::<Sha1>();
        check::<Sha256>();
    }

    #[test]
    fn short_walk_and_out_of_order_updates_preserve_every_row() {
        let mut rows = Rows::<Sha1>::default();
        for i in 0..129 {
            rows.insert(Position(i), row(i));
        }
        assert_eq!(rows.later.capacity(), 0);
        assert_eq!(rows.first.len(), 129);
        let end = 5 * PAGE + 3;
        for i in (129..end).rev().step_by(2).chain((129..end).rev().skip(1).step_by(2)) {
            let pos = Position(i as u32);
            assert!(rows.get(pos).is_none());
            assert!(rows.get_mut(pos).is_none());
            rows.insert(pos, row(pos.0));
            rows.get_mut(pos).expect("inserted").author = Some(u64::MAX);
        }
        for i in 0..end as u32 {
            let value = rows.get(Position(i)).expect("present");
            assert_eq!(value.author, (i >= 129).then_some(u64::MAX));
            assert_eq!(value.time, u64::from(i));
            assert_eq!(value.edges, i..i + 1);
        }
        rows.insert(Position(PAGE as u32), row(42));
        assert_eq!(rows.loaded, end);
        assert_eq!(rows.get(Position(PAGE as u32)).expect("replaced").time, 42);
    }
}
