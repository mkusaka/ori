// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

use crate::reftable::tree::Tree;

/// Pseudo-randomly inserts 1 to 10 (inclusive).
fn build() -> (Tree<usize>, [usize; 11]) {
    let mut tree = Tree::default();
    let mut nodes = [usize::MAX; 11];
    let mut i = 1;
    loop {
        nodes[i] = tree.insert(i, usize::cmp);
        i = i * 7 % 11;
        if i == 1 {
            return (tree, nodes);
        }
    }
}

#[test]
fn tree_search() {
    let (tree, nodes) = build();
    for (i, &node) in nodes.iter().enumerate().skip(1) {
        assert_eq!(*tree.key(node), i);
        assert_eq!(tree.search(|k| i.cmp(k)), Some(node));
    }
    assert_eq!(tree.search(|k| 0.cmp(k)), None);
}

#[test]
fn infix_walk() {
    let mut out = Vec::new();
    build().0.infix_walk(|&k| out.push(k));
    assert_eq!(out, (1..11).collect::<Vec<_>>());
}
