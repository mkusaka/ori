//! `git pack-redundant`. Ported from builtin/pack-redundant.c, which carries
//! the notice "Copyright 2005, Lukas Sandstrom <lukass@etek.chalmers.se>".
//!
//! Where upstream keeps linked lists of object names, this has sorted vectors.

use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::packfile::{PackedGit, odb_pack_name, repo_packs};
use crate::pager::isatty;
use crate::qsort::qsort_by_key;
use crate::repository::{Repository, the_repository};
use crate::stdio::{Stream, stdin};
use crate::usage::{b, show_usage_if_asked, you_still_use_that};
use std::cmp::Reverse;

const USAGE: &str = "git pack-redundant [--verbose] [--alt-odb] (--all | <pack-filename>...)";

/// `struct pack_list`
struct Pack {
    pack: &'static PackedGit,
    /// The contents of the index.
    objects: Vec<ObjectId>,
    unique_objects: Option<Vec<ObjectId>>,
    remaining_objects: Vec<ObjectId>,
}

/// Computes A\B of sorted lists.
fn sorted_difference_inplace(a: &mut Vec<ObjectId>, b: &[ObjectId]) {
    let mut b = b.iter().peekable();
    a.retain(|oid| {
        while b.next_if(|b| *b < oid).is_some() {}
        b.peek().is_none_or(|b| *b != oid)
    });
}

/// `cmp_two_packs()`
fn cmp_two_packs(p1: &mut Pack, p2: &mut Pack) {
    let unique = p1.unique_objects.get_or_insert_with(|| p1.remaining_objects.clone());
    sorted_difference_inplace(unique, &p2.objects);
    let unique = p2.unique_objects.get_or_insert_with(|| p2.remaining_objects.clone());
    sorted_difference_inplace(unique, &p1.objects);
}

/// `sizeof_union()`: the number of objects that are in both packs.
fn sizeof_union(p1: &Pack, p2: &Pack) -> usize {
    let mut p2 = p2.objects.iter().peekable();
    let in_p2 = |oid: &&ObjectId| {
        while p2.next_if(|p2| p2 < oid).is_some() {}
        p2.next_if_eq(oid).is_some()
    };
    p1.objects.iter().filter(in_p2).count()
}

fn pack_set_bytecount<'a>(packs: impl Iterator<Item = &'a Pack>) -> i64 {
    packs.map(|p| p.pack.pack_size.get() + p.pack.with_index(|index| index.len() as i64).unwrap_or(0)).sum()
}

/// Returns the positions of the packs to keep.
fn minimize(local_packs: &mut [Pack], all_objects: &[ObjectId]) -> Vec<usize> {
    let is_unique = |&i: &usize| local_packs[i].unique_objects.as_ref().is_some_and(|unique| !unique.is_empty());
    let (mut min, mut non_unique): (Vec<usize>, Vec<usize>) = (0..local_packs.len()).rev().partition(is_unique);

    // find out which objects are missing from the set of unique packs
    let mut missing = all_objects.to_vec();
    for &i in &min {
        sorted_difference_inplace(&mut missing, &local_packs[i].remaining_objects);
    }

    // return if there are no objects missing from the unique set
    if missing.is_empty() {
        return min;
    }

    let mut unique_pack_objects = all_objects.to_vec();
    sorted_difference_inplace(&mut unique_pack_objects, &missing);

    // remove unique pack objects from the non_unique packs
    for &i in &non_unique {
        sorted_difference_inplace(&mut local_packs[i].remaining_objects, &unique_pack_objects);
    }

    while !non_unique.is_empty() {
        // sort the non_unique packs, greater size of remaining_objects first;
        // with the same remaining_objects, big pack first
        qsort_by_key(&mut non_unique, |&i| {
            Reverse((local_packs[i].remaining_objects.len(), local_packs[i].objects.len()))
        });
        let first = non_unique.remove(0);
        if local_packs[first].remaining_objects.is_empty() {
            break;
        }
        min.insert(0, first);
        let covered = local_packs[first].remaining_objects.clone();
        for &i in &non_unique {
            if local_packs[i].remaining_objects.is_empty() {
                break;
            }
            sorted_difference_inplace(&mut local_packs[i].remaining_objects, &covered);
        }
    }
    min
}

/// `fgets()` with a buffer that takes the longest object name and a newline.
fn read_line(fp: &mut Stream) -> Vec<u8> {
    let mut line = Vec::new();
    while line.len() < crate::hash::MAX_HEXSZ + 1
        && let Some(c) = fp.getc()
    {
        line.push(c);
        if c == b'\n' {
            break;
        }
    }
    line
}

