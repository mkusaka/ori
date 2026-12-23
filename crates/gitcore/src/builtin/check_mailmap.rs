//! `git check-mailmap`. Ported from builtin/check-mailmap.c.

use crate::config::repo_config;
use crate::cstdlib::c_str;
use crate::environment::git_default_config;
use crate::ident::split_ident_line;
use crate::mailmap::Mailmap;
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use crate::usage::b;
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git check-mailmap [<options>] <contact>..."];

fn check_mailmap(mailmap: &Mailmap, contact: &[u8]) {
    let (mut name, mut mail) = split_ident_line(contact).map_or((&b""[..], contact), |ident| (ident.name, ident.mail));
    mailmap.map_user(&mut mail, &mut name);
    if !name.is_empty() {
        printf!("{} ", b(name));
    }
    printf!("<{}>\n", b(mail));
}

pub fn cmd_check_mailmap(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let use_stdin = Cell::new(false);
    let mailmap_file: RefCell<OptString> = RefCell::default();
    let mailmap_blob: RefCell<OptString> = RefCell::default();
    let options = [
        opt_bool(0, "stdin", &use_stdin, "also read contacts from stdin"),
        opt_filename(0, "mailmap-file", &mailmap_file, "read additional mailmap entries from file"),
        opt_string(0, "mailmap-blob", &mailmap_blob, "blob", "read additional mailmap entries from blob"),
    ];
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    if parse_options(&mut args, prefix, &options, USAGE, 0) == 0 && !use_stdin.get() {
        die!("no contacts specified");
    }

    let mut mailmap = Mailmap::default();
    mailmap.read(r);
    if let Some(blob) = &*mailmap_blob.borrow() {
        mailmap.read_blob(r, blob);
    }
    if let Some(file) = &*mailmap_file.borrow() {
        mailmap.read_file(file, 0);
    }

    for arg in &args {
        check_mailmap(&mailmap, arg);
    }
    maybe_flush_stdout_or_die("stdout");

    if use_stdin.get() {
        let mut buf = Vec::new();
        while strbuf::getdelim(&mut buf, &mut stdin(), b'\n') {
            check_mailmap(&mailmap, c_str(&buf));
            maybe_flush_stdout_or_die("stdout");
        }
    }
    0
}
