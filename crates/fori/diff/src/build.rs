use super::{DIRECTORY, Item, TreeEntry, Trees, append_entry, bad};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{CacheTree, Cursor, Index};

/// Store only directories without a valid cached object. No index is published here.
pub fn trees_from_index<H: HashKind>(store: &impl Trees<H>, index: &Index<H>) -> Result<Id<H>> {
    if index.extension(b"link").is_some() {
        return Err(Error::unsupported("building trees requires shared index"));
    }
    let cache = index.cache_tree()?;
    let mut cursor = index.cursor();
    let id = build(store, &mut cursor, cache.as_ref(), &mut Vec::new(), &mut Vec::new(), 0)?;
    if cursor.position() != index.len() {
        return Err(bad());
    }
    Ok(id)
}
fn build<H: HashKind>(
    store: &impl Trees<H>,
    cursor: &mut Cursor<'_, H>,
    cache: Option<&CacheTree<'_, H>>,
    path: &mut Vec<u8>,
    pool: &mut Vec<Vec<u8>>,
    depth: usize,
) -> Result<Id<H>> {
    if depth >= 128 {
        return Err(Error::unsupported("tree nesting exceeds 128 levels"));
    }
    if let Some((n, id)) = cache.and_then(|c| c.valid)
        && (n > 0 || depth == 0)
    {
        cursor.seek(cursor.position().checked_add(n).ok_or_else(bad)?)?;
        return Ok(id);
    }
    let mut out = pool.pop().unwrap_or_default();
    out.clear();
    let base = path.len();
    loop {
        let pos = cursor.position();
        let Some(e) = cursor.advance()? else { break };
        let Some(rest) = e.path.strip_prefix(path.as_slice()) else {
            cursor.seek(pos)?;
            break;
        };
        if e.stage != 0 {
            return Err(Error::invalid("unmerged index"));
        }
        if e.flags.intent_to_add {
            continue;
        }
        if let Some(end) = memchr::memchr(b'/', rest) {
            let name = rest.get(..end).ok_or_else(bad)?;
            if !super::valid(name) {
                return Err(bad());
            }
            if e.mode == DIRECTORY && rest.len() == end + 1 && e.flags.skip_worktree {
                append_entry(&mut out, TreeEntry { name, item: Item { mode: DIRECTORY, id: e.id } })?;
                continue;
            }
            let child = cache.and_then(|c| c.child(name));
            path.extend_from_slice(name);
            path.push(b'/');
            cursor.seek(pos)?;
            let id = build(store, cursor, child, path, pool, depth + 1)?;
            if cursor.position() <= pos {
                return Err(bad());
            }
            path.pop();
            let name = path.get(base..).ok_or_else(bad)?;
            append_entry(&mut out, TreeEntry { name, item: Item { mode: DIRECTORY, id } })?;
            path.truncate(base);
        } else {
            append_entry(&mut out, TreeEntry { name: rest, item: Item { mode: e.mode, id: e.id } })?;
        }
    }
    let id = store.write_tree(&out)?;
    pool.push(out);
    Ok(id)
}
