//! `git refs`. Ported from builtin/refs.c.

use super::show_ref::ref_exists;
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::fsck::{FsckOptions, FsckOptionsType, git_fsck_config};
use crate::hash::ObjectId;
use crate::object_name::{GET_OID_SKIP_AMBIGUITY_CHECK, repo_get_oid_with_flags};
use crate::pack_refs::pack_refs_core;
use crate::parse_options::*;
use crate::refs::*;
use crate::repository::{RefStorageFormat, Repository, the_repository};
use crate::usage::b;
use crate::worktree::get_worktrees_without_reading_head;
use std::cell::{Cell, RefCell};

const REFS_MIGRATE_USAGE: &str = "git refs migrate --ref-storage-format=<format> [--no-reflog] [--dry-run]";
const REFS_VERIFY_USAGE: &str = "git refs verify [--strict] [--verbose]";
const REFS_EXISTS_USAGE: &str = "git refs exists <ref>";
const REFS_OPTIMIZE_USAGE: &str = concat!("git refs optimize ", crate::pack_refs_opts!());
const REFS_CREATE_USAGE: &str = "git refs create [--message=<reason>] [--no-deref] [--create-reflog] <ref> <new-value>";
const REFS_DELETE_USAGE: &str = "git refs delete [--message=<reason>] [--no-deref] <ref> [<old-value>]";
const REFS_UPDATE_USAGE: &str =
    "git refs update [--message=<reason>] [--no-deref] [--create-reflog] <ref> <new-value> [<old-value>]";
const REFS_RENAME_USAGE: &str = "git refs rename [--message=<reason>] <old-ref> <new-ref>";
/// With `COMMON_USAGE_FOR_EACH_REF` of for-each-ref.h.
const REFS_LIST_USAGE: &str = "git refs list [--count=<count>] [--shell|--perl|--python|--tcl]
                         [(--sort=<key>)...] [--format=<format>]
                         [--include-root-refs] [--points-at=<object>]
                         [--merged[=<object>]] [--no-merged[=<object>]]
                         [--contains[=<object>]] [--no-contains[=<object>]]
                         [(--exclude=<pattern>)...] [--start-after=<marker>]
                         [ --stdin | (<pattern>...)]";

type SubcommandFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &'static Repository) -> i32;

fn cmd_refs_migrate(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let format_str: RefCell<OptString> = RefCell::default();
    let flags = Cell::new(0u32);
    let options = [
        opt_string(
            0,
            "ref-storage-format",
            &format_str,
            "format",
            "specify the reference storage format to convert to",
        )
        .flags(PARSE_OPT_NONEG),
        opt_alias(0, "ref-format", "ref-storage-format").flags(PARSE_OPT_HIDDEN),
        opt_bit(0, "dry-run", &flags, "perform a non-destructive dry-run", REPO_MIGRATE_REF_STORAGE_FORMAT_DRYRUN),
        opt_bit(
            0,
            "no-reflog",
            &flags,
            "drop reflogs entirely during the migration",
            REPO_MIGRATE_REF_STORAGE_FORMAT_SKIP_REFLOG,
        ),
    ];
    parse_options(&mut args, prefix, &options, &[REFS_MIGRATE_USAGE], 0);
    if !args.is_empty() {
        usagef!("too many arguments");
    }
    let format_str = format_str.borrow();
    let Some(format_str) = &*format_str else { usagef!("missing --ref-storage-format=<format>") };

    let Some(format) = RefStorageFormat::by_name(format_str) else {
        return error!("unknown ref storage format '{}'", b(format_str));
    };
    if repo.ref_storage_format.get() == format {
        return error!("repository already uses '{}' format", format.name());
    }
    let mut errbuf = Vec::new();
    if repo_migrate_ref_storage_format(repo, format, flags.get(), &mut errbuf) < 0 {
        return error!("{}", b(&errbuf));
    }
    0
}

