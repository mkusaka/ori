/*
 * This file has been copied from commit e7ac713d^ in the GNU grep git
 * repository. A few small changes have been made to adapt the code to
 * Git.
 */

/* kwset.c - search for any of a set of keywords.
Copyright 1989, 1998, 2000, 2005 Free Software Foundation, Inc.

This program is free software; you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation; either version 2, or (at your option)
any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program; if not, see <https://www.gnu.org/licenses/>. */

/* Written August 1989 by Mike Haertel.
The author may be reached (Email) at the address mike@ai.mit.edu,
or (US mail) as Mike Haertel c/o Free Software Foundation. */

/* The algorithm implemented by these routines bears a startling resemblance
to one discovered by Beate Commentz-Walter, although it is not identical.
See "A String Matching Algorithm Fast on the Average," Technical Report,
IBM-Germany, Scientific Center Heidelberg, Tiergartenstrasse 15, D-6900
Heidelberg, Germany.  See also Aho, A.V., and M. Corasick, "Efficient
String Matching:  An Aid to Bibliographic Search," CACM June 1975,
Vol. 18, No. 6, which describes the failure function used below. */

//! Search for any of a set of keywords. Ported from kwset.c.

use crate::xdiff::xutils::memchr;

const NCHAR: usize = 256;

/// `tolower_trans_tbl`: for case-insensitive kwset
pub static TOLOWER_TRANS_TBL: [u8; NCHAR] = {
    let mut table = [0; NCHAR];
    let mut i = 0;
    while i < NCHAR {
        table[i] = (i as u8).to_ascii_lowercase();
        i += 1;
    }
    table
};

/// A NULL trie or tree pointer.
const NONE: u32 = u32::MAX;
/// The root of the trie.
const ROOT: u32 = 0;

/// Balanced tree of edges and labels leaving a given trie node.
struct Tree {
    /// Left link.
    llink: u32,
    /// Right link (to larger labels).
    rlink: u32,
    /// Trie node pointed to by this edge.
    trie: u32,
    /// Label on this edge.
    label: u8,
    /// Difference in depths of subtrees.
    balance: i8,
}

/// Node of a trie representing a set of reversed keywords.
struct Trie {
    /// Word index of accepted word, or zero.
    accepting: u32,
    /// Tree of edges leaving this node.
    links: u32,
    /// Parent of this node.
    parent: u32,
    /// List of all trie nodes in level order.
    next: u32,
    /// Aho-Corasick failure function.
    fail: u32,
    /// Depth of this node from the root.
    depth: i32,
    /// Shift function for search failures.
    shift: i32,
    /// Max shift of self and descendants.
    maxshift: i32,
}

impl Trie {
    fn new(parent: u32, depth: i32) -> Trie {
        Trie { accepting: 0, links: NONE, parent, next: NONE, fail: NONE, depth, shift: 0, maxshift: 0 }
    }
}

/// `struct kwsmatch`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KwsMatch {
    /// Index number of matching keyword.
    pub index: usize,
    /// Offset of the match.
    pub offset: usize,
    /// Length of the match.
    pub size: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Dir {
    L,
    R,
}

/// A set of keywords: add them with [`KwSet::incr`], call [`KwSet::prep`]
/// once, then search with [`KwSet::exec`].
pub struct KwSet {
    /// Number of words in the trie.
    words: u32,
    tries: Vec<Trie>,
    trees: Vec<Tree>,
    /// Minimum depth of an accepting node.
    mind: i32,
    /// Maximum depth of any node.
    maxd: i32,
    /// Delta table for rapid search.
    delta: [u8; NCHAR],
    /// Table of children of the root.
    next: [u32; NCHAR],
    /// Target string if there's only one.
    target: Vec<u8>,
    /// Used in Boyer-Moore search for one string.
    mind2: i32,
    /// Character translation table.
    trans: Option<&'static [u8; NCHAR]>,
}

impl KwSet {
    /// `kwsalloc()`. The table, if any, is applied to all pattern and search
    /// text.
    pub fn new(trans: Option<&'static [u8; NCHAR]>) -> KwSet {
        KwSet {
            words: 0,
            tries: vec![Trie::new(NONE, 0)],
            trees: Vec::new(),
            mind: i32::MAX,
            maxd: -1,
            delta: [0; NCHAR],
            next: [NONE; NCHAR],
            target: Vec::new(),
            mind2: 0,
            trans,
        }
    }

    fn trie(&self, i: u32) -> &Trie {
        &self.tries[i as usize]
    }

    fn trie_mut(&mut self, i: u32) -> &mut Trie {
        &mut self.tries[i as usize]
    }

