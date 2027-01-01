use crate::History;
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::{DIRECTORY, Item};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ops::Range;

// A node number identifies the entire prefix, not just its last component.
struct Edge {
    parent: usize,
    name: Range<usize>,
    child: usize,
}

#[derive(Default)]
pub(super) enum Trie<H: HashKind> {
    #[default]
    Empty,
    Literal {
        path: Vec<u8>,
        items: HashMap<(Id<H>, usize), Option<Item<H>>>,
    },
    Shared(Shared<H>),
}

#[derive(Default)]
pub(super) struct Shared<H: HashKind> {
    names: Vec<u8>,
    edges: Vec<Edge>,
    routes: Vec<Range<usize>>,
    nodes: Vec<usize>,
    expanded: HashSet<(Id<H>, usize)>,
    items: HashMap<(Id<H>, usize), Item<H>>,
}

#[cfg(test)]
mod tests;

fn validate(name: &[u8]) -> Result<()> {
    if matches!(name, b"" | b"." | b"..") || name.contains(&0) {
        return Err(Error::invalid("expected a literal repository path"));
    }
    Ok(())
}

impl<H: HashKind> Trie<H> {
    pub(super) fn compile(paths: &[Vec<u8>]) -> Result<Self> {
        if let [path] = paths
            && !path.is_empty()
        {
            for name in path.split(|&c| c == b'/') {
                validate(name)?;
            }
            return Ok(Self::Literal { path: path.clone(), items: HashMap::new() });
        }
        let mut trie = Shared::default();
        // Borrow component bytes from the pathspecs while interning. Only the
        // compact table of distinct names survives into the walk.
        let mut known = HashMap::new();
        for path in paths {
            let start = trie.nodes.len();
            if path.is_empty() {
                trie.routes.push(start..start);
                continue;
            }
            let mut parent = 0;
            for name in path.split(|&c| c == b'/') {
                validate(name)?;
                let child = *known.entry((parent, name)).or_insert_with(|| {
                    let pos = trie.names.len();
                    trie.names.extend_from_slice(name);
                    let child = trie.edges.len().saturating_add(1);
                    trie.edges.push(Edge { parent, name: pos..trie.names.len(), child });
                    child
                });
                trie.nodes.push(child);
                parent = child;
            }
            trie.routes.push(start..trie.nodes.len());
        }
        trie.edges.sort_unstable_by_key(|e| (e.parent, trie.names.get(e.name.clone())));
        Ok(Self::Shared(trie))
    }

    pub(super) fn set_literal(&mut self, path: &[u8]) {
        if !matches!(self, Self::Literal { path: known, .. } if known == path) {
            *self = Self::Literal { path: path.to_vec(), items: HashMap::new() };
        }
    }

    pub(super) fn item(
        &mut self,
        history: &mut History<'_, H>,
        mut tree: Id<H>,
        path: usize,
    ) -> Result<Option<Item<H>>> {
        let (literal, items) = match self {
            Self::Shared(trie) => return trie.item(history, tree, path),
            Self::Literal { path: literal, items } if path == 0 => (literal, items),
            _ => return Err(Error::invalid("missing path route")),
        };
        // A single route has one wanted name per depth. Cache absence in the
        // same slot as a hit, but only after validating the entire tree.
        let mut start = 0;
        for end in memchr::memchr_iter(b'/', literal).chain(std::iter::once(literal.len())) {
            let found = match items.entry((tree, start)) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let name = literal.get(start..end).ok_or_else(|| Error::invalid("missing path route"))?;
                    *entry.insert(history.tree_member(tree, name)?)
                }
            };
            if end == literal.len() {
                return Ok(found);
            }
            let Some(item) = found.filter(|item| item.mode == DIRECTORY) else { return Ok(None) };
            tree = item.id;
            start = end + 1;
        }
        Ok(None)
    }
}

impl<H: HashKind> Shared<H> {
    fn item(&mut self, history: &mut History<'_, H>, mut tree: Id<H>, path: usize) -> Result<Option<Item<H>>> {
        let route = self
            .routes
            .get(path)
            .and_then(|r| self.nodes.get(r.clone()))
            .ok_or_else(|| Error::invalid("missing path route"))?;
        let mut parent = 0;
        for &node in route {
            if !self.expanded.contains(&(tree, parent)) {
                let start = self.edges.partition_point(|edge| edge.parent < parent);
                let end = self.edges.partition_point(|edge| edge.parent <= parent);
                let edges = &self.edges[start..end];
                let name = |edge: &Edge| self.names.get(edge.name.clone());
                let last = edges
                    .iter()
                    .filter_map(name)
                    .max_by(|a, b| fori_diff::base_name_compare(a, DIRECTORY, b, DIRECTORY));
                history.tree_members(tree, last, |item| {
                    if let Ok(i) = edges.binary_search_by(|edge| name(edge).cmp(&Some(item.name))) {
                        self.items.insert((tree, edges[i].child), item.item);
                    }
                    Ok(())
                })?;
                self.expanded.insert((tree, parent));
            }
            let Some(&item) = self.items.get(&(tree, node)) else { return Ok(None) };
            if route.last() == Some(&node) {
                return Ok(Some(item));
            }
            if item.mode != DIRECTORY {
                return Ok(None);
            }
            parent = node;
            tree = item.id;
        }
        Ok(None)
    }
}
