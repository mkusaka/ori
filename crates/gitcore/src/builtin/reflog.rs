//! `git reflog`. Ported from builtin/reflog.c.

use crate::builtin::log::cmd_log_reflog;
use crate::commit::SAVE_COMMIT_BUFFER;
use crate::config::repo_config;
use crate::date::parse_expiry_date;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::ident::{git_committer_info, git_ident_config};
use crate::parse_options::*;
use crate::reachable::mark_reachable_objects;
use crate::reflog::*;
use crate::refs::*;
use crate::repository::{Repository, the_repository};
use crate::revision::RevInfo;
use crate::stdio::puts;
use crate::string_list::StringList;
use crate::usage::b;
use crate::worktree::{get_worktrees, worktree_ref};
use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;

const SHOW_USAGE: &str = "git reflog [show] [<log-options>] [<ref>]";
const LIST_USAGE: &str = "git reflog list";
const EXISTS_USAGE: &str = "git reflog exists <ref>";
const WRITE_USAGE: &str = "git reflog write <ref> <old-oid> <new-oid> <message>";
const DELETE_USAGE: &str = "git reflog delete [--rewrite] [--updateref]
                  [--dry-run | -n] [--verbose] <ref>@{<specifier>}...";
const DROP_USAGE: &str = "git reflog drop [--all [--single-worktree] | <refs>...]";
const EXPIRE_USAGE: &str = "git reflog expire [--expire=<time>] [--expire-unreachable=<time>]
                  [--rewrite] [--updateref] [--stale-fix]
                  [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]";

type SubcommandFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &'static Repository) -> i32;

/// The names of all reflogs, as seen from the current worktree.
fn collect_reflogs(repo: &'static Repository, single_worktree: bool) -> StringList {
    let mut reflogs = StringList::new();
    for worktree in get_worktrees(repo).iter().filter(|wt| !single_worktree || wt.is_current) {
        get_worktree_ref_store(worktree).for_each_reflog(&mut |ref_| {
            // Avoid collecting the same shared ref multiple times because they
            // are available via all worktrees.
            if worktree.is_current || parse_worktree_ref(ref_).0 != RefWorktreeType::Shared {
                reflogs.append(worktree_ref(Some(worktree), ref_));
            }
            0
        });
    }
    reflogs
}

fn cmd_reflog_show(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let flags = PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT;
    parse_options(&mut args, prefix, &[], &[SHOW_USAGE], flags);
    cmd_log_reflog(args, prefix, Some(repo))
}

fn cmd_reflog_list(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    parse_options(&mut args, prefix, &[], &[LIST_USAGE], 0);
    if let Some(arg) = args.first() {
        return error!("{} does not accept arguments: '{}'", "list", b(arg));
    }
    get_main_ref_store(repo).for_each_reflog(&mut |refname| {
        puts(refname);
        0
    })
}

fn opt_dry_run_bit(flags: &Cell<u32>) -> Opt<'_> {
    opt_bit(b'n', "dry-run", flags, "do not actually prune any entries", EXPIRE_REFLOGS_DRY_RUN)
}

fn opt_rewrite(flags: &Cell<u32>) -> Opt<'_> {
    let help = "rewrite the old SHA1 with the new SHA1 of the entry that now precedes it";
    opt_bit(0, "rewrite", flags, help, EXPIRE_REFLOGS_REWRITE)
}

fn opt_updateref(flags: &Cell<u32>) -> Opt<'_> {
    let help = "update the reference to the value of the top reflog entry";
    opt_bit(0, "updateref", flags, help, EXPIRE_REFLOGS_UPDATE_REF)
}

