//! The commit walk behind log and rev-list: selection, history
//! simplification (rev-list-options "History Simplification") and ordering
//! ("Commit Ordering").

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::object::typed::Commit;
use crate::repo::Repository;
use crate::revision::{reachable_commit_ids, read_commit};
use crate::tree_diff::tree_entry_oid;
use crate::{ObjectId, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    /// Reverse chronological pop order of the walk itself.
    #[default]
    Walk,
    CommitDate,
    AuthorDate,
    Topo,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Simplification {
    /// Follow only one TREESAME parent of a merge.
    #[default]
    Default,
    FullHistory,
    /// `--full-history` with parent rewriting, then needless merges removed.
    SimplifyMerges,
}

#[derive(Default)]
pub struct WalkSpec {
    /// Positive starting points in command-line order.
    pub tips: Vec<ObjectId>,
    /// Negative starting points; TREESAME to one of them still counts.
    pub bottoms: HashSet<ObjectId>,
    /// Every commit reachable from the bottoms.
    pub uninteresting: HashSet<ObjectId>,
    /// `--ancestry-path`: explicit anchors, or the bottoms when empty.
    pub ancestry_path: Option<Vec<ObjectId>>,
    /// Literal paths that decide TREESAME; empty disables pruning.
    pub paths: Vec<Vec<u8>>,
    pub simplification: Simplification,
    pub sparse: bool,
    pub show_pulls: bool,
    pub first_parent: bool,
    pub rewrite_parents: bool,
    /// Show the tips themselves without walking to their parents.
    pub no_walk: bool,
    pub order: Order,
}

pub struct WalkedCommit {
    pub oid: ObjectId,
    pub commit: Commit,
    /// Parents to display: rewritten when parent rewriting is active.
    pub parents: Vec<ObjectId>,
}

struct Node {
    /// Parents the walk followed, each with whether the commit is TREESAME to it.
    parents: Vec<(ObjectId, bool)>,
    /// For a root: whether the paths are absent, i.e. TREESAME to the empty tree.
    root_treesame: bool,
    /// Not TREESAME to the first parent but TREESAME to a later one.
    pulled: bool,
    shown: bool,
}

struct Walker<'a> {
    repo: &'a Repository,
    spec: &'a WalkSpec,
    commits: HashMap<ObjectId, Commit>,
    path_entries: HashMap<ObjectId, Vec<Option<(u32, ObjectId)>>>,
    uninteresting: HashSet<ObjectId>,
}

pub fn walk(repo: &Repository, spec: &WalkSpec) -> Result<Vec<WalkedCommit>> {
    let mut walker = Walker {
        repo,
        spec,
        commits: HashMap::new(),
        path_entries: HashMap::new(),
        uninteresting: spec.uninteresting.clone(),
    };
    let pruning = !spec.paths.is_empty();
    let simplification =
        if spec.ancestry_path.is_some() && spec.simplification == Simplification::Default {
            Simplification::FullHistory
        } else {
            spec.simplification
        };
    let (mut nodes, mut list) = walker.traverse(pruning, simplification)?;
    if let Some(anchors) = &spec.ancestry_path {
        let anchors = if anchors.is_empty() {
            spec.bottoms.iter().copied().collect()
        } else {
            anchors.clone()
        };
        let off_path = if anchors.is_empty() {
            HashSet::new()
        } else {
            off_ancestry_path(&nodes, &list, &anchors)
        };
        list.retain(|oid| !off_path.contains(oid));
        for oid in off_path {
            nodes.remove(&oid);
            walker.uninteresting.insert(oid);
        }
    }

    let rewrite =
        pruning && (spec.rewrite_parents || simplification == Simplification::SimplifyMerges);
    for node in nodes.values_mut() {
        node.shown = !pruning || {
            let relevant = walker.relevant(&node.parents);
            let treesame = if node.parents.is_empty() {
                node.root_treesame
            } else {
                relevant.iter().all(|(_, treesame)| *treesame)
            };
            let kept_merge =
                rewrite && simplification != Simplification::Default && relevant.len() >= 2;
            spec.sparse || !treesame || node.pulled || kept_merge
        };
    }

    let mut display = HashMap::<ObjectId, Vec<(ObjectId, bool)>>::new();
    if rewrite {
        for (oid, node) in &nodes {
            if node.shown {
                display.insert(*oid, walker.rewritten_parents(&nodes, node));
            }
        }
    }
    if rewrite && simplification == Simplification::SimplifyMerges {
        walker.simplify_merges(&mut nodes, &list, &mut display)?;
    }

    let ordered = match spec.order {
        Order::Walk => list,
        order => sort(&walker, &nodes, &list, order),
    };
    let mut output = Vec::new();
    for oid in ordered {
        if !nodes[&oid].shown {
            continue;
        }
        let commit = walker.commits.remove(&oid).expect("walked commit was read");
        let parents = match display.get(&oid) {
            Some(parents) => parents.iter().map(|(parent, _)| *parent).collect(),
            None => commit.parents.clone(),
        };
        output.push(WalkedCommit {
            oid,
            commit,
            parents,
        });
    }
    Ok(output)
}