fn cmd_refs_verify(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let verbose = Cell::new(false);
    let strict = Cell::new(false);
    let options =
        [opt_bool(0, "verbose", &verbose, "be verbose"), opt_bool(0, "strict", &strict, "enable strict checking")];
    parse_options(&mut args, prefix, &options, &[REFS_VERIFY_USAGE], 0);
    if !args.is_empty() {
        usagef!("'git refs verify' takes no arguments");
    }
    drop(options);

    let mut fsck_refs_options = FsckOptions::new(repo, FsckOptionsType::Refs);
    fsck_refs_options.verbose = verbose.get();
    fsck_refs_options.strict = strict.get();
    repo_config(Some(repo), &mut |var, value, kvi| git_fsck_config(&mut fsck_refs_options, var, value, kvi));
    get_worktrees_without_reading_head(repo)
        .iter()
        .fold(0, |ret, wt| ret | get_worktree_ref_store(wt).fsck(&mut fsck_refs_options, wt))
}

/// `for_each_ref_core()` needs ref-filter.c.
fn cmd_refs_list(_args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: &'static Repository) -> i32 {
    die!("not ported: git refs list");
}

fn cmd_refs_exists(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    parse_options(&mut args, prefix, &[], &[REFS_EXISTS_USAGE], 0);
    let [name] = &args[..] else { die!("'git refs exists' requires a reference") };
    ref_exists(repo, name)
}

fn cmd_refs_optimize(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    pack_refs_core(args, prefix, repo, &[REFS_OPTIMIZE_USAGE])
}

/// The options of the commands that write references.
#[derive(Default)]
struct WriteOptions {
    message: RefCell<OptString>,
    flags: Cell<u32>,
}

impl WriteOptions {
    fn message(&self) -> Opt<'_> {
        opt_string(0, "message", &self.message, "reason", "reason of the update")
    }

    fn no_deref(&self) -> Opt<'_> {
        opt_bit(0, "no-deref", &self.flags, "update <refname> not the one it points to", REF_NO_DEREF)
    }

    fn create_reflog(&self) -> Opt<'_> {
        opt_bit(0, "create-reflog", &self.flags, "create a reflog", REF_FORCE_CREATE_REFLOG)
    }

    /// Checks the message and reads the configuration.
    fn finish(self, repo: &'static Repository) -> (Option<Vec<u8>>, u32) {
        let message = self.message.into_inner();
        if message.as_ref().is_some_and(Vec::is_empty) {
            die!("refusing to perform update with empty message");
        }
        repo_config(Some(repo), &mut git_default_config);
        (message, self.flags.get())
    }
}

fn get_oid(repo: &'static Repository, name: &[u8]) -> Option<ObjectId> {
    repo_get_oid_with_flags(repo, name, GET_OID_SKIP_AMBIGUITY_CHECK).ok()
}

fn cmd_refs_create(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let opts = WriteOptions::default();
    let options = [opts.message(), opts.no_deref(), opts.create_reflog()];
    parse_options(&mut args, prefix, &options, &[REFS_CREATE_USAGE], 0);
    drop(options);
    let [refname, value] = &args[..] else { usagef!("create requires reference name and an object ID") };
    let (message, flags) = opts.finish(repo);
    let Some(newoid) = get_oid(repo, value) else { die!("invalid object ID: '{}'", b(value)) };
    if newoid.is_null() {
        die!("cannot create reference with null new object ID");
    }
    let null = repo.hash_algo().null_oid();
    let refs = get_main_ref_store(repo);
    refs.update_ref(message.as_deref(), refname, &newoid, Some(&null), flags, ActionOnErr::Msg).abs()
}

