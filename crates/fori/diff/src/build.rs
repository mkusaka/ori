use super::{DIRECTORY, Item, PublishTrees, TreeEntry, append_entry, bad};
use fori_core::{Error, HashKind, Id, Reason, Result};
use fori_index::{CacheTree, Index, Splice};
use std::io::Write;

/// Store only directories without a valid, present cached object.
pub fn trees_from_index<H: HashKind>(store: &impl PublishTrees<H>, index: &Index<H>) -> Result<Id<H>> {
    build_root(store, &index.splice(&[], &Default::default())?, None)
}
/// The second result is the TREE payload for the index writer.
pub fn trees_with_cache<H: HashKind>(store: &impl PublishTrees<H>, index: &Index<H>) -> Result<(Id<H>, Vec<u8>)> {
    trees_for_splice(store, &index.splice(&[], &Default::default())?)
}
/// Build the candidate's root and TREE payload before writing the index.
pub fn trees_for_splice<H: HashKind>(store: &impl PublishTrees<H>, plan: &Splice<'_, H>) -> Result<(Id<H>, Vec<u8>)> {
    let mut payload = Vec::new();
    let id = build_root(store, plan, Some(&mut payload))?;
    Ok((id, payload))
}
struct State<'a, H: HashKind> {
    plan: &'a Splice<'a, H>,
    pos: usize,
    path: Vec<u8>,
    pool: Vec<Vec<u8>>,
    leaves: Vec<Id<H>>,
}
struct Built<H: HashKind> {
    id: Id<H>,
    valid: bool,
    empty: bool,
}
fn build_root<H: HashKind>(
    store: &impl PublishTrees<H>,
    plan: &Splice<'_, H>,
    payload: Option<&mut Vec<u8>>,
) -> Result<Id<H>> {
    let cache = plan.cache_tree()?;
    let mut state = State { plan, pos: 0, path: Vec::new(), pool: Vec::new(), leaves: Vec::new() };
    let tree = state.build(store, cache.as_ref(), 0, payload)?;
    if state.pos != plan.len() {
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

impl<H: HashKind> State<'_, H> {
    fn verify(&mut self, store: &impl PublishTrees<H>) -> Result<()> {
        if !self.leaves.is_empty() {
            store.verify(&self.leaves)?;
            self.leaves.clear();
        }
        Ok(())
    }
    fn reuse(&mut self, store: &impl PublishTrees<H>, cache: &CacheTree<'_, H>) -> Result<Option<Built<H>>> {
        let Some((n, id)) = cache.valid else { return Ok(None) };
        if !self.path.is_empty() && !self.plan.covers(self.pos, n, &self.path)? {
            return Ok(None);
        }
        match store.verify(&[id]) {
            Ok(()) => {
                self.pos = self.pos.checked_add(n).ok_or_else(bad)?;
                Ok(Some(Built { id, valid: true, empty: n == 0 }))
            }
            // Missing cache entries can be reconstructed from the index.
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn build(
        &mut self,
        store: &impl PublishTrees<H>,
        cache: Option<&CacheTree<'_, H>>,
        depth: usize,
        payload: Option<&mut Vec<u8>>,
    ) -> Result<Built<H>> {
        if depth >= 128 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
        }
        let first = self.pos;
        if let Some(c) = cache
            && let Some(tree) = self.reuse(store, c)?
        {
            if let Some(payload) = payload {
                c.encode(payload)?;
            }
            return Ok(tree);
        }
        let mut out = self.pool.pop().unwrap_or_default();
        out.clear();
        let mut children = Vec::new();
        let mut valid = true;
        let base = self.path.len();
        while self.pos < self.plan.len() {
            let pos = self.pos;
            let e = self.plan.entry(pos)?;
            let Some(rest) = e.path.strip_prefix(self.path.as_slice()) else {
                break;
            };
            self.pos += 1;
            if e.stage != 0 {
                return Err(Error::invalid("unmerged index"));
            }
            if let Some(end) = memchr::memchr(b'/', rest) {
                let name = rest.get(..end).ok_or_else(bad)?;
                if !super::valid(name) {
                    return Err(bad());
                }
                let mut child_payload = payload.as_ref().map(|_| Vec::new());
                let child = if e.mode == DIRECTORY && rest.len() == end + 1 && e.flags.skip_worktree {
                    self.leaves.push(e.id);
                    if let Some(bytes) = &mut child_payload {
                        record(bytes, name, Some((1, e.id)), Vec::new())?;
                    }
                    Built { id: e.id, valid: true, empty: false }
                } else {
                    self.path.extend_from_slice(name);
                    self.path.push(b'/');
                    self.pos = pos;
                    let result =
                        self.build(store, cache.and_then(|c| c.child(name)), depth + 1, child_payload.as_mut())?;
                    if self.pos <= pos {
                        return Err(bad());
                    }
                    self.path.truncate(base);
                    result
                };
                if let Some(bytes) = child_payload {
                    children.push(bytes);
                }
                valid &= child.valid;
                if child.valid || !child.empty {
                    append_entry(&mut out, TreeEntry { name, item: Item { mode: DIRECTORY, id: child.id } })?;
                }
            } else if e.flags.intent_to_add {
                valid = false;
            } else {
                if e.mode != 0o160000 {
                    self.leaves.push(e.id);
                }
                append_entry(&mut out, TreeEntry { name: rest, item: Item { mode: e.mode, id: e.id } })?;
            }
            if self.leaves.len() >= 4096 {
                self.verify(store)?;
            }
        }
        self.verify(store)?;
        let id = store.store(&out)?;
        if let Some(payload) = payload {
            let path = self.path.strip_suffix(b"/").unwrap_or(&self.path);
            let name = path.rsplit(|&c| c == b'/').next().unwrap_or_default();
            record(payload, name, valid.then_some((self.pos - first, id)), children)?;
        }
        let empty = out.is_empty();
        self.pool.push(out);
        Ok(Built { id, valid, empty })
    }
}