impl Walker<'_> {
    fn commit(&mut self, oid: ObjectId) -> Result<&Commit> {
        if !self.commits.contains_key(&oid) {
            let commit = read_commit(self.repo, oid)?;
            self.commits.insert(oid, commit);
        }
        Ok(&self.commits[&oid])
    }

    fn entries(&mut self, tree: ObjectId) -> Result<Vec<Option<(u32, ObjectId)>>> {
        if let Some(entries) = self.path_entries.get(&tree) {
            return Ok(entries.clone());
        }
        let mut entries = Vec::with_capacity(self.spec.paths.len());
        for path in &self.spec.paths {
            entries.push(if path.is_empty() {
                Some((0o040000, tree))
            } else {
                tree_entry_oid(self.repo, tree, path)?.map(|(_, mode, oid)| (mode, oid))
            });
        }
        self.path_entries.insert(tree, entries.clone());
        Ok(entries)
    }

    fn date(&mut self, oid: ObjectId) -> Result<i64> {
        Ok(self.commit(oid)?.committer.date.timestamp)
    }

    /// A parent counts toward TREESAME unless it is uninteresting without
    /// being a bottom; when none count, all do.
    fn relevant(&self, parents: &[(ObjectId, bool)]) -> Vec<(ObjectId, bool)> {
        let relevant = parents
            .iter()
            .filter(|(parent, _)| {
                !self.uninteresting.contains(parent) || self.spec.bottoms.contains(parent)
            })
            .copied()
            .collect::<Vec<_>>();
        if relevant.is_empty() {
            parents.to_vec()
        } else {
            relevant
        }
    }

    /// Date-priority walk from the tips that follows only the parents the
    /// simplification keeps. Returns the nodes and their pop order.
    fn traverse(
        &mut self,
        pruning: bool,
        simplification: Simplification,
    ) -> Result<(HashMap<ObjectId, Node>, Vec<ObjectId>)> {
        let mut queue = BinaryHeap::new();
        let mut sequence = 0_u64;
        let mut seen = HashSet::new();
        for tip in &self.spec.tips {
            if !self.uninteresting.contains(tip) && seen.insert(*tip) {
                queue.push((self.date(*tip)?, Reverse(sequence), *tip));
                sequence += 1;
            }
        }
        let mut nodes = HashMap::new();
        let mut list = Vec::new();
        while let Some((_, _, oid)) = queue.pop() {
            let commit = self.commit(oid)?;
            let tree = commit.tree;
            let mut parents = commit.parents.clone();
            if self.spec.first_parent {
                parents.truncate(1);
            }
            let mut parents = parents
                .into_iter()
                .map(|parent| (parent, false))
                .collect::<Vec<_>>();
            let mut root_treesame = false;
            let mut pulled = false;
            if pruning {
                let own = self.entries(tree)?;
                root_treesame = own.iter().all(Option::is_none);
                for (parent, treesame) in &mut parents {
                    let parent_tree = self.commit(*parent)?.tree;
                    *treesame = self.entries(parent_tree)? == own;
                }
                pulled = self.spec.show_pulls
                    && parents.len() > 1
                    && !parents[0].1
                    && parents[1..].iter().any(|(_, treesame)| *treesame);
                if simplification == Simplification::Default
                    && let Some(kept) = self
                        .relevant(&parents)
                        .into_iter()
                        .find(|(_, treesame)| *treesame)
                {
                    parents = vec![kept];
                }
            }
            for (parent, _) in parents.iter().filter(|_| !self.spec.no_walk) {
                if !self.uninteresting.contains(parent) && seen.insert(*parent) {
                    queue.push((self.date(*parent)?, Reverse(sequence), *parent));
                    sequence += 1;
                }
            }
            nodes.insert(
                oid,
                Node {
                    parents,
                    root_treesame,
                    pulled,
                    shown: false,
                },
            );
            list.push(oid);
        }
        Ok((nodes, list))
    }

    /// Replace each parent with its nearest shown ancestor along the walked
    /// edges, dropping parents that lead only to pruned roots.
    fn rewritten_parents(
        &self,
        nodes: &HashMap<ObjectId, Node>,
        node: &Node,
    ) -> Vec<(ObjectId, bool)> {
        let mut rewritten = Vec::<(ObjectId, bool)>::new();
        for (parent, treesame) in &node.parents {
            let mut current = *parent;
            let found = loop {
                let Some(next) = nodes.get(&current) else {
                    break Some(current);
                };
                if next.shown {
                    break Some(current);
                }
                match self.relevant(&next.parents).first() {
                    Some((grandparent, _)) => current = *grandparent,
                    None => break None,
                }
            };
            if let Some(found) = found {
                add_parent(&mut rewritten, found, *treesame);
            }
        }
        rewritten
    }

    /// `--simplify-merges`: replace each commit by its simplification,
    /// children after parents.
    fn simplify_merges(
        &mut self,
        nodes: &mut HashMap<ObjectId, Node>,
        list: &[ObjectId],
        display: &mut HashMap<ObjectId, Vec<(ObjectId, bool)>>,
    ) -> Result<()> {
        let mut replacement = HashMap::<ObjectId, ObjectId>::new();
        let mut ancestors = HashMap::<ObjectId, HashSet<ObjectId>>::new();
        for oid in parents_first(display, list) {
            let mut parents = Vec::new();
            for (parent, treesame) in &display[&oid] {
                let parent = replacement.get(parent).copied().unwrap_or(*parent);
                add_parent(&mut parents, parent, *treesame);
            }
            let mut redundant = vec![false; parents.len()];
            for (index, (parent, _)) in parents.iter().enumerate() {
                for (other, _) in &parents {
                    if other != parent {
                        // ponytail: full reachability per merge parent; use
                        // generation numbers if --simplify-merges gets slow.
                        if !ancestors.contains_key(other) {
                            let reachable = reachable_commit_ids(self.repo, &[*other], false)?;
                            ancestors.insert(*other, reachable.into_iter().collect());
                        }
                        if ancestors[other].contains(parent) {
                            redundant[index] = true;
                        }
                    }
                }
            }
            if parents
                .iter()
                .zip(&redundant)
                .all(|((_, treesame), dropped)| !treesame || *dropped)
                && let Some(index) = parents.iter().position(|(_, treesame)| *treesame)
            {
                redundant[index] = false;
            }
            let parents = parents
                .into_iter()
                .zip(redundant)
                .filter_map(|(parent, dropped)| (!dropped).then_some(parent))
                .collect::<Vec<_>>();
            let node = nodes.get_mut(&oid).expect("shown commit was walked");
            match parents.as_slice() {
                [(parent, true)] if !node.pulled => {
                    replacement.insert(oid, *parent);
                    node.shown = false;
                }
                _ => {
                    display.insert(oid, parents);
                }
            }
        }
        Ok(())
    }
}