pub fn cmd_pack_redundant(
    args: Vec<Vec<u8>>,
    _prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let (mut load_all_packs, mut verbose, mut alt_odb, mut i_still_use_this) = (false, false, false, false);

    show_usage_if_asked(&args, USAGE);

    let mut filenames = &args[1..];
    while let [arg, rest @ ..] = filenames {
        match arg.as_slice() {
            b"--" => {
                filenames = rest;
                break;
            }
            b"--all" => load_all_packs = true,
            b"--verbose" => verbose = true,
            b"--alt-odb" => alt_odb = true,
            b"--i-still-use-this" => i_still_use_this = true,
            [b'-', ..] => usagef!("{}", USAGE),
            _ => break,
        }
        filenames = rest;
    }

    if !i_still_use_this {
        you_still_use_that("git pack-redundant", None);
    }

    let (mut local_packs, mut altodb_packs) = (Vec::new(), Vec::new());
    let mut add_pack = |p: &'static PackedGit| {
        if !p.pack_local.get() && !(alt_odb || verbose) || !p.open_pack_index() {
            return;
        }
        let objects: Vec<ObjectId> = (0..p.num_objects.get()).filter_map(|n| p.nth_packed_object_id(n)).collect();
        let packs = if p.pack_local.get() { &mut local_packs } else { &mut altodb_packs };
        packs.push(Pack { pack: p, remaining_objects: objects.clone(), objects, unique_objects: None });
    };
    if load_all_packs {
        repo_packs(r).into_iter().for_each(&mut add_pack);
    } else {
        for filename in filenames {
            if filename.len() < 40 {
                die!("Bad pack filename: {}", b(filename));
            }
            let matches = |p: &&PackedGit| p.pack_name.windows(filename.len()).any(|name| name == filename);
            match repo_packs(r).into_iter().find(matches) {
                Some(p) => add_pack(p),
                None => die!("Filename {} not found in packed_git", b(filename)),
            }
        }
    }
    // Upstream inserts at the start of its lists.
    local_packs.reverse();
    altodb_packs.reverse();

    if local_packs.is_empty() {
        die!("Zero packs found!");
    }

    // all objects which must be present in local packfiles
    let mut all_objects: Vec<ObjectId> = local_packs.iter().flat_map(|p| &p.objects).copied().collect();
    all_objects.sort();
    all_objects.dedup();
    // remove objects present in remote packs
    for alt in &altodb_packs {
        sorted_difference_inplace(&mut all_objects, &alt.objects);
        if alt_odb {
            for local in &mut local_packs {
                sorted_difference_inplace(&mut local.remaining_objects, &alt.objects);
            }
        }
    }

    // ignore objects given on stdin
    let mut ignore = Vec::new();
    if !isatty(0) {
        loop {
            let line = read_line(&mut stdin());
            if line.is_empty() {
                break;
            }
            ignore.push(
                get_oid_hex(&line, r.hash_algo()).unwrap_or_else(|| die!("Bad object ID on stdin: {}", b(&line))),
            );
        }
        ignore.sort();
    }
    sorted_difference_inplace(&mut all_objects, &ignore);
    for p in &mut local_packs {
        sorted_difference_inplace(&mut p.remaining_objects, &ignore);
    }

    // this scales like O(n^2)
    for i in 1..local_packs.len() {
        let (head, rest) = local_packs.split_at_mut(i);
        rest.iter_mut().for_each(|p| cmp_two_packs(&mut head[i - 1], p));
    }

    let min = minimize(&mut local_packs, &all_objects);

    if verbose {
        eprintf!("There are {} packs available in alt-odbs.\n", altodb_packs.len());
        eprintf!("The smallest (bytewise) set of packs is:\n");
        for &i in &min {
            eprintf!("\t{}\n", b(&local_packs[i].pack.pack_name));
        }
        // another O(n^2) function ...
        let pairs = min.iter().enumerate().flat_map(|(n, &i)| min[n + 1..].iter().map(move |&j| (i, j)));
        eprintf!(
            "containing {} duplicate objects with a total size of {}kb.\n",
            pairs.map(|(i, j)| sizeof_union(&local_packs[i], &local_packs[j])).sum::<usize>(),
            pack_set_bytecount(min.iter().map(|&i| &local_packs[i])) / 1024
        );
        eprintf!("A total of {} unique objects were considered.\n", all_objects.len());
        eprintf!("Redundant packs (with indexes):\n");
    }
    let red = || local_packs.iter().enumerate().filter(|(i, _)| !min.contains(i)).map(|(_, p)| p);
    for p in red() {
        printf!("{}\n{}\n", b(&odb_pack_name(r, &p.pack.hash.get(), "idx")), b(&p.pack.pack_name));
    }
    if verbose {
        eprintf!("{}MB of redundant packs in total.\n", pack_set_bytecount(red()) / (1024 * 1024));
    }
    0
}
