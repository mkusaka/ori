//! Resolved conflicts that can be recreated. Ported from resolve-undo.c.

use crate::dir::match_pathspec;
use crate::hash::{HashAlgo, ObjectId};
use crate::parse::strtoumax;
use crate::pathspec::Pathspec;
use crate::read_cache::*;
use crate::string_list::StringList;
use crate::usage::b;

/// `struct resolve_undo_info`: the entries of stages 1 to 3; a mode of zero says
/// that there was none.
#[derive(Clone, Debug)]
pub struct ResolveUndoInfo {
    pub mode: [u32; 3],
    pub oid: [ObjectId; 3],
}

/// The paths and their former stages.
pub type ResolveUndo = StringList<ResolveUndoInfo>;

impl ResolveUndoInfo {
    fn new(algo: HashAlgo) -> ResolveUndoInfo {
        ResolveUndoInfo { mode: [0; 3], oid: [algo.null_oid(); 3] }
    }
}

/// `resolve_undo_write()`
pub fn resolve_undo_write(sb: &mut Vec<u8>, resolve_undo: &ResolveUndo) {
    for item in resolve_undo.iter() {
        let Some(ui) = &item.util else { continue };
        sb.extend_from_slice(&item.string);
        sb.push(0);
        for mode in ui.mode {
            addf!(*sb, "{:o}\0", mode);
        }
        for (oid, _) in ui.oid.iter().zip(ui.mode).filter(|(_, mode)| *mode != 0) {
            sb.extend_from_slice(oid.raw());
        }
    }
}

fn parse(mut data: &[u8], algo: HashAlgo) -> Option<ResolveUndo> {
    let mut resolve_undo = ResolveUndo::new();
    // A string that is followed by something
    let string = |data: &mut &[u8]| {
        let len = data.iter().position(|&c| c == 0).filter(|len| len + 1 < data.len())?;
        let (string, rest) = data.split_at(len);
        *data = &rest[1..];
        Some(string.to_vec())
    };
    while !data.is_empty() {
        let lost = resolve_undo.insert(string(&mut data)?);
        let ui = lost.util.get_or_insert_with(|| ResolveUndoInfo::new(algo));
        for mode in &mut ui.mode {
            let digits = string(&mut data)?;
            let (value, used) = strtoumax(&digits, 8);
            if used == 0 || used != digits.len() {
                return None;
            }
            *mode = value as u32;
        }
        for (oid, _) in ui.oid.iter_mut().zip(ui.mode).filter(|(_, mode)| *mode != 0) {
            let (raw, rest) = data.split_at_checked(algo.rawsz())?;
            *oid = ObjectId::from_raw(raw, algo);
            data = rest;
        }
    }
    Some(resolve_undo)
}

/// `resolve_undo_read()`; may be called by any thread.
pub fn resolve_undo_read(data: &[u8], algo: HashAlgo) -> Option<ResolveUndo> {
    let resolve_undo = parse(data, algo);
    if resolve_undo.is_none() {
        error!("Index records invalid resolve-undo information");
    }
    resolve_undo
}

impl IndexState {
    pub(crate) fn record_resolve_undo(&self, ce: &CacheEntry) {
        let Some(slot) = (ce.stage() as usize).checked_sub(1) else { return };
        let mut resolve_undo = self.resolve_undo.borrow_mut();
        let lost = resolve_undo.get_or_insert_default().insert(ce.name());
        let ui = lost.util.get_or_insert_with(|| ResolveUndoInfo::new(self.repo.hash_algo()));
        ui.oid[slot] = ce.oid();
        ui.mode[slot] = ce.mode();
    }

    /// `resolve_undo_clear_index()`
    pub fn resolve_undo_clear(&self) {
        if self.resolve_undo.take().is_some() {
            self.mark_changed(RESOLVE_UNDO_CHANGED);
        }
    }

    /// `unmerge_index_entry()`: puts the stages of a path back.
    pub fn unmerge_entry(&self, path: &[u8], ru: &ResolveUndoInfo, ce_flags: u32) -> bool {
        match self.name_pos(path) {
            // merged - remove it to replace it with unmerged entries
            Ok(pos) => _ = self.remove_entry_at(pos),
            // yes, it is already unmerged
            Err(pos) if self.get(pos).is_some_and(|ce| ce.name() == path) => return true,
            // resolved to removal
            Err(_) => {}
        }
        for (stage, (mode, oid)) in (1..).zip(ru.mode.iter().zip(&ru.oid)) {
            if *mode == 0 {
                continue;
            }
            // Upstream crashes if the path is invalid.
            let added = self.make_entry(*mode, oid, path, stage, 0).is_some_and(|ce| {
                ce.set_flags(ce_flags);
                self.add_entry(ce, ADD_CACHE_OK_TO_ADD)
            });
            if !added {
                error!("cannot unmerge '{}'", b(path));
                return false;
            }
        }
        true
    }

    /// `unmerge_index()`
    pub fn unmerge(&self, pathspec: &Pathspec, ce_flags: u32) {
        if self.resolve_undo.borrow().is_none() {
            return;
        }
        // TODO: audit for interaction with sparse-index.
        self.ensure_full_index();
        let mut list = self.resolve_undo.take().unwrap_or_default();
        list.for_each(|item| {
            if item.util.is_some() && match_pathspec(Some(self), pathspec, &item.string, 0, None, false) != 0 {
                if let Some(ru) = item.util.take() {
                    self.unmerge_entry(&item.string, &ru, ce_flags);
                }
            }
            0
        });
        *self.resolve_undo.borrow_mut() = Some(list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_corruption() {
        let a = HashAlgo::Sha1;
        let mut data = b"dir/file\x00100644\x000\x00100755\0".to_vec();
        data.extend([[1; 20], [3; 20]].concat());
        let list = resolve_undo_read(&data, a).expect("valid");
        let ui = list.lookup(b"dir/file").and_then(|item| item.util.as_ref()).expect("recorded");
        assert_eq!(ui.mode, [0o100644, 0, 0o100755]);
        assert_eq!((ui.oid[1], ui.oid[2].raw()), (a.null_oid(), &[3; 20][..]));
        let mut sb = Vec::new();
        resolve_undo_write(&mut sb, &list);
        assert_eq!(sb, data);
        for len in 1..data.len() {
            assert!(resolve_undo_read(&data[..len], a).is_none(), "{len}");
        }
        assert!(resolve_undo_read(b"file\x0010064x\x000\x000\0rest", a).is_none());
    }
}
