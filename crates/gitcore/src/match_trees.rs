//! Finding out how much a subtree is shifted. Ported from match-trees.c.

use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFLNK, S_IFMT, s_isdir};
use crate::repository::Repository;
use crate::tree::base_name_compare;
use crate::tree_walk::{TreeDesc, get_tree_entry};
use crate::usage::b;
use std::cmp::Ordering;

fn is_link(mode: u32) -> bool {
    mode & S_IFMT == S_IFLNK
}

fn score_missing(mode: u32) -> i32 {
    if s_isdir(mode) {
        -1000
    } else if is_link(mode) {
        -500
    } else {
        -50
    }
}

fn score_differs(mode1: u32, mode2: u32) -> i32 {
    if s_isdir(mode1) != s_isdir(mode2) {
        -100
    } else if is_link(mode1) != is_link(mode2) {
        -50
    } else {
        -5
    }
}

fn score_matches(mode1: u32, mode2: u32) -> i32 {
    // Heh, we found SHA-1 collisions between different kind of objects
    if s_isdir(mode1) != s_isdir(mode2) {
        -100
    } else if is_link(mode1) != is_link(mode2) {
        -50
    } else if s_isdir(mode1) {
        1000
    } else if is_link(mode1) {
        500
    } else {
        250
    }
}

/// `fill_tree_desc_strict()`: the contents for a [`TreeDesc`].
fn read_tree_strict(r: &'static Repository, oid: &ObjectId) -> Vec<u8> {
    match r.objects().read_object(oid) {
        None => die!(raw "unable to read tree ({})", oid),
        Some((ObjectType::Tree, buf)) => buf,
        Some(_) => die!("{} is not a tree", oid),
    }
}

/// Inspect two trees, and give a score that tells how similar they are.
fn score_trees(r: &'static Repository, oid1: &ObjectId, oid2: &ObjectId) -> i32 {
    let (one_buf, two_buf) = (read_tree_strict(r, oid1), read_tree_strict(r, oid2));
    let (mut one, mut two) = (TreeDesc::new(oid1.algo(), &one_buf), TreeDesc::new(oid2.algo(), &two_buf));
    let mut score = 0i32;
    loop {
        let (e1, e2) = (one.entry().copied(), two.entry().copied());
        let (cmp, change) = match (&e1, &e2) {
            (Some(e1), Some(e2)) => match base_name_compare(e1.path, e1.mode, e2.path, e2.mode) {
                Ordering::Less => (Ordering::Less, score_missing(e1.mode)),
                Ordering::Greater => (Ordering::Greater, score_missing(e2.mode)),
                // path appears in both
                Ordering::Equal if e1.oid != e2.oid => (Ordering::Equal, score_differs(e1.mode, e2.mode)),
                // same subtree or blob
                Ordering::Equal => (Ordering::Equal, score_matches(e1.mode, e2.mode)),
            },
            // two lacks this entry
            (Some(e1), None) => (Ordering::Less, score_missing(e1.mode)),
            // two has more entries
            (None, Some(e2)) => (Ordering::Greater, score_missing(e2.mode)),
            (None, None) => return score,
        };
        score = score.wrapping_add(change);
        if cmp.is_le() {
            one.update();
        }
        if cmp.is_ge() {
            two.update();
        }
    }
}

/// Match one itself and its subtrees with two and pick the best match.
fn match_trees(
    r: &'static Repository,
    oid1: &ObjectId,
    oid2: &ObjectId,
    best_score: &mut i32,
    best_match: &mut Vec<u8>,
    base: &[u8],
    recurse_limit: i32,
) {
    let one_buf = read_tree_strict(r, oid1);
    let mut one = TreeDesc::new(oid1.algo(), &one_buf);
    while let Some(e) = one.next_entry() {
        if !s_isdir(e.mode) {
            continue;
        }
        let score = score_trees(r, &e.oid, oid2);
        let mut path = [base, e.path].concat();
        if *best_score < score {
            best_match.clone_from(&path);
            *best_score = score;
        }
        if recurse_limit != 0 {
            path.push(b'/');
            match_trees(r, &e.oid, oid2, best_score, best_match, &path, recurse_limit - 1);
        }
    }
}

