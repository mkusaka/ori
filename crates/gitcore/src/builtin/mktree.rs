//! `git mktree`. Ported from builtin/mktree.c.
//
// Copyright (c) Junio C Hamano, 2006, 2009

use crate::cstdlib::c_str;
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::object::{ObjectType, s_isgitlink};
use crate::odb::{OBJECT_INFO_LOOKUP_REPLACE, OBJECT_INFO_SKIP_FETCH_OBJECT, ObjectInfo, WANT_TYPE};
use crate::parse::strtoumax;
use crate::parse_options::*;
use crate::qsort::qsort_by;
use crate::quote::unquote_c_style;
use crate::repository::{Repository, the_repository};
use crate::stdio::{flush_stdout, puts, stdin};
use crate::strbuf;
use crate::tree::{append_tree_entry, base_name_compare};
use crate::usage::b;
use std::cell::Cell;

const USAGE: &[&str] = &["git mktree [-z] [--missing] [--batch]"];

struct Treeent {
    mode: u32,
    oid: ObjectId,
    name: Vec<u8>,
}

/// The bytes of a tree with these entries, which it sorts.
fn sorted_tree(entries: &mut [Treeent]) -> Vec<u8> {
    qsort_by(entries, |a, b| base_name_compare(&a.name, a.mode, &b.name, b.mode));
    let mut buf = Vec::new();
    for ent in entries {
        append_tree_entry(&mut buf, ent.mode, &ent.name, &ent.oid);
    }
    buf
}

fn write_tree(repo: &'static Repository, entries: &mut [Treeent]) -> ObjectId {
    let buf = sorted_tree(entries);
    // As upstream this names the tree even if writing it failed, which was reported.
    let oid = repo.objects().write_object(&buf, ObjectType::Tree);
    oid.unwrap_or_else(|| crate::object_file::hash_object_file(repo.hash_algo(), &buf, ObjectType::Tree))
}

fn mktree_line(repo: &'static Repository, buf: &[u8], nul_term_line: bool, mut allow_missing: bool) -> Treeent {
    let format_error = || -> ! { die!("input format error: {}", b(buf)) };
    // Read non-recursive ls-tree output format:
    //     mode SP type SP sha1 TAB name
    let (mode, len) = strtoumax(buf, 8);
    let mode = mode as u32;
    let Some(rest) = buf[len..].strip_prefix(b" ").filter(|_| len != 0) else { format_error() };
    let Some(type_len) = rest.iter().position(|&c| c == b' ') else { format_error() };
    let (type_, rest) = (&rest[..type_len], &rest[type_len + 1..]);
    let Some((oid, [b'\t', path @ ..])) = parse_oid_hex(rest, repo.hash_algo()) else { format_error() };

    // It is perfectly normal if we do not have a commit from a submodule
    allow_missing |= s_isgitlink(mode);

    let unquoted = (!nul_term_line && path.starts_with(b"\"")).then(|| match unquote_c_style(path) {
        Some((unquoted, _)) => unquoted,
        None => die!("invalid quoting"),
    });
    let path = c_str(unquoted.as_deref().unwrap_or(path));

    // Object type is redundantly derivable three ways.
    // These should all agree.
    let mode_type = ObjectType::from_mode(mode);
    if mode_type != ObjectType::from_name_or_die(type_) {
        die!("entry '{}' object type ({}) doesn't match mode type ({})", b(path), b(type_), mode_type.name());
    }

    // Check the type of object identified by oid without fetching objects
    let mut oi = ObjectInfo::new(WANT_TYPE);
    let flags = OBJECT_INFO_LOOKUP_REPLACE | OBJECT_INFO_SKIP_FETCH_OBJECT;
    if repo.objects().read_object_info(&oid, Some(&mut oi), flags).is_err() {
        // Missing objects are presumed to be of the right type
        if !allow_missing {
            die!("entry '{}' object {} is unavailable", b(path), oid);
        }
    } else if oi.type_ != mode_type {
        // The object exists but is of the wrong type.
        // This is a problem regardless of allow_missing
        // because the new tree entry will never be correct.
        die!(
            "entry '{}' object {} is a {} but specified type was ({})",
            b(path),
            oid,
            oi.type_.name(),
            mode_type.name()
        );
    }

    if path.contains(&b'/') {
        die!("path {} contains slash", b(path));
    }
    Treeent { mode, oid, name: path.to_vec() }
}

pub fn cmd_mktree(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let (nul_term_line, allow_missing, is_batch_mode) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let options = [
        opt_bool(b'z', "", &nul_term_line, "input is NUL terminated"),
        opt_set_int(0, "missing", &allow_missing, "allow missing objects", true),
        opt_set_int(0, "batch", &is_batch_mode, "allow creation of more than one tree", true),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let repo = repo.unwrap_or_else(|| the_repository());
    let term = if nul_term_line.get() { 0 } else { b'\n' };

    let mut sb = Vec::new();
    let mut entries = Vec::new();
    let mut got_eof = false;
    while !got_eof {
        loop {
            if !strbuf::getdelim(&mut sb, &mut stdin(), term) {
                got_eof = true;
                break;
            }
            let line = c_str(&sb);
            if line.is_empty() {
                // empty lines denote tree boundaries in batch mode
                if is_batch_mode.get() {
                    break;
                }
                die!("input format error: (blank line only valid in batch mode)");
            }
            entries.push(mktree_line(repo, line, nul_term_line.get(), allow_missing.get()));
        }
        // The final new-line has been made optional to be
        // consistent with the original non-batch behaviour of mktree.
        if !(is_batch_mode.get() && got_eof && entries.is_empty()) {
            puts(write_tree(repo, &mut entries).to_string());
            flush_stdout();
        }
        entries.clear(); // for re-use in batch mode
    }
    0
}

/// Harnesses for functions that are private here, see proofs.rs.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::proofs::tree::{any_entry, check_sorted};
    use std::cmp::Ordering;

    /// Stands for `qsort()`, by its documentation (T4).
    fn sort<T>(items: &mut [T], compare: impl Fn(&T, &T) -> Ordering) {
        assert!(items.len() == 3, "two orders of three elements");
        for i in [0, 1, 0] {
            if compare(&items[i], &items[i + 1]).is_gt() {
                items.swap(i, i + 1);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(34)]
    #[kani::stub(crate::qsort::qsort_by, sort)]
    #[kani::stub(crate::tree::write::append_tree_entry, crate::proofs::tree::append_record)]
    fn o07_mktree() {
        use crate::hash::HashAlgo;
        let algo = if kani::any() { HashAlgo::Sha1 } else { HashAlgo::Sha256 };
        let entry = |len| {
            let (mode, name, oid) = any_entry(len, algo);
            let known = (mode, [name[0], name.get(1).copied().unwrap_or(0)], oid);
            (Treeent { mode, oid, name }, known)
        };
        let ((entry1, known1), (entry2, known2), (entry3, known3)) = (entry(1), entry(2), entry(1));
        let known = [known1, known2, known3];
        let buf = sorted_tree(&mut [entry1, entry2, entry3]);
        check_sorted(&buf, known);
        kani::cover!(true, "the end is reached");
    }
}
