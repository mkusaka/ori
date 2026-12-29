use super::Notes;
use crate::revision;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

pub(super) fn load<H: HashKind>(objects: &ObjectStore<H>, parent: Option<Id<H>>) -> Result<Notes<H>> {
    let (notes, other) = contents(objects, parent)?;
    if !other.entries.is_empty() || !other.children.is_empty() {
        return Err(Error::unsupported("non-note entry in notes tree"));
    }
    Ok(notes)
}

// Keep opaque subtrees by ID. Only two-digit fanout directories can mix notes and other files.
#[derive(Default)]
pub(super) struct Other<H: HashKind> {
    entries: Vec<(Vec<u8>, fori_diff::Item<H>)>,
    children: std::collections::BTreeMap<Vec<u8>, Self>,
}

pub(super) fn contents<H: HashKind>(objects: &ObjectStore<H>, parent: Option<Id<H>>) -> Result<(Notes<H>, Other<H>)> {
    let mut other = Other::default();
    let mut notes = Notes::new();
    if let Some(id) = parent {
        let tree = revision::tree(objects, id, &mut Vec::new())?;
        read(objects, tree, &mut Vec::new(), &mut notes, &mut other)?;
    }
    Ok((notes, other))
}

fn read<H: HashKind>(
    objects: &ObjectStore<H>,
    tree: Id<H>,
    path: &mut Vec<u8>,
    notes: &mut Notes<H>,
    other: &mut Other<H>,
) -> Result<()> {
    let mut raw = Vec::new();
    if objects.read(&tree, &mut raw)? != ObjectKind::Tree {
        return Err(Error::corrupt("expected notes tree"));
    }
    let prefix = path.len();
    for row in fori_diff::TreeIter::<H>::new(&raw) {
        let row = row?;
        let hex = row.name.iter().all(u8::is_ascii_hexdigit);
        let len = prefix + row.name.len();
        if hex && (len == 2 * H::LEN || row.name.len() == 2) && row.name.iter().any(u8::is_ascii_uppercase) {
            return Err(Error::unsupported("uppercase notes path"));
        }
        path.extend_from_slice(row.name);
        if hex && row.name.len() == 2 && len < 2 * H::LEN && row.item.mode == fori_diff::DIRECTORY {
            let mut child = Other::default();
            let before = notes.len();
            read(objects, row.item.id, path, notes, &mut child)?;
            if before == notes.len() || !child.entries.is_empty() || !child.children.is_empty() {
                other.children.insert(row.name.to_vec(), child);
            }
        } else if hex && len == 2 * H::LEN {
            let id = Id::from_hex(path).ok_or_else(|| Error::corrupt("invalid notes path"))?;
            if row.item.mode != 0o100644 || notes.insert(id, row.item.id).is_some() {
                return Err(Error::unsupported("nonstandard or duplicate note"));
            }
        } else if hex && row.name.len() == 2 {
            return Err(Error::unsupported("file obstructs notes fanout"));
        } else {
            other.entries.push((row.name.to_vec(), row.item));
        }
        path.truncate(prefix);
    }
    Ok(())
}

pub(super) fn write<H: HashKind>(objects: &ObjectStore<H>, notes: Notes<H>) -> Result<Id<H>> {
    write_all(objects, notes, Other::default())
}

pub(super) fn write_all<H: HashKind>(objects: &ObjectStore<H>, notes: Notes<H>, other: Other<H>) -> Result<Id<H>> {
    let rows: Vec<_> = notes.into_iter().collect();
    subtree(objects, &rows, 0, other)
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

fn subtree<H: HashKind>(
    objects: &ObjectStore<H>,
    rows: &[(Id<H>, Id<H>)],
    depth: usize,
    other: Other<H>,
) -> Result<Id<H>> {
    use std::io::Write;
    let Other { mut children, mut entries } = other;
    let offset = depth.saturating_mul(2);
    let invalid = || Error::corrupt("invalid notes fanout");
    if split(rows, depth) {
        for group in rows.chunk_by(|a, b| a.0.as_bytes().get(depth) == b.0.as_bytes().get(depth)) {
            let (first, _) = group.first().ok_or_else(invalid)?;
            let hex = first.hex();
            let name = hex.as_bytes().get(offset..offset.saturating_add(2)).ok_or_else(invalid)?;
            let id = subtree(objects, group, depth + 1, children.remove(name).unwrap_or_default())?;
            entries.push((name.to_vec(), fori_diff::Item { mode: fori_diff::DIRECTORY, id }));
        }
    } else {
        for (object, note) in rows {
            let hex = object.hex();
            let name = hex.as_bytes().get(offset..).filter(|s| !s.is_empty()).ok_or_else(invalid)?;
            entries.push((name.to_vec(), fori_diff::Item { mode: 0o100644, id: *note }));
        }
    }
    for (name, files) in children {
        let id = subtree(objects, &[], depth + 1, files)?;
        entries.push((name, fori_diff::Item { mode: fori_diff::DIRECTORY, id }));
    }
    entries.sort_by(|a, b| fori_diff::base_name_compare(&a.0, a.1.mode, &b.0, b.1.mode));
    let mut raw = Vec::new();
    for (name, item) in entries {
        write!(raw, "{:o} ", item.mode).map_err(crate::output_error)?;
        raw.extend_from_slice(&name);
        raw.push(0);
        raw.extend_from_slice(item.id.as_bytes());
    }
    objects.write(ObjectKind::Tree, &raw)
}