fn expiry(opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> u64 {
    bug_on_opt_neg(unset);
    let arg = arg.unwrap_or_default();
    parse_expiry_date(arg).unwrap_or_else(|| die!("invalid timestamp '{}' given to '--{}'", b(arg), b(opt.long())))
}

fn cmd_reflog_expire(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let mut opts = ReflogExpireOptions::new(crate::date::time_now() as u64);
    repo_config(Some(repo), &mut |var, value, kvi| opts.config(var, value, kvi));
    SAVE_COMMIT_BUFFER.store(false, Ordering::Relaxed);

    let opts = RefCell::new(opts);
    let flags = Cell::new(0u32);
    let verbose = Cell::new(false);
    let do_all = Cell::new(false);
    let single_worktree = Cell::new(false);
    let stalefix = Cell::new(false);
    let options = [
        opt_dry_run_bit(&flags),
        opt_rewrite(&flags),
        opt_updateref(&flags),
        opt_bool(0, "verbose", &verbose, "print extra information on screen"),
        opt_callback(0, "expire", "timestamp", "prune entries older than the specified time", |opt, arg, unset| {
            let mut opts = opts.borrow_mut();
            opts.expire_total = expiry(opt, arg, unset);
            opts.explicit_expiry |= REFLOG_EXPIRE_TOTAL;
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_callback(
            0,
            "expire-unreachable",
            "timestamp",
            "prune entries older than <time> that are not reachable from the current tip of the branch",
            |opt, arg, unset| {
                let mut opts = opts.borrow_mut();
                opts.expire_unreachable = expiry(opt, arg, unset);
                opts.explicit_expiry |= REFLOG_EXPIRE_UNREACH;
                0
            },
        )
        .flags(PARSE_OPT_NONEG),
        opt_bool(0, "stale-fix", &stalefix, "prune any reflog entries that point to broken commits"),
        opt_bool(0, "all", &do_all, "process the reflogs of all references"),
        opt_bool(0, "single-worktree", &single_worktree, "limits processing to reflogs from the current worktree only"),
    ];
    parse_options(&mut args, prefix, &options, &[EXPIRE_USAGE], 0);
    drop(options);
    let mut opts = opts.into_inner();
    opts.stalefix = stalefix.get();

    // We can trust the commits and objects reachable from refs even in older
    // repository. We cannot trust what's reachable from reflog if the
    // repository was pruned with older git.
    if opts.stalefix {
        let mut revs = RevInfo::new(repo, prefix);
        revs.do_not_die_on_missing_objects = true;
        revs.ignore_missing = true;
        revs.ignore_missing_links = true;
        if verbose.get() {
            printf!(_("Marking reachable objects..."));
        }
        mark_reachable_objects(&mut revs, false, 0, None);
        if verbose.get() {
            printf!("\n");
        }
    }

    let expire = |refname: &[u8]| {
        let mut opts = opts.clone();
        opts.set_refname(refname);
        let dry_run = flags.get() & EXPIRE_REFLOGS_DRY_RUN != 0;
        get_main_ref_store(repo).reflog_expire(
            refname,
            flags.get(),
            &mut ExpireReflogPolicy::new(repo, opts, dry_run, verbose.get()),
        )
    };
    let mut status = 0;
    if do_all.get() {
        for refname in collect_reflogs(repo, single_worktree.get()).strings() {
            status |= expire(refname);
        }
    }
    for arg in &args {
        status |= match repo_dwim_log(repo, arg) {
            (_, Some((_, ref_))) => expire(&ref_),
            _ => error!("reflog could not be found: '{}'", b(arg)),
        };
    }
    status
}

fn cmd_reflog_delete(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let flags = Cell::new(0u32);
    let verbose = Cell::new(false);
    let options = [
        opt_dry_run_bit(&flags),
        opt_rewrite(&flags),
        opt_updateref(&flags),
        opt_bool(0, "verbose", &verbose, "print extra information on screen"),
    ];
    parse_options(&mut args, prefix, &options, &[DELETE_USAGE], 0);
    if args.is_empty() {
        return error!("no reflog specified to delete");
    }
    args.iter().fold(0, |status, arg| status | reflog_delete(repo, arg, flags.get(), verbose.get()))
}

fn cmd_reflog_exists(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    parse_options(&mut args, prefix, &[], &[EXISTS_USAGE], 0);
    let Some(refname) = args.first() else { usage_with_options(&[EXISTS_USAGE], &[]) };
    if !check_refname_format(refname, REFNAME_ALLOW_ONELEVEL) {
        die!("invalid ref format: {}", b(refname));
    }
    i32::from(!get_main_ref_store(repo).reflog_exists(refname))
}

fn cmd_reflog_drop(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let do_all = Cell::new(false);
    let single_worktree = Cell::new(false);
    let options = [
        opt_bool(0, "all", &do_all, "drop the reflogs of all references"),
        opt_bool(0, "single-worktree", &single_worktree, "drop reflogs from the current worktree only"),
    ];
    parse_options(&mut args, prefix, &options, &[DROP_USAGE], 0);
    if !args.is_empty() && do_all.get() {
        usagef!("references specified along with --all");
    }

    let mut ret = 0;
    if do_all.get() {
        for refname in collect_reflogs(repo, single_worktree.get()).strings() {
            ret |= get_main_ref_store(repo).delete_reflog(refname);
        }
        return ret;
    }
    for arg in &args {
        ret |= match repo_dwim_log(repo, arg) {
            (_, Some((_, ref_))) => get_main_ref_store(repo).delete_reflog(&ref_),
            _ => error!("reflog could not be found: '{}'", b(arg)),
        };
    }
    ret
}

fn cmd_reflog_write(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    repo_config(Some(repo), &mut |var, value, _| git_ident_config(var, value));
    parse_options(&mut args, prefix, &[], &[WRITE_USAGE], 0);
    let [ref_, old, new, message] = &args[..] else { usage_with_options(&[WRITE_USAGE], &[]) };
    if !is_root_ref(ref_) && !check_refname_format(ref_, 0) {
        die!("invalid reference name: {}", b(ref_));
    }
    let missing = |oid: &ObjectId| !oid.is_null() && !repo.objects().has_object(oid, 0);
    let Some(old_oid) = get_oid_hex(old, repo.hash_algo()) else { die!("invalid old object ID: '{}'", b(old)) };
    if missing(&old_oid) {
        die!("old object '{}' does not exist", b(old));
    }
    let Some(new_oid) = get_oid_hex(new, repo.hash_algo()) else { die!("invalid new object ID: '{}'", b(new)) };
    if missing(&new_oid) {
        die!("new object '{}' does not exist", b(new));
    }

    let mut err = Vec::new();
    let mut tx = get_main_ref_store(repo).transaction_begin(0);
    let committer = git_committer_info(0);
    if tx.update_reflog(ref_, &new_oid, &old_oid, &committer, message, 0, &mut err).is_err() {
        die!("cannot queue reflog update: {}", b(&err));
    }
    if tx.commit(&mut err).is_err() {
        die!("cannot commit reflog update: {}", b(&err));
    }
    0
}

pub fn cmd_reflog(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let usage = [SHOW_USAGE, LIST_USAGE, EXISTS_USAGE, WRITE_USAGE, DELETE_USAGE, DROP_USAGE, EXPIRE_USAGE];
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("show", &func, cmd_reflog_show as SubcommandFn),
        opt_subcommand("list", &func, cmd_reflog_list),
        opt_subcommand("exists", &func, cmd_reflog_exists),
        opt_subcommand("write", &func, cmd_reflog_write),
        opt_subcommand("delete", &func, cmd_reflog_delete),
        opt_subcommand("drop", &func, cmd_reflog_drop),
        opt_subcommand("expire", &func, cmd_reflog_expire),
    ];
    let flags =
        PARSE_OPT_SUBCOMMAND_OPTIONAL | PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT;
    parse_options(&mut args, prefix, &options, &usage, flags);
    let repo = repo.unwrap_or_else(the_repository);
    match func.get() {
        Some(func) => {
            args.remove(0);
            func(args, prefix, repo)
        }
        None => cmd_log_reflog(args, prefix, Some(repo)),
    }
}
