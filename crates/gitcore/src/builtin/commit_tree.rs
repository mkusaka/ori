//! `git commit-tree`. Ported from builtin/commit-tree.c.
//
// Copyright (C) Linus Torvalds, 2005

use crate::alloc::CommitRef;
use crate::commit::{commit_tree, list_from, lookup_commit};
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::object::ObjectType;
use crate::object_name::{repo_get_oid_commit, repo_get_oid_tree};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{close, xopen};
use std::cell::RefCell;

const USAGE: &[&str] = &[
    "git commit-tree <tree> [(-p <parent>)...]",
    "git commit-tree [(-p <parent>)...] [-S[<keyid>]] [(-m <message>)...]\n                [(-F <file>)...] <tree>",
];

fn new_parent(parent: CommitRef, parents: &mut Vec<CommitRef>) {
    if parents.contains(&parent) {
        error!("duplicate parent {} ignored", parent.object.oid);
        return;
    }
    parents.push(parent);
}

pub fn cmd_commit_tree(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let parents: RefCell<Vec<CommitRef>> = RefCell::default();
    let buffer: RefCell<Vec<u8>> = RefCell::default();
    let sign_commit: RefCell<OptString> = RefCell::default();
    let options = [
        opt_callback(b'p', "", "parent", "id of a parent commit object", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            let Some(oid) = repo_get_oid_commit(r, arg) else { die!("not a valid object name {}", b(arg)) };
            r.objects().assert_oid_type(&oid, ObjectType::Commit);
            // Its type was just checked.
            let parent = lookup_commit(r, &oid).unwrap_or_else(|| die!("not a valid object name {}", b(arg)));
            new_parent(parent, &mut parents.borrow_mut());
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'm', "", "message", "commit message", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            let mut buf = buffer.borrow_mut();
            if !buf.is_empty() {
                buf.push(b'\n');
            }
            buf.extend_from_slice(arg);
            strbuf::complete_line(&mut buf);
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(b'F', "", "file", "read commit log message from file", |_, arg, unset| {
            let arg = bug_on_opt_neg_noarg(unset, arg);
            let mut buf = buffer.borrow_mut();
            if !buf.is_empty() {
                buf.push(b'\n');
            }
            let fd = if arg == b"-" { 0 } else { xopen(arg, libc::O_RDONLY, 0) };
            if strbuf::read(&mut buf, fd, 0) < 0 {
                die_errno!("git commit-tree: failed to read '{}'", b(arg));
            }
            if fd != 0 && close(fd) != 0 {
                die_errno!("git commit-tree: failed to close '{}'", b(arg));
            }
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_string(b'S', "gpg-sign", &sign_commit, "key-id", "GPG sign commit").flags(PARSE_OPT_OPTARG).defval(""),
    ];

    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    show_usage_with_options_if_asked(&args, USAGE, &options);
    if parse_options(&mut args, prefix, &options, USAGE, 0) != 1 {
        die!("must give exactly one tree");
    }
    drop(options);

    let Some(tree_oid) = repo_get_oid_tree(r, &args[0]) else { die!("not a valid object name {}", b(&args[0])) };
    let mut buffer = buffer.into_inner();
    if buffer.is_empty() && strbuf::read(&mut buffer, 0, 0) < 0 {
        die_errno!("git commit-tree: failed to read");
    }

    let parents = list_from(parents.into_inner());
    let Some(oid) = commit_tree(&buffer, &tree_oid, parents, None, sign_commit.borrow().as_deref()) else { return 1 };
    printf!("{}\n", oid);
    0
}
