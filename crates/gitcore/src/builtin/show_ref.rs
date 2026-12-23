//! `git show-ref`. Ported from builtin/show-ref.c.

use crate::config::repo_config;
use crate::ctype::isspace;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::parse_options::*;
use crate::refs::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::string_list::StringList;
use crate::usage::{b, set_errno};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &[
    "git show-ref [--head] [-d | --dereference]
             [-s | --hash[=<n>]] [--abbrev[=<n>]] [--branches] [--tags]
             [--] [<pattern>...]",
    "git show-ref --verify [-q | --quiet] [-d | --dereference]
             [-s | --hash[=<n>]] [--abbrev[=<n>]]
             [--] [<ref>...]",
    "git show-ref --exclude-existing[=<pattern>]",
    "git show-ref --exists <ref>",
];

struct ShowOneOptions {
    quiet: bool,
    hash_only: bool,
    abbrev: i32,
    deref_tags: bool,
}

fn show_one(opts: &ShowOneOptions, ref_: &Reference<'_>) {
    let r = the_repository();
    if !r.objects().has_object(&ref_.oid, ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR) {
        die!("git show-ref: bad ref {} ({})", b(ref_.name), ref_.oid);
    }
    if opts.quiet {
        return;
    }
    let hex = repo_find_unique_abbrev(r, &ref_.oid, opts.abbrev);
    if opts.hash_only {
        printf!("{}\n", hex);
    } else {
        printf!("{} {}\n", hex, b(ref_.name));
    }
    if opts.deref_tags
        && let Some(peeled) = ref_.get_peeled_oid(r)
    {
        printf!("{} {}^{{}}\n", repo_find_unique_abbrev(r, &peeled, opts.abbrev), b(ref_.name));
    }
}

/// Whether the name is one of the patterns, or ends with one after a slash.
fn matches_patterns(name: &[u8], patterns: &[Vec<u8>]) -> bool {
    patterns.iter().any(|m| {
        name.strip_suffix(m.as_slice()).is_some_and(|rest| {
            // The empty pattern ends every name that ends with a slash.
            rest.is_empty() || rest.ends_with(b"/")
        })
    })
}

/// Reads a line like `fgets()` with a buffer of 1024 bytes.
fn fgets(buf: &mut Vec<u8>) -> bool {
    buf.clear();
    let mut stdin = stdin();
    while buf.len() < 1023 {
        let Some(c) = stdin.getc() else { break };
        buf.push(c);
        if c == b'\n' {
            break;
        }
    }
    !buf.is_empty()
}

/// Reads `^(?:<anything>\s)?<refname>(?:\^\{\})?$` from the standard input, and
///
/// 1. strips `^{}` at the end of line if any;
/// 2. ignores it if a pattern is provided and does not head-match refname;
/// 3. warns if refname is not a well-formed refname and skips it;
/// 4. ignores it if refname is a ref that exists in the local repository;
/// 5. otherwise outputs the line.
fn exclude_existing(pattern: Option<&[u8]>) -> i32 {
    let mut existing_refs = StringList::<()>::new();
    get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
        existing_refs.insert(ref_.name);
        0
    });
    let mut line = Vec::new();
    while fgets(&mut line) {
        let mut buf = line.split(|&c| c == 0).next().unwrap_or_default();
        buf = buf.strip_suffix(b"\n").unwrap_or(buf);
        buf = buf.strip_suffix(b"^{}").unwrap_or(buf);
        let ref_ = &buf[buf.iter().rposition(|&c| isspace(c)).map_or(0, |i| i + 1)..];
        if pattern.is_some_and(|pattern| !ref_.starts_with(pattern)) {
            continue;
        }
        if !check_refname_format(ref_, 0) {
            warning!("ref '{}' ignored", b(ref_));
            continue;
        }
        if !existing_refs.has_string(ref_) {
            printf!("{}\n", b(buf));
        }
    }
    0
}

fn verify(show_one_opts: &ShowOneOptions, refs: &[Vec<u8>]) -> i32 {
    if refs.is_empty() {
        die!("--verify requires a reference");
    }
    for name in refs {
        let oid = Some(name)
            .filter(|name| name.starts_with(b"refs/") || refname_is_safe(name))
            .and_then(|name| get_main_ref_store(the_repository()).read_ref(name));
        if let Some(oid) = oid {
            show_one(show_one_opts, &Reference { name, target: None, oid, peeled_oid: None, flags: 0 });
        } else if !show_one_opts.quiet {
            die!("'{}' - not a valid ref", b(name));
        } else {
            return 1;
        }
    }
    0
}

