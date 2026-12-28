use super::{DIRECTORY, Item, TreeEntry, Trees, append_entry, bad};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{CacheTree, Cursor, Index};
use std::io::Write;

/// Store only directories without a valid cached object. No index is published here.
pub fn trees_from_index<H: HashKind>(store: &impl Trees<H>, index: &Index<H>) -> Result<Id<H>> {
    snapshot::<H, false>(store, index, None)
}
/// The second result is the payload for `Index::with_cache_tree`.
pub fn trees_with_cache<H: HashKind>(store: &impl Trees<H>, index: &Index<H>) -> Result<(Id<H>, Vec<u8>)> {
    let mut payload = Vec::new();
    let id = build_root::<H, false>(store, index, None, Some(&mut payload))?;
    Ok((id, payload))
}
pub(super) fn snapshot<H: HashKind, const INTENT: bool>(
    store: &impl Trees<H>,
    index: &Index<H>,
    conflicts: Option<&mut Vec<u8>>,
) -> Result<Id<H>> {
    build_root::<H, INTENT>(store, index, conflicts, None)
}
struct State<'a> {
    path: Vec<u8>,
    pool: Vec<Vec<u8>>,
    conflicts: Option<&'a mut Vec<u8>>,
}
struct Built<H: HashKind> {
    id: Id<H>,
    valid: bool,
    empty: bool,
}
fn build_root<H: HashKind, const INTENT: bool>(
    store: &impl Trees<H>,
    index: &Index<H>,
    conflicts: Option<&mut Vec<u8>>,
    payload: Option<&mut Vec<u8>>,
) -> Result<Id<H>> {
    if index.extension(b"link").is_some() {
        return Err(Error::unsupported("building trees requires shared index"));
    }
    let cache = index.cache_tree()?;
    let mut cursor = index.cursor();
    let mut state = State { path: Vec::new(), pool: Vec::new(), conflicts };
    let tree = build::<H, INTENT>(store, &mut cursor, cache.as_ref(), &mut state, 0, payload)?;
    if cursor.position() != index.len() {
        return Err(bad());
    }
    Ok(tree.id)
}
fn name_key(record: &[u8]) -> (usize, &[u8]) {
    let name = record.split(|&b| b == 0).next().unwrap_or_default();
    (name.len(), name)
}
fn record<H: HashKind>(
    payload: &mut Vec<u8>,
    name: &[u8],
    valid: Option<(usize, Id<H>)>,
    mut children: Vec<Vec<u8>>,
) -> Result<()> {
    payload.extend_from_slice(name);
    payload.push(0);
    let count = valid.map_or(-1, |(n, _)| n as i64);
    writeln!(payload, "{count} {}", children.len()).map_err(|_| bad())?;
    if let Some((_, id)) = valid {
        payload.extend_from_slice(id.as_bytes());
    }
    // Unlike a tree object, TREE lists its children by length first.
    children.sort_unstable_by(|a, b| name_key(a).cmp(&name_key(b)));
    for bytes in children {
        payload.extend_from_slice(&bytes);
    }
    Ok(())
}
fn build<H: HashKind, const INTENT: bool>(
    store: &impl Trees<H>,
    cursor: &mut Cursor<'_, H>,
    cache: Option<&CacheTree<'_, H>>,
    state: &mut State<'_>,
    depth: usize,
    payload: Option<&mut Vec<u8>>,
) -> Result<Built<H>> {
    if depth >= 128 {
        return Err(Error::unsupported("tree nesting exceeds 128 levels"));
    }
    let first = cursor.position();
    if let Some(c) = cache
        && let Some((n, id)) = c.valid
        && (n > 0 || depth == 0)
        && (state.conflicts.is_some() || store.contains(id)?)
    {
        cursor.seek(first.checked_add(n).ok_or_else(bad)?)?;
        if let Some(payload) = payload {
            c.encode(payload)?;
        }
        return Ok(Built { id, valid: true, empty: n == 0 });
    }
    let mut out = state.pool.pop().unwrap_or_default();
    out.clear();
    let mut children = Vec::new();
    let mut valid = true;
    let base = state.path.len();
    loop {
        let pos = cursor.position();
        let Some(e) = cursor.advance()? else { break };
        let Some(rest) = e.path.strip_prefix(state.path.as_slice()) else {
            cursor.seek(pos)?;
            break;
        };
        if e.stage != 0 {
            let paths = state.conflicts.as_mut().ok_or_else(|| Error::invalid("unmerged index"))?;
            paths.extend_from_slice(e.path);
            paths.push(0);
            continue;
        }
        if let Some(end) = memchr::memchr(b'/', rest) {
            let name = rest.get(..end).ok_or_else(bad)?;
            if !super::valid(name) {
                return Err(bad());
            }
            let mut child_payload = payload.as_ref().map(|_| Vec::new());
            let child = if e.mode == DIRECTORY && rest.len() == end + 1 && e.flags.skip_worktree {
                if state.conflicts.is_none() && !store.contains(e.id)? {
                    return Err(e.id.missing());
                }
                if let Some(bytes) = &mut child_payload {
                    record(bytes, name, Some((1, e.id)), Vec::new())?;
                }
                state.path.extend_from_slice(name);
                Built { id: e.id, valid: true, empty: false }
            } else {
                let child = cache.and_then(|c| c.child(name));
                state.path.extend_from_slice(name);
                state.path.push(b'/');
                cursor.seek(pos)?;
                let result = build::<H, INTENT>(store, cursor, child, state, depth + 1, child_payload.as_mut())?;
                if cursor.position() <= pos {
                    return Err(bad());
                }
                state.path.pop();
                result
            };
            if let Some(bytes) = child_payload {
                children.push(bytes);
            }
            valid &= child.valid;
            if child.valid || !child.empty {
                let name = state.path.get(base..).ok_or_else(bad)?;
                append_entry(&mut out, TreeEntry { name, item: Item { mode: DIRECTORY, id: child.id } })?;
            }
            state.path.truncate(base);
        } else if e.flags.intent_to_add && !INTENT {
            valid = false;
        } else {
            if state.conflicts.is_none() && e.mode != 0o160000 && !store.contains(e.id)? {
                return Err(e.id.missing());
            }
            append_entry(&mut out, TreeEntry { name: rest, item: Item { mode: e.mode, id: e.id } })?;
        }
    }
    let id = store.write_tree(&out)?;
    if let Some(payload) = payload {
        let path = state.path.strip_suffix(b"/").unwrap_or(&state.path);
        let name = path.rsplit(|&c| c == b'/').next().unwrap_or_default();
        record(payload, name, valid.then_some((cursor.position() - first, id)), children)?;
    }
    let empty = out.is_empty();
    state.pool.push(out);
    Ok(Built { id, valid, empty })
}
