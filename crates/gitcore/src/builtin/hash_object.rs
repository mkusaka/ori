//! `git hash-object`. Ported from builtin/hash-object.c.
//
// Copyright (C) Linus Torvalds, 2005
// Copyright (C) Junio C Hamano, 2005

use crate::abspath::prefix_filename;
use crate::config::repo_config;
use crate::cstdlib::c_str;
use crate::environment::git_default_config;
use crate::hash::HashAlgo;
use crate::object::ObjectType;
use crate::object_file::{INDEX_FORMAT_CHECK, INDEX_WRITE_OBJECT, index_fd};
use crate::parse_options::*;
use crate::quote::unquote_c_style;
use crate::repository::{Repository, the_repository};
use crate::setup::{setup_git_directory, setup_git_directory_gently};
use crate::stdio::stdin;
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{fstat, xopen};
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git hash-object [-t <type>] [-w] [--path=<file> | --no-filters]\n                [--stdin [--literally]] [--] <file>...",
    "git hash-object [-t <type>] [-w] --stdin-paths [--no-filters]",
];

fn hash_fd(fd: i32, type_: &[u8], path: Option<&[u8]>, flags: u32) {
    let index = the_repository().index();
    let oid = fstat(fd).and_then(|st| index_fd(&index, fd, &st, ObjectType::from_name_or_die(type_), path, flags));
    let Some(oid) = oid else {
        let path = path.unwrap_or(b"(null)");
        if flags & INDEX_WRITE_OBJECT != 0 {
            die!(raw "Unable to add {} to database", b(path));
        }
        die!("Unable to hash {}", b(path));
    };
    printf!("{}\n", oid);
    maybe_flush_stdout_or_die("hash to stdout");
}

fn hash_object(path: &[u8], type_: &[u8], vpath: Option<&[u8]>, flags: u32) {
    hash_fd(xopen(path, libc::O_RDONLY, 0), type_, vpath, flags);
}

fn hash_stdin_paths(type_: &[u8], no_filters: bool, flags: u32) {
    let mut buf = Vec::new();
    while strbuf::getline(&mut buf, &mut stdin()) {
        let line = c_str(&buf);
        let unquoted = line.starts_with(b"\"").then(|| match unquote_c_style(line) {
            Some((unquoted, _)) => unquoted,
            None => die!("line is badly quoted"),
        });
        let path = c_str(unquoted.as_deref().unwrap_or(line));
        hash_object(path, type_, (!no_filters).then_some(path), flags);
    }
}

pub fn cmd_hash_object(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let type_: RefCell<OptString> = RefCell::new(Some(b"blob".to_vec()));
    let hashstdin = Cell::new(0i32);
    let (stdin_paths, no_filters) = (Cell::new(false), Cell::new(false));
    let flags = Cell::new(INDEX_FORMAT_CHECK);
    let vpath: RefCell<OptString> = RefCell::default();
    let options = [
        opt_string(b't', "", &type_, "type", "object type"),
        opt_bit(b'w', "", &flags, "write the object into the object database", INDEX_WRITE_OBJECT),
        opt_countup(0, "stdin", &hashstdin, "read the object from stdin"),
        opt_bool(0, "stdin-paths", &stdin_paths, "read file names from stdin"),
        opt_bool(0, "no-filters", &no_filters, "store file as is without filters"),
        opt_negbit(
            0,
            "literally",
            &flags,
            "just hash any random garbage to create corrupt objects for debugging Git",
            INDEX_FORMAT_CHECK,
        ),
        opt_string(0, "path", &vpath, "file", "process file as it were from this path"),
    ];
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);

    let mut nongit = 0;
    let prefix = if flags.get() & INDEX_WRITE_OBJECT != 0 {
        setup_git_directory(r)
    } else {
        setup_git_directory_gently(r, Some(&mut nongit))
    };
    if nongit != 0 && r.hash_algo_opt().is_none() {
        r.set_hash_algo(HashAlgo::Sha1);
    }
    let vpath = vpath.borrow().as_ref().map(|path| prefix_filename(prefix, path));

    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let mut errstr = None;
    if stdin_paths.get() {
        if hashstdin.get() != 0 {
            errstr = Some("Can't use --stdin-paths with --stdin");
        } else if argc != 0 {
            errstr = Some("Can't specify files with --stdin-paths");
        } else if vpath.is_some() {
            errstr = Some("Can't use --stdin-paths with --path");
        }
    } else {
        if hashstdin.get() > 1 {
            errstr = Some("Multiple --stdin arguments are not supported");
        }
        if vpath.is_some() && no_filters.get() {
            errstr = Some("Can't use --path with --no-filters");
        }
    }
    if let Some(errstr) = errstr {
        error!("{}", errstr);
        usage_with_options(USAGE, &options);
    }

    let (type_, flags) = (type_.borrow(), flags.get());
    let type_ = type_.as_deref().unwrap_or_default();
    if hashstdin.get() != 0 {
        hash_fd(0, type_, vpath.as_deref(), flags);
    }
    for arg in &args {
        let arg = prefix_filename(prefix, arg);
        let vpath = (!no_filters.get()).then_some(vpath.as_ref().unwrap_or(&arg).as_slice());
        hash_object(&arg, type_, vpath, flags);
    }
    if stdin_paths.get() {
        hash_stdin_paths(type_, no_filters.get(), flags);
    }
    0
}