/// A tree `oid1` has a subdirectory at `prefix`.  Come up with a tree object by
/// replacing it with another tree `oid2`.
fn splice_tree(r: &'static Repository, oid1: &ObjectId, prefix: &[u8], oid2: &ObjectId) -> Option<ObjectId> {
    let (top, subpath) = match prefix.iter().position(|&c| c == b'/') {
        Some(slash) => (&prefix[..slash], &prefix[slash + 1..]),
        None => (prefix, &b""[..]),
    };
    let Some((_, mut buf)) = r.objects().read_object(oid1) else { die!("cannot read tree {}", oid1) };
    let mut desc = TreeDesc::new(oid1.algo(), &buf);
    let (old, rewrite_here) = loop {
        let Some(e) = desc.entry() else { die!("entry {} not found in tree {}", b(top), oid1) };
        if e.path == top {
            if !s_isdir(e.mode) {
                die!("entry {} in tree {} is not a tree", b(e.path), oid1);
            }
            // The name of the object follows the NUL after the path.
            let nul = desc.buffer().iter().position(|&c| c == 0).unwrap_or(0);
            break (e.oid, buf.len() - desc.size() + nul + 1);
        }
        desc.update();
    };
    let rewrite_with = if subpath.is_empty() { *oid2 } else { splice_tree(r, &old, subpath, oid2)? };
    let raw = rewrite_with.raw();
    buf[rewrite_here..rewrite_here + raw.len()].copy_from_slice(raw);
    r.objects().write_object(&buf, ObjectType::Tree)
}

/// We are trying to come up with a merge between one and two that
/// results in a tree shape similar to one.  The tree two might
/// correspond to a subtree of one, in which case it needs to be
/// shifted down by prefixing otherwise empty directories.  On the
/// other hand, it could cover tree one and we might need to pick a
/// subtree of it.
///
/// Returns the shifted `oid2`.
pub fn shift_tree(r: &'static Repository, oid1: &ObjectId, oid2: &ObjectId, depth_limit: i32) -> ObjectId {
    // NEEDSWORK: this limits the recursion depth to hardcoded
    // value '2' to avoid excessive overhead.
    let depth_limit = if depth_limit == 0 { 2 } else { depth_limit };
    let score = score_trees(r, oid1, oid2);
    let (mut add_score, mut add_prefix) = (score, Vec::new());
    let (mut del_score, mut del_prefix) = (score, Vec::new());

    // See if one's subtree resembles two; if so we need to prefix
    // two with a few fake trees to match the prefix.
    match_trees(r, oid1, oid2, &mut add_score, &mut add_prefix, b"", depth_limit);

    // See if two's subtree resembles one; if so we need to
    // pick only subtree of two.
    match_trees(r, oid2, oid1, &mut del_score, &mut del_prefix, b"", depth_limit);

    if add_score < del_score {
        // We need to pick a subtree of two
        if del_prefix.is_empty() {
            return *oid2;
        }
        match get_tree_entry(r, oid2, &del_prefix) {
            Some((shifted, _)) => shifted,
            None => die!("cannot find path {} in tree {}", b(&del_prefix), oid2),
        }
    } else if add_prefix.is_empty() {
        // Assume we do not have to do any shifting
        *oid2
    } else {
        splice_tree(r, oid1, &add_prefix, oid2).unwrap_or(*oid2)
    }
}

/// The user says the trees will be shifted by this much.
/// Unfortunately we cannot fundamentally tell which one to
/// be prefixed, as recursive merge can work in either direction.
pub fn shift_tree_by(r: &'static Repository, oid1: &ObjectId, oid2: &ObjectId, shift_prefix: &[u8]) -> ObjectId {
    let subtree = |oid| get_tree_entry(r, oid, shift_prefix).filter(|&(_, mode)| s_isdir(mode)).map(|(oid, _)| oid);
    // Can oid2 be a tree at shift_prefix in tree oid1?
    let mut sub1 = subtree(oid1);
    // Can oid1 be a tree at shift_prefix in tree oid2?
    let mut sub2 = subtree(oid2);

    if let (Some(s1), Some(s2)) = (sub1, sub2) {
        // Both are plausible -- we need to evaluate the score
        let best_score = score_trees(r, oid1, oid2);
        let (score1, score2) = (score_trees(r, &s1, oid2), score_trees(r, &s2, oid1));
        if score2 > best_score.max(score1) {
            sub1 = None;
        } else {
            sub2 = None;
            sub1 = sub1.filter(|_| score1 > best_score);
        }
    }
    match (sub1, sub2) {
        // shift tree2 down by adding shift_prefix above it
        // to match tree1.
        (Some(_), _) => splice_tree(r, oid1, shift_prefix, oid2).unwrap_or(*oid2),
        // shift tree2 up by removing shift_prefix from it
        // to match tree1.
        (None, Some(sub2)) => sub2,
        // Neither is plausible -- do not shift
        (None, None) => *oid2,
    }
}
