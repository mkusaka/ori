//! `git count-objects`. Ported from builtin/count-objects.c.
//
// Copyright (c) 2006 Junio C Hamano

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::object_file::for_each_loose_file_in_source;
use crate::odb::source_packed::set_report_garbage;
use crate::packfile::{PACKDIR_FILE_GARBAGE, PACKDIR_FILE_IDX, PACKDIR_FILE_PACK, has_object_pack, repo_packs};
use crate::parse_options::*;
use crate::parse_options_cb::opt_verbose;
use crate::path::linked_checkout_garbage;
use crate::quote::quote_c_style;
use crate::repository::{Repository, the_repository};
use crate::strbuf::add_humanised_bytes;
use crate::usage::b;
use crate::wrapper::{lstat, s_isreg, stat};
use std::cell::Cell;
use std::rc::Rc;

const USAGE: &[&str] = &["git count-objects [-v] [-H | --human-readable]"];

fn bits_to_msg(seen_bits: u32) -> Option<&'static str> {
    match seen_bits {
        0 => Some("no corresponding .idx or .pack"),
        PACKDIR_FILE_GARBAGE => Some("garbage found"),
        PACKDIR_FILE_PACK => Some("no corresponding .idx"),
        PACKDIR_FILE_IDX => Some("no corresponding .pack"),
        _ => None,
    }
}

#[derive(Default)]
struct Garbage {
    nr: Cell<u64>,
    size: Cell<i64>,
}

impl Garbage {
    fn report(&self, seen_bits: u32, path: &[u8]) {
        let Some(desc) = bits_to_msg(seen_bits) else { return };
        if let Some(st) = stat(path) {
            self.size.set(self.size.get() + st.st_size);
        }
        warning!("{}: {}", desc, b(path));
        self.nr.set(self.nr.get() + 1);
    }
}

pub fn cmd_count_objects(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let verbose = Cell::new(0i32);
    let human_readable = Cell::new(false);
    let opts = [
        opt_verbose(&verbose, "be verbose"),
        opt_bool(b'H', "human-readable", &human_readable, "print sizes in human readable format"),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    // we do not take arguments other than flags for now
    if parse_options(&mut args, prefix, &opts, USAGE, 0) != 0 {
        usage_with_options(USAGE, &opts);
    }
    let (verbose, human_readable) = (verbose.get() != 0, human_readable.get());
    let garbage = Rc::new(Garbage::default());
    if verbose {
        let hook = garbage.clone();
        set_report_garbage(Some(Rc::new(move |seen_bits, path| hook.report(seen_bits, path))));
        for path in linked_checkout_garbage(r) {
            garbage.report(PACKDIR_FILE_GARBAGE, &path);
        }
    }
    let loose_garbage = |path: &[u8]| {
        if verbose {
            garbage.report(PACKDIR_FILE_GARBAGE, path);
        }
    };

    let (mut loose, mut loose_size, mut packed_loose) = (0u64, 0i64, 0u64);
    for_each_loose_file_in_source(
        r.objects().source(),
        Some(&mut |oid, path| {
            match lstat(path).filter(|st| s_isreg(st.st_mode)) {
                None => loose_garbage(path),
                Some(st) => {
                    loose_size += st.st_blocks * 512;
                    loose += 1;
                    packed_loose += u64::from(verbose && has_object_pack(r, oid));
                }
            }
            0
        }),
        Some(&mut |_, path| {
            loose_garbage(path);
            0
        }),
        None,
    );

    let size = |bytes: i64, unit: &str| {
        let mut buf = Vec::new();
        if human_readable {
            add_humanised_bytes(&mut buf, bytes, false);
        } else {
            addf!(buf, "{}{}", bytes / 1024, unit);
        }
        buf
    };
    if !verbose {
        printf!("{} objects, {}\n", loose, b(&size(loose_size, " kilobytes")));
        return 0;
    }

    let (mut packed, mut num_pack, mut size_pack) = (0u64, 0u64, 0i64);
    for p in repo_packs(r) {
        if !p.pack_local.get() || !p.open_pack_index() {
            continue;
        }
        packed += u64::from(p.num_objects.get());
        size_pack += p.pack_size.get() + p.with_index(|index| index.len() as i64).unwrap_or(0);
        num_pack += 1;
    }
    printf!("count: {}\n", loose);
    printf!("size: {}\n", b(&size(loose_size, "")));
    printf!("in-pack: {}\n", packed);
    printf!("packs: {}\n", num_pack);
    printf!("size-pack: {}\n", b(&size(size_pack, "")));
    printf!("prune-packable: {}\n", packed_loose);
    printf!("garbage: {}\n", garbage.nr.get());
    printf!("size-garbage: {}\n", b(&size(garbage.size.get(), "")));
    r.objects().for_each_alternate(|alternate| {
        let mut path = Vec::new();
        quote_c_style(alternate.abspath(), &mut path, 0);
        printf!("alternate: {}\n", b(&path));
        0
    });
    0
}