    fn tree(&self, i: u32) -> &Tree {
        &self.trees[i as usize]
    }

    fn tree_mut(&mut self, i: u32) -> &mut Tree {
        &mut self.trees[i as usize]
    }

    /// The edge with the given label in the tree at `link`.
    fn find_link(&self, mut link: u32, label: u8) -> Option<&Tree> {
        while link != NONE {
            let t = self.tree(link);
            if label == t.label {
                return Some(t);
            }
            link = if label < t.label { t.llink } else { t.rlink };
        }
        None
    }

    /// `kwsincr()`: add the given string to the contents of the keyword set.
    pub fn incr(&mut self, text: &[u8]) {
        let mut trie = ROOT;

        // Descend the trie (built of reversed keywords) character-by-character,
        // installing new nodes when necessary.
        for &c in text.iter().rev() {
            let label = self.trans.map_or(c, |t| t[usize::from(c)]);
            trie = match self.find_link(self.trie(trie).links, label) {
                Some(link) => link.trie,
                None => self.add_link(trie, label),
            };
        }

        // Mark the node we finally reached as accepting, encoding the
        // index number of this word in the keyword set so far.
        let words = self.words;
        let node = self.trie_mut(trie);
        if node.accepting == 0 {
            node.accepting = 1 + 2 * words;
        }
        let depth = node.depth;
        self.words += 1;

        // Keep track of the longest and shortest string of the keyword set.
        self.mind = self.mind.min(depth);
        self.maxd = self.maxd.max(depth);
    }

    /// Replaces the child at the end of the first `depth` steps of a path.
    fn set_child(&mut self, trie: u32, path: &[(u32, Dir)], child: u32) {
        match path.last() {
            None => self.trie_mut(trie).links = child,
            Some(&(link, Dir::L)) => self.tree_mut(link).llink = child,
            Some(&(link, Dir::R)) => self.tree_mut(link).rlink = child,
        }
    }

    /// Builds a new trie node and installs a link in the tree of `trie`, which
    /// has no edge for the label. Returns the new trie node.
    fn add_link(&mut self, trie: u32, label: u8) -> u32 {
        // The path from the root of the balanced tree to the new edge.
        let mut path: Vec<(u32, Dir)> = Vec::with_capacity(12);
        let mut link = self.trie(trie).links;
        while link != NONE {
            let t = self.tree(link);
            let (dir, next) = if label < t.label { (Dir::L, t.llink) } else { (Dir::R, t.rlink) };
            path.push((link, dir));
            link = next;
        }

        let new_trie = self.tries.len() as u32;
        self.tries.push(Trie::new(trie, self.trie(trie).depth + 1));
        let new_link = self.trees.len() as u32;
        self.trees.push(Tree { llink: NONE, rlink: NONE, trie: new_trie, label, balance: 0 });

        // Install the new tree node in its parent.
        self.set_child(trie, &path, new_link);

        // Back up the tree fixing the balance flags.
        let mut depth = path.len();
        while depth > 0 {
            let (link, dir) = path[depth - 1];
            let node = self.tree_mut(link);
            let was_balanced = node.balance == 0;
            node.balance += if dir == Dir::L { -1 } else { 1 };
            if !was_balanced {
                // Rebalance the tree by pointer rotations if necessary.
                if node.balance != 0 {
                    let t = self.rotate(link, path[depth].1);
                    self.set_child(trie, &path[..depth - 1], t);
                }
                break;
            }
            depth -= 1;
        }
        new_trie
    }

    /// Rebalances the subtree at `top`, whose balance is -2 or 2, given the
    /// direction taken below `top`. Returns the new root of the subtree.
    fn rotate(&mut self, top: u32, below: Dir) -> u32 {
        let left_heavy = self.tree(top).balance < 0;
        if left_heavy == (below == Dir::L) {
            // Single rotation
            let t;
            if left_heavy {
                t = self.tree(top).llink;
                self.tree_mut(top).llink = self.tree(t).rlink;
                self.tree_mut(t).rlink = top;
            } else {
                t = self.tree(top).rlink;
                self.tree_mut(top).rlink = self.tree(t).llink;
                self.tree_mut(t).llink = top;
            }
            self.tree_mut(t).balance = 0;
            self.tree_mut(top).balance = 0;
            return t;
        }

        // Double rotation
        let (l, r, t);
        if left_heavy {
            r = top;
            l = self.tree(r).llink;
            t = self.tree(l).rlink;
        } else {
            l = top;
            r = self.tree(l).rlink;
            t = self.tree(r).llink;
        }
        self.tree_mut(l).rlink = self.tree(t).llink;
        self.tree_mut(r).llink = self.tree(t).rlink;
        let balance = self.tree(t).balance;
        self.tree_mut(l).balance = if balance != 1 { 0 } else { -1 };
        self.tree_mut(r).balance = if balance != -1 { 0 } else { 1 };
        let node = self.tree_mut(t);
        node.llink = l;
        node.rlink = r;
        node.balance = 0;
        t
    }

