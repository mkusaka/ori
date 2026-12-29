//! Keep only the bypass edges needed to connect a path-limited export.
use super::{Sources, invalid};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{History, Options, Order};
use std::collections::{HashMap, HashSet};

#[derive(Default, PartialEq)]
pub(super) enum Tags {
    #[default]
    Abort,
    Drop,
    Rewrite,
}

pub(super) fn includes(paths: &[Vec<u8>], path: &[u8]) -> bool {
    paths.is_empty()
        || paths.iter().any(|p| path == p || path.strip_prefix(p.as_slice()).is_some_and(|tail| tail.starts_with(b"/")))
}

#[derive(Default)]
pub(super) struct Bypass<H: HashKind>(HashMap<Id<H>, Option<Id<H>>>);
impl<H: HashKind> Bypass<H> {
    pub(super) fn target(&self, id: Id<H>) -> Option<Id<H>> {
        self.0.get(&id).copied().unwrap_or(Some(id))
    }

    pub(super) fn prune(
        &mut self,
        history: &mut History<'_, H>,
        sources: &Sources<H>,
        paths: &[Vec<u8>],
        commits: &mut Vec<Id<H>>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let opts = Options { order: Order::Topo, paths: paths.to_vec(), ..Default::default() };
        let visible = history.excluding(&sources.tips, &sources.excluded, opts)?.collect::<Result<HashSet<_>>>()?;
        // Reverse topological order makes every hidden parent's replacement
        // available before its child. Never guess between distinct merge sides.
        let mut parents = Vec::new();
        for &id in commits.iter().rev() {
            if visible.contains(&id) {
                continue;
            }
            let pos = history.position(id)?;
            let mut target = None;
            parents.clear();
            parents.extend_from_slice(history.get(pos)?.parents);
            for &parent in &parents {
                let next = self.target(history.id(parent)?);
                if target.is_some_and(|prior| prior != next) {
                    return Err(Error::unsupported("fast-export path simplification at merge"));
                }
                target = Some(next);
            }
            self.0.insert(id, target.flatten());
        }
        commits.retain(|id| visible.contains(id));
        if commits.len() != visible.len() {
            return Err(invalid());
        }
        Ok(())
    }
}
