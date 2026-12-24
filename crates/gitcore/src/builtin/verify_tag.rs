//! `git verify-tag`. Ported from builtin/verify-tag.c.
//
// Copyright (c) 2007 Carlos Rica <jasampler@gmail.com>

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::gpg_interface::{GPG_VERIFY_OMIT_STATUS, GPG_VERIFY_RAW, GPG_VERIFY_VERBOSE};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::opt_verbose;
use crate::ref_filter::{RefFormat, pretty_print_ref, verify_ref_format};
use crate::repository::{Repository, the_repository};
use crate::tag::gpg_verify_tag;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git verify-tag [-v | --verbose] [--format=<format>] [--raw] <tag>..."];

pub fn cmd_verify_tag(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let verbose = Cell::new(0i32);
    let flags = Cell::new(0u32);
    let format: RefCell<OptString> = RefCell::default();
    let options = [
        opt_verbose(&verbose, "print tag contents"),
        opt_bit(0, "raw", &flags, "print raw gpg status output", GPG_VERIFY_RAW),
        opt_string(0, "format", &format, "format", "format to use for the output"),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    if parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_KEEP_ARGV0) <= 1 {
        usage_with_options(USAGE, &options);
    }
    let mut flags = flags.get();
    if verbose.get() != 0 {
        flags |= GPG_VERIFY_VERBOSE;
    }
    let mut format = format.take().map(|format| RefFormat { format, ..RefFormat::default() });
    if let Some(format) = &mut format {
        if verify_ref_format(format) != 0 {
            usage_with_options(USAGE, &options);
        }
        flags |= GPG_VERIFY_OMIT_STATUS;
    }

    let mut had_error = 0;
    for name in &args[1..] {
        let Some(oid) = repo_get_oid(r, name) else {
            error!(raw "tag '{}' not found.", b(name));
            had_error = 1;
            continue;
        };
        if !gpg_verify_tag(r, &oid, Some(name), flags) {
            had_error = 1;
            continue;
        }
        if let Some(format) = &format {
            pretty_print_ref(name, oid, None, format);
        }
    }
    had_error
}