fn add_parent(parents: &mut Vec<(ObjectId, bool)>, parent: ObjectId, treesame: bool) {
    match parents.iter_mut().find(|(existing, _)| *existing == parent) {
        Some((_, existing)) => *existing |= treesame,
        None => parents.push((parent, treesame)),
    }
}

/// Commits in `graph` ordered so every parent inside it precedes its children.
fn parents_first(
    graph: &HashMap<ObjectId, Vec<(ObjectId, bool)>>,
    list: &[ObjectId],
) -> Vec<ObjectId> {
    let mut done = HashSet::new();
    let mut ordered = Vec::new();
    for start in list.iter().rev() {
        if !graph.contains_key(start) || done.contains(start) {
            continue;
        }
        let mut stack = vec![(*start, 0_usize)];
        while let Some((oid, index)) = stack.pop() {
            match graph[&oid].get(index) {
                Some((parent, _)) => {
                    stack.push((oid, index + 1));
                    if graph.contains_key(parent) && !done.contains(parent) {
                        stack.push((*parent, 0));
                    }
                }
                None => {
                    if done.insert(oid) {
                        ordered.push(oid);
                    }
                }
            }
        }
    }
    ordered
}

/// Walked commits that are neither an anchor nor an ancestor or descendant
/// of one.
fn off_ancestry_path(
    nodes: &HashMap<ObjectId, Node>,
    list: &[ObjectId],
    anchors: &[ObjectId],
) -> HashSet<ObjectId> {
    let anchors = anchors.iter().copied().collect::<HashSet<_>>();
    let graph = nodes
        .iter()
        .map(|(oid, node)| (*oid, node.parents.clone()))
        .collect::<HashMap<_, _>>();
    let mut on_path = HashSet::new();
    for oid in parents_first(&graph, list) {
        if anchors.contains(&oid)
            || graph[&oid]
                .iter()
                .any(|(parent, _)| anchors.contains(parent) || on_path.contains(parent))
        {
            on_path.insert(oid);
        }
    }
    let mut pending = anchors.iter().copied().collect::<Vec<_>>();
    while let Some(oid) = pending.pop() {
        if let Some(parents) = graph.get(&oid) {
            for (parent, _) in parents {
                if graph.contains_key(parent) && on_path.insert(*parent) {
                    pending.push(*parent);
                }
            }
        }
    }
    list.iter()
        .filter(|oid| !on_path.contains(oid))
        .copied()
        .collect()
}

