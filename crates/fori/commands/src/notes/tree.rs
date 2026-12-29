use super::Notes;
use crate::revision;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

pub(super) fn load<H: HashKind>(objects: &ObjectStore<H>, parent: Option<Id<H>>) -> Result<Notes<H>> {
    let mut notes = Notes::new();
    if let Some(id) = parent {
        let tree = revision::tree(objects, id, &mut Vec::new())?;
        read(objects, tree, &mut Vec::new(), &mut notes)?;
    }
    Ok(notes)
}

fn read<H: HashKind>(objects: &ObjectStore<H>, tree: Id<H>, path: &mut Vec<u8>, notes: &mut Notes<H>) -> Result<()> {
    let mut raw = Vec::new();
    if objects.read(&tree, &mut raw)? != ObjectKind::Tree {
        return Err(Error::corrupt("expected notes tree"));
    }
    let prefix = path.len();
    for row in fori_diff::TreeIter::<H>::new(&raw) {
        let row = row?;
        if !row.name.iter().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err(Error::unsupported("non-note entry in notes tree"));
        }
        path.extend_from_slice(row.name);
        match row.item.mode {
            0o040000 if row.name.len() == 2 && path.len() < tree.hex().as_bytes().len() => {
                read(objects, row.item.id, path, notes)?;
            }
            0o100644 => {
                let id = Id::from_hex(path).ok_or_else(|| Error::unsupported("nonstandard notes path"))?;
                if notes.insert(id, row.item.id).is_some() {
                    return Err(Error::unsupported("duplicate notes paths"));
                }
            }
            _ => return Err(Error::unsupported("nonstandard notes tree")),
        }
        path.truncate(prefix);
    }
    Ok(())
}

pub(super) fn write<H: HashKind>(objects: &ObjectStore<H>, notes: Notes<H>) -> Result<Id<H>> {
    let rows: Vec<_> = notes.into_iter().collect();
    subtree(objects, &rows, 0)
}

// Git notes.c, determine_fanout: every high nibble must lead to an internal node.
fn split<H: HashKind>(rows: &[(Id<H>, Id<H>)], depth: usize) -> bool {
    if rows.len() < 32 {
        return false;
    }
    let mut seen = 0u16;
    let mut repeated = 0u16;
    for (id, _) in rows {
        let Some(byte) = id.as_bytes().get(depth) else { return false };
        let bit = 1u16 << (byte >> 4);
        repeated |= seen & bit;
        seen |= bit;
        if repeated == u16::MAX {
            return true;
        }
    }
    false
}

fn subtree<H: HashKind>(objects: &ObjectStore<H>, rows: &[(Id<H>, Id<H>)], depth: usize) -> Result<Id<H>> {
    let mut raw = Vec::new();
    let offset = depth.saturating_mul(2);
    let invalid = || Error::corrupt("invalid notes fanout");
    if split(rows, depth) {
        for group in rows.chunk_by(|a, b| a.0.as_bytes().get(depth) == b.0.as_bytes().get(depth)) {
            let (first, _) = group.first().ok_or_else(invalid)?;
            let hex = first.hex();
            let name = hex.as_bytes().get(offset..offset.saturating_add(2)).ok_or_else(invalid)?;
            let child = subtree(objects, group, depth.saturating_add(1))?;
            raw.extend_from_slice(b"40000 ");
            raw.extend_from_slice(name);
            raw.push(0);
            raw.extend_from_slice(child.as_bytes());
        }
    } else {
        for (object, note) in rows {
            let hex = object.hex();
            let name = hex.as_bytes().get(offset..).filter(|s| !s.is_empty()).ok_or_else(invalid)?;
            raw.extend_from_slice(b"100644 ");
            raw.extend_from_slice(name);
            raw.push(0);
            raw.extend_from_slice(note.as_bytes());
        }
    }
    objects.write(ObjectKind::Tree, &raw)
}
