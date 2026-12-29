//! Merge saved conflict stages into the sorted resolve-undo stream.
use super::{
    Edit, Entry,
    decode::{bad, take},
};
use fori_core::{HashKind, Id, Result};
use std::io::Write;

fn field<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = memchr::memchr(0, data).ok_or_else(bad)?;
    let value = take(data, n)?;
    take(data, 1)?;
    Ok(value)
}
type Stages<H> = [Option<(u32, Id<H>)>; 3];
/// A saved conflict. Stages 1, 2 and 3 are base, ours and theirs.
#[derive(Debug, Clone, Copy)]
pub struct ResolveUndo<'a, H: HashKind> {
    pub path: &'a [u8],
    pub stages: [Option<(u32, Id<H>)>; 3],
}
fn read_stages<H: HashKind>(data: &mut &[u8]) -> Result<Stages<H>> {
    let mut modes = [0; 3];
    for m in &mut modes {
        *m = u32::from_str_radix(std::str::from_utf8(field(data)?).map_err(|_| bad())?, 8).map_err(|_| bad())?;
    }
    let mut stages = [None; 3];
    for (slot, mode) in stages.iter_mut().zip(modes) {
        if mode != 0 {
            *slot = Some((mode, Id::<H>::from_bytes(take(data, H::LEN)?).ok_or_else(bad)?));
        }
    }
    Ok(stages)
}
impl<H: HashKind> super::Index<H> {
    /// Borrow REUC paths for object traversal, stopping after the first error.
    pub fn resolve_undo(&self) -> impl Iterator<Item = Result<ResolveUndo<'_, H>>> + '_ {
        let mut data = self.extension(b"REUC").unwrap_or_default();
        std::iter::from_fn(move || {
            if data.is_empty() {
                return None;
            }
            let result = field(&mut data).and_then(|path| {
                if path.is_empty() {
                    return Err(bad());
                }
                Ok(ResolveUndo { path, stages: read_stages(&mut data)? })
            });
            if result.is_err() {
                data = b"";
            }
            Some(result)
        })
    }
}
pub(super) struct Undo<'a, H: HashKind> {
    old: &'a [u8],
    existing: bool,
    restored: &'a [Edit<'a, H>],
    path: Vec<u8>,
    stages: Stages<H>,
    data: Vec<u8>,
}
impl<'a, H: HashKind> Undo<'a, H> {
    pub(super) fn new(old: Option<&'a [u8]>, restored: &'a [Edit<'a, H>]) -> Self {
        Self {
            old: old.unwrap_or_default(),
            existing: old.is_some(),
            restored,
            path: Vec::new(),
            stages: [None; 3],
            data: Vec::new(),
        }
    }
    fn consumed(&self, name: &[u8]) -> bool {
        let i = self.restored.partition_point(|edit| edit.path() < name);
        matches!(self.restored.get(i), Some(Edit::Put(e)) if e.path == name && e.stage != 0)
    }
    fn flush(&mut self) -> Result<()> {
        if self.path.is_empty() {
            return Ok(());
        }
        while !self.old.is_empty() {
            let mut data = self.old;
            let name = field(&mut data)?;
            if name > self.path.as_slice() {
                break;
            }
            let stages = read_stages::<H>(&mut data)?;
            if name == self.path {
                for (slot, saved) in self.stages.iter_mut().zip(stages) {
                    *slot = slot.or(saved);
                }
            } else if !self.consumed(name) {
                self.data.extend_from_slice(self.old.get(..self.old.len() - data.len()).ok_or_else(bad)?);
            }
            self.old = data;
        }
        self.data.extend_from_slice(&self.path);
        self.data.push(0);
        for stage in self.stages {
            write!(self.data, "{:o}\0", stage.map_or(0, |s| s.0)).map_err(|_| bad())?;
        }
        for (_, id) in self.stages.into_iter().flatten() {
            self.data.extend_from_slice(id.as_bytes());
        }
        self.path.clear();
        self.stages = [None; 3];
        Ok(())
    }
    pub(super) fn record(&mut self, e: Entry<'_, H>) -> Result<()> {
        if e.stage == 0 || self.consumed(e.path) {
            return Ok(());
        }
        if self.path != e.path {
            self.flush()?;
            self.path.extend_from_slice(e.path);
        }
        *self.stages.get_mut(usize::from(e.stage - 1)).ok_or_else(bad)? = Some((e.mode, e.id));
        Ok(())
    }
    pub(super) fn write(mut self, out: &mut Vec<u8>) -> Result<()> {
        self.flush()?;
        if !self.restored.is_empty() {
            while !self.old.is_empty() {
                let record = self.old;
                let name = field(&mut self.old)?;
                read_stages::<H>(&mut self.old)?;
                if !self.consumed(name) {
                    self.data.extend_from_slice(record.get(..record.len() - self.old.len()).ok_or_else(bad)?);
                }
            }
        }
        let size = self.data.len().checked_add(self.old.len()).and_then(|n| u32::try_from(n).ok()).ok_or_else(bad)?;
        // Git writes a zero-length extension after consuming the last item.
        if size != 0 || self.existing {
            out.extend_from_slice(b"REUC");
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(&self.data);
            out.extend_from_slice(self.old);
        }
        Ok(())
    }
}