/// Children before parents. Topological order works through the most
/// recently readied commit first; date orders pick the newest ready one.
fn sort(
    walker: &Walker<'_>,
    nodes: &HashMap<ObjectId, Node>,
    list: &[ObjectId],
    order: Order,
) -> Vec<ObjectId> {
    let mut indegree = list
        .iter()
        .map(|oid| (*oid, 0_usize))
        .collect::<HashMap<_, _>>();
    for oid in list {
        for (parent, _) in &nodes[oid].parents {
            if let Some(count) = indegree.get_mut(parent) {
                *count += 1;
            }
        }
    }
    let key = |oid: &ObjectId| {
        let commit = &walker.commits[oid];
        match order {
            Order::AuthorDate => commit.author.date.timestamp,
            _ => commit.committer.date.timestamp,
        }
    };
    let mut stack = Vec::new();
    let mut heap = BinaryHeap::new();
    let mut sequence = 0_u64;
    let mut ready = |oid: ObjectId,
                     stack: &mut Vec<ObjectId>,
                     heap: &mut BinaryHeap<(i64, Reverse<u64>, ObjectId)>| {
        if order == Order::Topo {
            stack.push(oid);
        } else {
            heap.push((key(&oid), Reverse(sequence), oid));
            sequence += 1;
        }
    };
    for oid in list.iter().filter(|oid| indegree[*oid] == 0) {
        ready(*oid, &mut stack, &mut heap);
    }
    stack.reverse();
    let mut ordered = Vec::with_capacity(list.len());
    loop {
        let next = if order == Order::Topo {
            stack.pop()
        } else {
            heap.pop().map(|(_, _, oid)| oid)
        };
        let Some(oid) = next else { break };
        for (parent, _) in &nodes[&oid].parents {
            if let Some(count) = indegree.get_mut(parent) {
                *count -= 1;
                if *count == 0 {
                    ready(*parent, &mut stack, &mut heap);
                }
            }
        }
        ordered.push(oid);
    }
    ordered
}
