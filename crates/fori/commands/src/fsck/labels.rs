use super::{IndexSource, stored_kind};
use fori_core::{HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::Write;
use std::ops::Range;

// Keep one edge per named object. Copying the entire path at every step
// makes a deep tree or a long chain of merges quadratic in memory.
struct Part {
    prefix: Option<usize>,
    text: Range<usize>,
    generation: usize,
}

#[derive(Default)]
pub(super) struct Labels<H: HashKind> {
    named: HashMap<Id<H>, usize>,
    parts: Vec<Part>,
    text: Vec<u8>,
}

impl<H: HashKind> Labels<H> {
    fn add(&mut self, id: Id<H>, prefix: Option<usize>, generation: usize, write: impl FnOnce(&mut Vec<u8>)) {
        let Entry::Vacant(slot) = self.named.entry(id) else { return };
        let start = self.text.len();
        write(&mut self.text);
        slot.insert(self.parts.len());
        self.parts.push(Part { prefix, text: start..self.text.len(), generation });
    }

    pub(super) fn root(&mut self, id: Id<H>, name: &[u8], timestamp: u64) {
        self.add(id, None, 0, |buf| {
            buf.extend_from_slice(name);
            if timestamp != 0 {
                let _ = write!(buf, "@{{{timestamp}}}");
            }
        });
    }

    pub(super) fn index(&mut self, id: Id<H>, index: &[u8], source: IndexSource<'_>) {
        self.add(id, None, 0, |buf| match source {
            IndexSource::Entry(path) => {
                buf.extend_from_slice(index);
                buf.push(b':');
                buf.extend_from_slice(path);
            }
            IndexSource::Undo(stage, path) => {
                let _ = write!(buf, ":({stage}):");
                buf.extend_from_slice(path);
            }
            IndexSource::CacheTree => buf.push(b':'),
        });
    }

    pub(super) fn children(
        &mut self,
        id: Id<H>,
        kind: ObjectKind,
        data: &[u8],
        links: &[(Id<H>, ObjectKind)],
    ) -> Result<()> {
        let Some(&prefix) = self.named.get(&id) else { return Ok(()) };
        match kind {
            ObjectKind::Tree => {
                for entry in TreeIter::<H>::new(data) {
                    let entry = entry?;
                    if let Some(target) = stored_kind(entry.item.mode) {
                        self.add(entry.item.id, Some(prefix), 0, |buf| {
                            buf.extend_from_slice(entry.name);
                            if target == ObjectKind::Tree {
                                buf.push(b'/');
                            }
                        });
                    }
                }
            }
            ObjectKind::Commit => {
                for (i, &(child, _)) in links.iter().enumerate() {
                    match i {
                        0 => self.add(child, Some(prefix), 0, |buf| buf.push(b':')),
                        1 => {
                            let Some(parent) = self.parts.get(prefix) else { continue };
                            let base = if parent.generation > 0 { parent.prefix } else { Some(prefix) };
                            self.add(child, base, parent.generation.saturating_add(1), |_| {});
                        }
                        _ => self.add(child, Some(prefix), 0, |buf| {
                            let _ = write!(buf, "^{i}");
                        }),
                    }
                }
            }
            ObjectKind::Tag => {
                if let Some(&(target, _)) = links.first() {
                    self.named.entry(target).or_insert(prefix);
                }
            }
            ObjectKind::Blob => (),
        }
        Ok(())
    }

    pub(super) fn append(&self, id: Id<H>, out: &mut Vec<u8>) {
        let Some(&slot) = self.named.get(&id) else { return };
        let mut parts = Vec::new();
        let mut next = self.parts.get(slot);
        while let Some(part) = next {
            parts.push(part);
            next = part.prefix.and_then(|p| self.parts.get(p));
        }
        out.extend_from_slice(b" (");
        for part in parts.into_iter().rev() {
            out.extend_from_slice(self.text.get(part.text.clone()).unwrap_or_default());
            match part.generation {
                0 => (),
                1 => out.push(b'^'),
                n => {
                    let _ = write!(out, "~{n}");
                }
            }
        }
        out.push(b')');
    }
}