    /// Lists the edges of a tree with the children before their parent, which
    /// is the order of all recursive helpers in C.
    fn postorder(&self, tree: u32, out: &mut Vec<u32>) {
        if tree == NONE {
            return;
        }
        self.postorder(self.tree(tree).llink, out);
        self.postorder(self.tree(tree).rlink, out);
        out.push(tree);
    }

    /// `treefails()` for one edge: compute the Aho-Corasick failure function,
    /// given the failure function for the parent.
    fn fail_for(&self, label: u8, mut fail: u32) -> u32 {
        // Find, in the chain of fails going back to the root, the first
        // node that has a descendant on the current label.
        while fail != NONE {
            if let Some(link) = self.find_link(self.trie(fail).links, label) {
                return link.trie;
            }
            fail = self.trie(fail).fail;
        }
        ROOT
    }

    /// `kwsprep()`: compute the shift for each trie node, as well as the delta
    /// table and next cache for the given keyword set.
    pub fn prep(&mut self) {
        // Initial values for the delta table; will be changed later.  The
        // delta entry for a given character is the smallest depth of any
        // node at which an outgoing edge is labeled by that character.
        let mut delta = [self.mind.min(255) as u8; NCHAR];

        // Check if we can use the simple boyer-moore algorithm, instead
        // of the hairy commentz-walter algorithm.
        if self.words == 1 && self.trans.is_none() {
            self.prep_single(&mut delta);
        } else {
            self.prep_multiple(&mut delta);
        }

        // Fix things up for any translation table.
        self.delta = match self.trans {
            Some(trans) => std::array::from_fn(|i| delta[usize::from(trans[i])]),
            None => delta,
        };
    }

    fn prep_single(&mut self, delta: &mut [u8; NCHAR]) {
        let mind = self.mind;

        // Looking for just one string.  Extract it from the trie.
        let mut curr = ROOT;
        self.target = vec![0; mind as usize];
        for i in (0..mind as usize).rev() {
            let link = self.tree(self.trie(curr).links);
            let (label, next) = (link.label, link.trie);
            self.target[i] = label;
            curr = next;
        }
        // Build the Boyer Moore delta.  Boy that's easy compared to CW.
        // Like in C, distances above 255 are truncated.
        for (i, &c) in self.target.iter().enumerate() {
            delta[usize::from(c)] = (mind - (i as i32 + 1)) as u8;
        }
        // Find the minimal delta2 shift that we might make after
        // a backwards match has failed.
        if let Some((c, head)) = self.target.split_last() {
            let i = head.iter().rposition(|h| h == c).map_or(-1, |i| i as i32);
            self.mind2 = mind - (i + 1);
        }
    }

