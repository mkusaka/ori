use super::{TreeEntry, TreeIter, bad};
use fori_core::{HashKind, Result};

const SLOTS: usize = 16;
const LIMIT: usize = 512 * 1024;
const RUN: usize = 8;

/// Bounded memo of checked wire records whose edge effects no longer need replay.
/// A caller must not certify a link that can change its meaning in this walk.
#[derive(Default)]
pub struct TreeRuns<H: HashKind> {
    slots: [Slot; SLOTS],
    hash: std::marker::PhantomData<H>,
    next: Vec<Run>,
    checked: u64,
    reused: u64,
}

#[derive(Default)]
struct Slot {
    bytes: Vec<u8>,
    runs: Vec<Run>,
}

#[derive(Clone, Copy, Default)]
struct Run {
    start: usize,
    end: usize,
    first: Name,
    last: Name,
    count: usize,
}

#[derive(Clone, Copy, Default)]
struct Name {
    at: usize,
    len: usize,
    mode: u32,
}

impl Name {
    fn in_run(self, bytes: &[u8]) -> (&[u8], u32) {
        (&bytes[self.at..self.at + self.len], self.mode)
    }
}

impl Run {
    fn save(&mut self, into: &mut Vec<Self>) {
        if self.count >= 4 {
            into.push(*self);
        }
        self.count = 0;
    }

    fn at(runs: &[Self], cursor: &mut usize, offset: usize) -> Option<Self> {
        while runs.get(*cursor).is_some_and(|r| r.start < offset) {
            *cursor += 1;
        }
        runs.get(*cursor).filter(|r| r.start == offset).copied()
    }
}

impl<H: HashKind> TreeRuns<H> {
    pub fn scan(&mut self, bytes: &[u8], mut visit: impl FnMut(TreeEntry<'_, H>) -> Result<bool>) -> Result<()> {
        if !(128..=LIMIT).contains(&bytes.len()) {
            for row in TreeIter::<H>::new(bytes) {
                self.checked += 1;
                visit(row?)?;
            }
            return Ok(());
        }
        // Related trees tend to start with the same name. This selects a
        // buffer only: a hit always compares the actual complete records.
        let key = bytes[..bytes.len().min(24)]
            .iter()
            .take_while(|&&c| c != 0)
            .fold(0usize, |hash, &c| hash.wrapping_mul(31).wrapping_add(usize::from(c)));
        let slot = &mut self.slots[key % SLOTS];
        let (mut head, mut tail) = (0, 0);
        let mut rows = TreeIter::<H>::new(bytes);
        let mut run = Run::default();
        self.next.clear();
        while rows.remaining() != 0 {
            let start = bytes.len() - rows.remaining();
            let matching = |r: Run| rows.data.starts_with(&slot.bytes[r.start..r.end]);
            let cached = Run::at(&slot.runs, &mut head, start).filter(|r| matching(*r)).or_else(|| {
                let shifted = slot.bytes.len().checked_sub(rows.remaining())?;
                (shifted != start).then_some(())?;
                Run::at(&slot.runs, &mut tail, shifted).filter(|r| matching(*r))
            });
            if let Some(mut cached) = cached {
                run.save(&mut self.next);
                // All wire checks are already done on the exact bytes;
                // only ordering against the new predecessor can differ.
                cached.end = start + (cached.end - cached.start);
                cached.start = start;
                let bytes = &bytes[start..];
                let (name, mode) = cached.first.in_run(bytes);
                if !rows.ordered(name, mode) {
                    return Err(bad());
                }
                rows.data = &bytes[cached.end - start..];
                rows.previous = Some(cached.last.in_run(bytes));
                self.reused += cached.count as u64;
                self.next.push(cached);
                continue;
            }
            self.checked += 1;
            let row = rows.next().ok_or_else(bad)??;
            if visit(row)? {
                if run.count == 0 {
                    run.start = start;
                }
                run.end = bytes.len() - rows.remaining();
                run.last = Name {
                    at: run.end - run.start - H::LEN - 1 - row.name.len(),
                    len: row.name.len(),
                    mode: row.item.mode,
                };
                if run.count == 0 {
                    run.first = run.last;
                }
                run.count += 1;
                if run.count == RUN {
                    run.save(&mut self.next);
                }
            } else {
                run.save(&mut self.next);
            }
        }
        run.save(&mut self.next);
        std::mem::swap(&mut slot.runs, &mut self.next);
        slot.bytes.clear();
        slot.bytes.extend_from_slice(bytes);
        Ok(())
    }

    pub fn trace(&self, walk: &str) {
        fori_core::trace::metrics("tree-runs", walk, &[("checked", self.checked), ("reused", self.reused)]);
    }
}

#[test]
fn exact_runs_reuse_edges_without_hiding_bad_join() -> Result<()> {
    use crate::{Item, append_entry};
    use fori_core::{Id, Sha1};
    let data = |names: &[u8]| -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for name in names {
            append_entry(
                &mut out,
                TreeEntry { name: std::slice::from_ref(name), item: Item { id: Id::<Sha1>::null(), mode: 0o100644 } },
            )?;
        }
        Ok(out)
    };
    let mut cache = TreeRuns::<Sha1>::default();
    cache.scan(&data(b"abcdefghijklmnopqstuvwxyz")?, |_| Ok(true))?;
    let mut visited = Vec::new();
    cache.scan(&data(b"abcdefghijklmnopqrstuvwxyz")?, |row| {
        visited.extend_from_slice(row.name);
        Ok(true)
    })?;
    assert_eq!(visited, b"qrstuvwxyz");
    assert!(cache.reused >= 16);
    let mut cache = TreeRuns::<Sha1>::default();
    let alphabet = data(b"abcdefghijklmnopqrstuvwxyz")?;
    cache.scan(&alphabet, |row| Ok(row.name != b"m"))?;
    let mut uncertain = 0;
    cache.scan(&alphabet, |row| {
        uncertain += usize::from(row.name == b"m");
        Ok(true)
    })?;
    assert_eq!(uncertain, 1);

    let mut cache = TreeRuns::<Sha1>::default();
    cache.scan(&alphabet, |_| Ok(true))?;
    assert!(cache.scan(&data(b"abcdefghijklmnozqrstuvwxyz")?, |_| Ok(true)).is_err());
    Ok(())
}
