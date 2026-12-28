use crate::History;
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::{DIRECTORY, Item};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

// A node number identifies the entire prefix, not just its last component.
struct Edge {
    parent: usize,
    name: Range<usize>,
    child: usize,
}

#[derive(Default)]
pub(super) struct Trie<H: HashKind> {
    names: Vec<u8>,
    edges: Vec<Edge>,
    routes: Vec<Range<usize>>,
    nodes: Vec<usize>,
    expanded: HashSet<(Id<H>, usize)>,
    items: HashMap<(Id<H>, usize), Item<H>>,
}

impl<H: HashKind> Trie<H> {
    pub(super) fn compile(paths: &[Vec<u8>]) -> Result<Self> {
        let mut trie = Self::default();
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
                if matches!(name, b"" | b"." | b"..") || name.contains(&0) {
                    return Err(Error::invalid("expected a literal repository path"));
                }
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
        Ok(trie)
    }

    pub(super) fn item(
        &mut self,
        history: &mut History<'_, H>,
        mut tree: Id<H>,
        path: usize,
    ) -> Result<Option<Item<H>>> {
        let route = self
            .routes
            .get(path)
            .and_then(|r| self.nodes.get(r.clone()))
            .ok_or_else(|| Error::invalid("missing path route"))?;
        let mut parent = 0;
        for &node in route {
            if !self.expanded.contains(&(tree, parent)) {
                for item in history.tree_entries(tree)? {
                    let item = item?;
                    if let Ok(i) = self.edges.binary_search_by(|e| {
                        (e.parent, self.names.get(e.name.clone())).cmp(&(parent, Some(item.name)))
                    }) && let Some(edge) = self.edges.get(i)
                    {
                        self.items.insert((tree, edge.child), item.item);
                    }
                }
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