    fn prep_multiple(&mut self, delta: &mut [u8; NCHAR]) {
        // Traverse the nodes of the trie in level order, simultaneously
        // computing the delta table, failure function, and shift function.
        let mut edges = Vec::new();
        let mut last = ROOT;
        let mut curr = ROOT;
        while curr != NONE {
            let Trie { links, fail: curr_fail, depth: curr_depth, accepting, .. } = *self.trie(curr);
            edges.clear();
            self.postorder(links, &mut edges);

            // Enqueue the immediate descendants in the level order queue.
            for &edge in &edges {
                let trie = self.tree(edge).trie;
                self.trie_mut(last).next = trie;
                last = trie;
            }

            let mind = self.mind;
            let node = self.trie_mut(curr);
            node.shift = mind;
            node.maxshift = mind;

            for &edge in &edges {
                let Tree { label, trie, .. } = *self.tree(edge);
                // Update the delta table for the descendants of this node.
                let d = &mut delta[usize::from(label)];
                if curr_depth < i32::from(*d) {
                    *d = curr_depth as u8;
                }
                // Compute the failure function for the descendants of this node.
                self.trie_mut(trie).fail = self.fail_for(label, curr_fail);
            }

            // Update the shifts at each node in the current node's chain
            // of fails back to the root.
            let mut fail = curr_fail;
            while fail != NONE {
                let fail_links = self.trie(fail).links;
                let hasevery = edges.iter().all(|&e| self.find_link(fail_links, self.tree(e).label).is_some());
                let node = self.trie_mut(fail);
                let distance = curr_depth - node.depth;
                // If the current node has some outgoing edge that the fail
                // doesn't, then the shift at the fail should be no larger
                // than the difference of their depths.
                if !hasevery && distance < node.shift {
                    node.shift = distance;
                }

                // If the current node is accepting then the shift at the
                // fail and its descendants should be no larger than the
                // difference of their depths.
                if accepting != 0 && node.maxshift > distance {
                    node.maxshift = distance;
                }
                fail = node.fail;
            }

            curr = self.trie(curr).next;
        }

        // Traverse the trie in level order again, fixing up all nodes whose
        // shift exceeds their inherited maxshift.
        let mut curr = self.trie(ROOT).next;
        while curr != NONE {
            let parent_maxshift = self.trie(self.trie(curr).parent).maxshift;
            let node = self.trie_mut(curr);
            node.maxshift = node.maxshift.min(parent_maxshift);
            node.shift = node.shift.min(node.maxshift);
            curr = node.next;
        }

        // Create a vector, indexed by character code, of the outgoing links
        // from the root node.
        let mut next = [NONE; NCHAR];
        edges.clear();
        self.postorder(self.trie(ROOT).links, &mut edges);
        for &edge in &edges {
            next[usize::from(self.tree(edge).label)] = self.tree(edge).trie;
        }
        self.next = match self.trans {
            Some(trans) => std::array::from_fn(|i| next[usize::from(trans[i])]),
            None => next,
        };
    }