fn cmd_refs_delete(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let opts = WriteOptions::default();
    let options = [opts.message(), opts.no_deref()];
    parse_options(&mut args, prefix, &options, &[REFS_DELETE_USAGE], 0);
    drop(options);
    let (refname, value) = match &args[..] {
        [refname] => (refname, None),
        [refname, value] => (refname, Some(value)),
        _ => usagef!("delete requires reference name and an optional old object ID"),
    };
    let (message, flags) = opts.finish(repo);
    let oldoid = value.map(|value| {
        let Some(oid) = get_oid(repo, value) else { die!("invalid old object ID: '{}'", b(value)) };
        if oid.is_null() {
            die!("cannot delete reference with null old object ID");
        }
        oid
    });
    get_main_ref_store(repo).delete_ref(message.as_deref(), refname, oldoid.as_ref(), flags).abs()
}

fn cmd_refs_update(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let opts = WriteOptions::default();
    let options = [opts.message(), opts.no_deref(), opts.create_reflog()];
    parse_options(&mut args, prefix, &options, &[REFS_UPDATE_USAGE], 0);
    drop(options);
    let (refname, new, old) = match &args[..] {
        [refname, new] => (refname, new, None),
        [refname, new, old] => (refname, new, Some(old)),
        _ => usagef!("update requires reference name, new value and an optional old value"),
    };
    let (message, flags) = opts.finish(repo);
    let Some(newoid) = get_oid(repo, new) else { die!("invalid new object ID: '{}'", b(new)) };
    let oldoid = old.map(|old| get_oid(repo, old).unwrap_or_else(|| die!("invalid old object ID: '{}'", b(old))));
    let refs = get_main_ref_store(repo);
    refs.update_ref(message.as_deref(), refname, &newoid, oldoid.as_ref(), flags, ActionOnErr::Msg).abs()
}

fn cmd_refs_rename(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let opts = WriteOptions::default();
    let options = [opts.message()];
    parse_options(&mut args, prefix, &options, &[REFS_RENAME_USAGE], 0);
    drop(options);
    let [oldref, newref] = &args[..] else { usagef!("rename requires old and new reference name") };
    let (message, _) = opts.finish(repo);
    for name in [oldref, newref] {
        if !check_refname_format(name, 0) {
            die!("invalid ref format: '{}'", b(name));
        }
    }
    let refs = get_main_ref_store(repo);
    if !refs.ref_exists(oldref) {
        die!("reference does not exist: '{}'", b(oldref));
    }
    if refs.ref_exists(newref) {
        die!("reference already exists: '{}'", b(newref));
    }
    let ret = refs.rename_ref(oldref, newref, message.as_deref());
    if ret < 0 { 1 } else { ret }
}

pub fn cmd_refs(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let usage = [
        REFS_MIGRATE_USAGE,
        REFS_VERIFY_USAGE,
        REFS_OPTIMIZE_USAGE,
        REFS_LIST_USAGE,
        REFS_EXISTS_USAGE,
        REFS_CREATE_USAGE,
        REFS_DELETE_USAGE,
        REFS_UPDATE_USAGE,
        REFS_RENAME_USAGE,
    ];
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let subcommand =
        |name: &'static str, f: SubcommandFn, help: &'static str| opt_subcommand_f(name, &func, f, help, 0);
    let options = [
        opt_group("Reference database"),
        subcommand("migrate", cmd_refs_migrate, "migrate the reference database to a different format"),
        subcommand("verify", cmd_refs_verify, "verify the consistency of the reference database"),
        subcommand("optimize", cmd_refs_optimize, "optimize the reference database"),
        opt_group("Reading references"),
        subcommand("list", cmd_refs_list, "list references"),
        subcommand("exists", cmd_refs_exists, "check whether a reference exists"),
        opt_group("Writing references"),
        subcommand("create", cmd_refs_create, "create a new reference"),
        subcommand("delete", cmd_refs_delete, "delete a reference"),
        subcommand("update", cmd_refs_update, "update an existing reference"),
        subcommand("rename", cmd_refs_rename, "rename a reference"),
    ];
    parse_options(&mut args, prefix, &options, &usage, 0);
    let Some(func) = func.get() else { BUG!("no subcommand") };
    func(args, prefix, repo.unwrap_or_else(the_repository))
}