/// Checks whether the reference exists without resolving it: 2 if it does
/// not, 1 if the check failed.
pub(super) fn ref_exists(repo: &'static Repository, name: &[u8]) -> i32 {
    let mut oid = repo.hash_algo().null_oid();
    match get_main_ref_store(repo).read_raw_ref(name, &mut oid, &mut Vec::new(), &mut 0) {
        Ok(()) => 0,
        Err(libc::ENOENT | libc::EISDIR) => {
            error!("reference does not exist");
            2
        }
        Err(failure_errno) => {
            set_errno(failure_errno);
            error_errno!("failed to look up reference");
            1
        }
    }
}

fn exists(refs: &[Vec<u8>]) -> i32 {
    match refs {
        [] => die!("--exists requires a reference"),
        [name] => ref_exists(the_repository(), name),
        _ => die!("--exists requires exactly one reference"),
    }
}

pub fn cmd_show_ref(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let exclude_existing_pattern = RefCell::new(None);
    let show_head = Cell::new(false);
    let branches_only = Cell::new(false);
    let tags_only = Cell::new(false);
    let quiet = Cell::new(false);
    let hash_only = Cell::new(false);
    let abbrev = Cell::new(0);
    let deref_tags = Cell::new(false);
    let verify_refs = Cell::new(false);
    let check_exists = Cell::new(false);
    let options = [
        opt_bool(0, "tags", &tags_only, "only show tags (can be combined with --branches)"),
        opt_bool(0, "branches", &branches_only, "only show branches (can be combined with --tags)"),
        opt_hidden_bool(0, "heads", &branches_only, "deprecated synonym for --branches"),
        opt_bool(0, "exists", &check_exists, "check for reference existence without resolving"),
        opt_bool(0, "verify", &verify_refs, "stricter reference checking, requires exact ref path"),
        opt_hidden_bool(b'h', "", &show_head, "show the HEAD reference, even if it would be filtered out"),
        opt_bool(0, "head", &show_head, "show the HEAD reference, even if it would be filtered out"),
        opt_bool(b'd', "dereference", &deref_tags, "dereference tags into object IDs"),
        opt_callback(b's', "hash", "n", "only show SHA1 hash using <n> digits", |opt, arg, unset| {
            hash_only.set(true);
            // Use full length SHA1 if no argument.
            if arg.is_none() { 0 } else { parse_opt_abbrev_cb(&&abbrev, opt, arg, unset, DEFAULT_ABBREV.get()) }
        })
        .flags(PARSE_OPT_OPTARG),
        opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()),
        opt_quiet(&quiet, "do not print results to stdout (useful with --verify)"),
        opt_callback(
            0,
            "exclude-existing",
            "pattern",
            "show refs from stdin that aren't in local repository",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                *exclude_existing_pattern.borrow_mut() = Some(arg.map(<[u8]>::to_vec));
                0
            },
        )
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
    ];
    repo_config(Some(the_repository()), &mut git_default_config);
    parse_options(&mut args, prefix, &options, USAGE, 0);
    drop(options);
    let exclude_existing_pattern = exclude_existing_pattern.into_inner();
    die_for_incompatible_opts(&[
        (exclude_existing_pattern.is_some(), "--exclude-existing"),
        (verify_refs.get(), "--verify"),
        (check_exists.get(), "--exists"),
    ]);

    let show_one_opts = ShowOneOptions {
        quiet: quiet.get(),
        hash_only: hash_only.get(),
        abbrev: abbrev.get(),
        deref_tags: deref_tags.get(),
    };
    if let Some(pattern) = exclude_existing_pattern {
        return exclude_existing(pattern.as_deref());
    }
    if verify_refs.get() {
        return verify(&show_one_opts, &args);
    }
    if check_exists.get() {
        return exists(&args);
    }

    let mut found_match = false;
    let mut show_ref = |ref_: &Reference<'_>| {
        if show_head.get() && ref_.name == b"HEAD" || args.is_empty() || matches_patterns(ref_.name, &args) {
            found_match = true;
            show_one(&show_one_opts, ref_);
        }
        0
    };
    let refs = get_main_ref_store(the_repository());
    if show_head.get() {
        refs.head_ref(&mut show_ref);
    }
    if branches_only.get() || tags_only.get() {
        for (wanted, prefix) in [(branches_only.get(), &b"refs/heads/"[..]), (tags_only.get(), b"refs/tags/")] {
            if wanted {
                refs.for_each_ref_ext(
                    &RefsForEachRefOptions { prefix: Some(prefix), ..Default::default() },
                    &mut show_ref,
                );
            }
        }
    } else {
        refs.for_each_ref(&mut show_ref);
    }
    i32::from(!found_match)
}
