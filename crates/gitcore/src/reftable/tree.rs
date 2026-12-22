// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! A generic binary search tree. Ported from tree.c.
//!
//! The nodes live in one vector, so that neither walking nor freeing a
//! degenerate tree can exhaust the stack.

use std::cmp::Ordering;

struct Node<K> {
    key: K,
    left: Option<usize>,
    right: Option<usize>,
}

pub struct Tree<K> {
    nodes: Vec<Node<K>>,
}

impl<K> Default for Tree<K> {
    fn default() -> Self {
        Tree { nodes: Vec::new() }
    }
}

impl<K> Tree<K> {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn key(&self, node: usize) -> &K {
        &self.nodes[node].key
    }

    pub fn key_mut(&mut self, node: usize) -> &mut K {
        &mut self.nodes[node].key
    }

    /// Searches for the node for which `compare(node key)`, the ordering of the
    /// wanted key relative to the node's key, is `Equal`. Otherwise returns the
    /// parent below which the key belongs, and on which side.
    fn locate(&self, compare: impl Fn(&K) -> Ordering) -> Result<usize, Option<(usize, bool)>> {
        if self.nodes.is_empty() {
            return Err(None);
        }
        let mut cur = 0;
        loop {
            let (next, left) = match compare(&self.nodes[cur].key) {
                Ordering::Less => (self.nodes[cur].left, true),
                Ordering::Greater => (self.nodes[cur].right, false),
                Ordering::Equal => return Ok(cur),
            };
            match next {
                Some(n) => cur = n,
                None => return Err(Some((cur, left))),
            }
        }
    }

    /// `tree_search()`.
    pub fn search(&self, compare: impl Fn(&K) -> Ordering) -> Option<usize> {
        self.locate(compare).ok()
    }

    /// `tree_insert()`: returns the new node, or the preexisting one if the key
    /// is already there.
    pub fn insert(&mut self, key: K, compare: impl Fn(&K, &K) -> Ordering) -> usize {
        match self.locate(|k| compare(&key, k)) {
            Ok(node) => node,
            Err(parent) => {
                let node = self.nodes.len();
                self.nodes.push(Node { key, left: None, right: None });
                match parent {
                    Some((p, true)) => self.nodes[p].left = Some(node),
                    Some((p, false)) => self.nodes[p].right = Some(node),
                    None => {}
                }
                node
            }
        }
    }

    /// Performs an infix walk of the tree.
    pub fn infix_walk<'a>(&'a self, mut action: impl FnMut(&'a K)) {
        let mut pending = Vec::new();
        let mut cur = (!self.nodes.is_empty()).then_some(0);
        loop {
            while let Some(n) = cur {
                pending.push(n);
                cur = self.nodes[n].left;
            }
            let Some(n) = pending.pop() else { return };
            action(&self.nodes[n].key);
            cur = self.nodes[n].right;
        }
    }
}