    /// Fast boyer-moore search.
    fn bmexec(&self, text: &[u8]) -> Option<usize> {
        let sp = &self.target[..];
        let len = sp.len();
        let size = text.len();

        if len == 0 {
            return Some(0);
        }
        if len > size {
            return None;
        }
        if len == 1 {
            return memchr(sp[0], text);
        }

        let d1 = &self.delta;
        let step = |tp: usize| usize::from(d1[usize::from(text[tp - 1])]);
        let gc = sp[len - 2];
        let md2 = self.mind2 as usize;
        // The last character was compared through the delta table.
        let matches_at = |tp: usize| text[tp - 2] == gc && text[tp - len..tp - 2] == sp[..len - 2];
        let mut tp = len;

        // Significance of 12: 1 (initial offset) + 10 (skip loop) + 1 (md2).
        if size > 12 * len {
            // 11 is not a bug, the initial offset happens only once.
            let ep = size - 11 * len;
            'search: loop {
                'skip: {
                    while tp <= ep {
                        tp += step(tp);
                        let d = step(tp);
                        tp += d;
                        if d == 0 {
                            break 'skip;
                        }
                        tp += step(tp);
                        tp += step(tp);
                        let d = step(tp);
                        tp += d;
                        if d == 0 {
                            break 'skip;
                        }
                        tp += step(tp);
                        tp += step(tp);
                        let d = step(tp);
                        tp += d;
                        if d == 0 {
                            break 'skip;
                        }
                        tp += step(tp);
                        tp += step(tp);
                    }
                    break 'search;
                }
                if matches_at(tp) {
                    return Some(tp - len);
                }
                tp += md2;
            }
        }

        // Now we have only a few characters left to search.  We
        // carefully avoid ever producing an out-of-bounds pointer.
        let mut d = step(tp);
        while d <= size - tp {
            tp += d;
            d = step(tp);
            if d != 0 {
                continue;
            }
            if matches_at(tp) {
                return Some(tp - len);
            }
            d = md2;
        }

        None
    }

    /// Follows the trie backwards from `beg`, calling `accept` for each
    /// accepting node after the first with its start. Returns the final shift.
    fn walk_back(&self, text: &[u8], mut beg: usize, mut trie: u32, mut accept: impl FnMut(usize, u32)) -> usize {
        while beg > 0 {
            beg -= 1;
            let c = self.trans.map_or(text[beg], |t| t[usize::from(text[beg])]);
            let Some(link) = self.find_link(self.trie(trie).links, c) else {
                break;
            };
            trie = link.trie;
            if self.trie(trie).accepting != 0 {
                accept(beg, trie);
            }
        }
        self.trie(trie).shift as usize
    }

    /// Hairy multiple string search.
    fn cwexec(&self, text: &[u8]) -> Option<KwsMatch> {
        let mind = self.mind as usize;
        let mut lim = text.len();
        // Look for easy ways out.
        if lim < mind {
            return None;
        }
        let delta = |i: usize| usize::from(self.delta[usize::from(text[i])]);

        let mut end = 0;
        let mut d = mind;
        let mut found = None;
        if d == 0 {
            found = Some((0, ROOT));
        } else {
            let qlim = (lim >= 4 * mind).then(|| lim - 4 * mind);

            while lim - end >= d {
                if let Some(qlim) = qlim.filter(|&qlim| end <= qlim) {
                    end += d - 1;
                    loop {
                        d = delta(end);
                        if d == 0 || end >= qlim {
                            break;
                        }
                        end += d;
                        end += delta(end);
                        end += delta(end);
                    }
                    end += 1;
                } else {
                    end += d;
                    d = delta(end - 1);
                }
                if d != 0 {
                    continue;
                }
                let beg = end - 1;
                let trie = self.next[usize::from(text[beg])];
                if self.trie(trie).accepting != 0 {
                    found = Some((beg, trie));
                }
                d = self.walk_back(text, beg, trie, |beg, trie| found = Some((beg, trie)));
                if found.is_some() {
                    break;
                }
            }
        }
        let (mut mch, mut accept) = found?;

        // Given a known match, find the longest possible match anchored
        // at or before its starting point.  This is nearly a verbatim
        // copy of the preceding main search loops.
        'longest: loop {
            lim = lim.min(mch + self.maxd as usize);
            let mut lmch = None;
            d = 1;
            // The end may already be past the new limit.
            while end + d <= lim {
                end += d;
                d = delta(end - 1);
                if d != 0 {
                    continue;
                }
                let beg = end - 1;
                let trie = self.next[usize::from(text[beg])];
                if trie == NONE {
                    d = 1;
                    continue;
                }
                let mut note = |beg, trie| {
                    if beg <= mch {
                        lmch = Some(beg);
                        accept = trie;
                    }
                };
                if self.trie(trie).accepting != 0 {
                    note(beg, trie);
                }
                d = self.walk_back(text, beg, trie, note);
                if let Some(lmch) = lmch {
                    mch = lmch;
                    continue 'longest;
                }
                d = d.max(1);
            }
            break;
        }

        let accept = self.trie(accept);
        Some(KwsMatch { index: accept.accepting as usize / 2, offset: mch, size: accept.depth as usize })
    }

    /// `kwsexec()`: search through the given text for the leftmost longest
    /// match of any member of the keyword set.
    pub fn exec(&self, text: &[u8]) -> Option<KwsMatch> {
        if self.words == 1 && self.trans.is_none() {
            let offset = self.bmexec(text)?;
            Some(KwsMatch { index: 0, offset, size: self.mind as usize })
        } else {
            self.cwexec(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(words: &[&[u8]], trans: Option<&'static [u8; NCHAR]>) -> KwSet {
        let mut kws = KwSet::new(trans);
        for word in words {
            kws.incr(word);
        }
        kws.prep();
        kws
    }

    #[test]
    fn single_keyword() {
        let kws = set(&[b"needle"], None);
        let mut text = b"nee needl edle ".repeat(20);
        assert_eq!(kws.exec(&text), None);
        text.extend_from_slice(b"needle needle");
        assert_eq!(kws.exec(&text), Some(KwsMatch { index: 0, offset: 300, size: 6 }));
        assert_eq!(set(&[b"x"], None).exec(b"abxx").map(|m| m.offset), Some(2));
        assert_eq!(set(&[b""], None).exec(b"").map(|m| m.offset), Some(0));
    }

    #[test]
    fn case_insensitive_keyword() {
        let kws = set(&[b"NeeDle"], Some(&TOLOWER_TRANS_TBL));
        assert_eq!(kws.exec(b"a nEEdLE"), Some(KwsMatch { index: 0, offset: 2, size: 6 }));
        assert_eq!(kws.exec(b"a nEEdL"), None);
    }

    #[test]
    fn leftmost_longest_of_many_keywords() {
        let words: Vec<Vec<u8>> = (b'a'..=b'z').map(|c| vec![c, c, b'-']).collect();
        let mut words: Vec<&[u8]> = words.iter().map(Vec::as_slice).collect();
        words.extend([&b"mm-nn-x"[..], b"n-"]);
        let kws = set(&words, None);
        assert_eq!(kws.exec(b"  mm-nn-x"), Some(KwsMatch { index: 26, offset: 2, size: 7 }));
        assert_eq!(kws.exec(b"  mm-nn-y"), Some(KwsMatch { index: 12, offset: 2, size: 3 }));
        assert_eq!(kws.exec(b"abcdefn-"), Some(KwsMatch { index: 27, offset: 6, size: 2 }));
        assert_eq!(kws.exec(b"abcdefn"), None);
    }
}
