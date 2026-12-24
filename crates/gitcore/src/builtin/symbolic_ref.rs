//! `git symbolic-ref`. Ported from builtin/symbolic-ref.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::refs::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::puts;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git symbolic-ref [-m <reason>] <name> <ref>",
    "git symbolic-ref [-q] [--short] [--no-recurse] <name>",
    "git symbolic-ref --delete [-q] <name>",
];

fn check_symref(head: &[u8], quiet: bool, shorten: bool, recurse: bool, print: bool) -> i32 {
    let refs = get_main_ref_store(the_repository());
    let resolve_flags = if recurse { 0 } else { RESOLVE_REF_NO_RECURSE };
    let Ok(resolved) = refs.resolve_ref_unsafe(head, resolve_flags) else { die!(raw "No such ref: {}", b(head)) };
    if resolved.flags & REF_ISSYMREF == 0 {
        if !quiet {
            die!("ref {} is not a symbolic ref", b(head));
        }
        return 1;
    }
    if print {
        puts(if shorten { refs.shorten_unambiguous_ref(&resolved.name, false) } else { resolved.name });
    }
    0
}

pub fn cmd_symbolic_ref(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let quiet = Cell::new(false);
    let delete = Cell::new(false);
    let shorten = Cell::new(false);
    let recurse = Cell::new(true);
    let msg: RefCell<OptString> = RefCell::default();
    let options = [
        opt_quiet(&quiet, "suppress error message for non-symbolic (detached) refs"),
        opt_bool(b'd', "delete", &delete, "delete symbolic ref"),
        opt_bool(0, "short", &shorten, "shorten ref output"),
        opt_bool(0, "recurse", &recurse, "recursively dereference (default)"),
        opt_string(b'm', "", &msg, "reason", "reason of the update"),
    ];
    repo_config(Some(the_repository()), &mut git_default_config);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let msg = msg.borrow();
    if msg.as_ref().is_some_and(Vec::is_empty) {
        die!("Refusing to perform update with empty message");
    }

    let refs = get_main_ref_store(the_repository());
    if delete.get() {
        let [name] = &args[..] else { usage_with_options(USAGE, &options) };
        if check_symref(name, true, false, false, false) != 0 {
            die!("Cannot delete {}, not a symbolic ref", b(name));
        }
        if name == b"HEAD" {
            die!("deleting '{}' is not allowed", b(name));
        }
        return refs.delete_ref(None, name, None, REF_NO_DEREF);
    }

    match &args[..] {
        [name] => check_symref(name, quiet.get(), shorten.get(), recurse.get(), true),
        [name, target] => {
            if name == b"HEAD" && !target.starts_with(b"refs/") {
                die!("Refusing to point HEAD outside of refs/");
            }
            if !check_refname_format(target, REFNAME_ALLOW_ONELEVEL) {
                die!("Refusing to set '{}' to invalid ref '{}'", b(name), b(target));
            }
            i32::from(refs.update_symref(name, target, msg.as_deref()) != 0)
        }
        _ => usage_with_options(USAGE, &options),
    }
}
