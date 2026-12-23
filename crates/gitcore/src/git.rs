//! The `git` command: global options, aliases and dispatch. Ported from git.c.

use crate::alias::{alias_lookup, list_aliases, split_cmdline};
use crate::builtin::{
    add, am, apply, archive, backfill, bisect, blame, branch, bugreport, bundle, cat_file, check_attr, check_ignore,
    check_mailmap, check_ref_format, checkout, checkout_index, checkout_worker, clean, clone, column, commit,
    commit_graph, commit_tree, config, count_objects, credential, credential_cache, credential_cache_daemon,
    credential_store, describe, diagnose, diff, diff_files, diff_index, diff_pairs, diff_tree, difftool, fast_export,
    fast_import, fetch, fetch_pack, fmt_merge_msg, for_each_ref, for_each_repo, fsck, fsmonitor_daemon, gc,
    get_tar_commit_id, grep, hash_object, help as help_cmd, hook, index_pack, init_db, interpret_trailers,
    last_modified, log, ls_files, ls_remote, ls_tree, mailinfo, mailsplit, merge, merge_base, merge_file, merge_index,
    merge_ours, merge_recursive, merge_tree, mktag, mktree, multi_pack_index, mv, name_rev, notes, pack_objects,
    pack_redundant, pack_refs, patch_id, prune, prune_packed, pull, push, range_diff, read_tree, rebase, receive_pack,
    reflog, refs, remote, remote_ext, remote_fd, repack, replace, replay, repo, rerere, reset, rev_list, rev_parse,
    revert, rm, send_pack, shortlog, show_branch, show_index, show_ref, sparse_checkout, stash, stripspace, submodule,
    submodule_helper, symbolic_ref, tag, unpack_file, unpack_objects, update_index, update_ref, update_server_info,
    upload_archive, upload_pack, url_parse, var, verify_commit, verify_pack, verify_tag, worktree, write_tree,
};
use crate::config::{git_config_push_env, git_config_push_parameter};
use crate::exec_cmd::{git_exec_path, git_set_exec_path, setup_path, system_path};
use crate::help::{self, Cmdnames};
use crate::pager::{check_pager_config, pager_in_use, setup_pager};
use crate::precompose_utf8::precompose_argv_prefix;
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::setup::{
    FORCE_BARE_REPOSITORY, have_repository, setup_git_directory, setup_git_directory_gently, setup_work_tree,
};
use crate::stdio::{self, puts, stdout};
use crate::string_list::StringList;
use crate::usage::{b, errno, set_errno, strerror};
use crate::wrapper::{chdir, close, fstat, getenv, setenv, xgetcwd};
use crate::{trace, trace2};
use std::cell::Cell;

const RUN_SETUP: u32 = 1 << 0;
const RUN_SETUP_GENTLY: u32 = 1 << 1;
const USE_PAGER: u32 = 1 << 2;
/// require working tree to be present -- anything uses this needs
/// RUN_SETUP for reading from the configuration file.
const NEED_WORK_TREE: u32 = 1 << 3;
const DELAY_PAGER_CONFIG: u32 = 1 << 4;
/// parse-options is not used
const NO_PARSEOPT: u32 = 1 << 5;
const DEPRECATED: u32 = 1 << 6;
/// a script in C, so it is not listed as a builtin
const SCRIPT: u32 = 1 << 7;

/// A command: the arguments with the command name first, the prefix, and the
/// repository if there is one.
pub type BuiltinFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, Option<&'static Repository>) -> i32;

struct CmdStruct {
    cmd: &'static str,
    /// `None` if the command has not been ported.
    func: Option<BuiltinFn>,
    option: u32,
}

const fn cmd(cmd: &'static str, func: Option<BuiltinFn>, option: u32) -> CmdStruct {
    CmdStruct { cmd, func, option }
}

pub const GIT_USAGE_STRING: &str = "git [-v | --version] [-h | --help] [-C <path>] [-c <name>=<value>]
           [--exec-path[=<path>]] [--html-path] [--man-path] [--info-path]
           [-p | --paginate | -P | --no-pager] [--no-replace-objects] [--no-lazy-fetch]
           [--no-optional-locks] [--no-advice] [--bare] [--git-dir=<path>]
           [--work-tree=<path>] [--namespace=<name>] [--config-env=<name>=<envvar>]
           <command> [<args>]";

pub const GIT_MORE_INFO_STRING: &str = "'git help -a' and 'git help -g' list available subcommands and some
concept guides. See 'git help <command>' or 'git help <concept>'
to read about a specific subcommand or concept.
See 'git help git' for an overview of the system.";

thread_local! {
    static USE_PAGER_CHOICE: Cell<Option<bool>> = const { Cell::new(None) };
}

fn exclude_helpers_from_list(list: &mut StringList) {
    let mut i = 0;
    while let Some(item) = list.iter().nth(i) {
        if item.string.windows(2).any(|w| w == b"--") {
            list.unsorted_delete_item(i);
        } else {
            i += 1;
        }
    }
}

fn list_cmds(spec: &[u8]) -> i32 {
    let mut list = StringList::new();
    // Set up the repository so we can pick up any repo-level config (like
    // completion.commands).
    setup_git_directory_gently(the_repository(), Some(&mut 0));
    for token in spec.split(|&c| c == b',').filter(|t| !t.is_empty()) {
        match token {
            b"builtins" => list_builtins(&mut list, 0, 0),
            b"main" => help::list_all_main_cmds(&mut list),
            b"others" => help::list_all_other_cmds(&mut list),
            b"nohelpers" => exclude_helpers_from_list(&mut list),
            b"alias" => {
                let mut aliases = StringList::new();
                list_aliases(&mut aliases);
                for name in aliases.strings() {
                    list.append(name);
                }
            }
            b"config" => {
                let configured = the_repository().config_get_string_tmp("completion.commands");
                help::list_cmds_by_config(&mut list, configured.as_deref());
            }
            b"deprecated" => list_builtins(&mut list, DEPRECATED, 0),
            _ => match token.strip_prefix(b"list-") {
                Some(category) if !category.is_empty() => help::list_cmds_by_category(&mut list, category),
                _ => die!("unsupported command listing type '{}'", b(token)),
            },
        }
    }
    list.strings().for_each(puts);
    0
}

fn commit_pager_choice() {
    match USE_PAGER_CHOICE.get() {
        Some(false) => setenv("GIT_PAGER", b"cat"),
        Some(true) => setup_pager(the_repository()),
        None => {}
    }
}

pub fn setup_auto_pager(cmd: &str, def: bool) {
    if USE_PAGER_CHOICE.get().is_some() || pager_in_use() {
        return;
    }
    USE_PAGER_CHOICE.set(Some(check_pager_config(the_repository(), cmd.as_bytes()).unwrap_or(def)));
    commit_pager_choice();
}

/// Handles the options before the command and removes them from `argv`. Returns
/// whether they changed the environment.
fn handle_options(argv: &mut Vec<Vec<u8>>) -> bool {
    let mut envchanged = false;
    let mut args = std::mem::take(argv).into_iter().peekable();
    let query = |path: &[u8]| -> ! {
        puts(path);
        trace2::cmd_name("_query_");
        stdio::exit(0)
    };
    let missing = |what: &str| -> ! {
        eprintf!("{}\n", what);
        usagef!("{}", GIT_USAGE_STRING)
    };
    let missing_directory = |option: &str| -> ! { missing(&format!("no directory given for '{option}' option")) };
    while let Some(arg) = args.next_if(|a| {
        // For legacy reasons, the "version" and "help" commands can be written
        // with "--" prepended to make them look like flags.
        a.first() == Some(&b'-') && !matches!(&a[..], b"--help" | b"-h" | b"--version" | b"-v")
    }) {
        let mut export = |name: &str, value: &[u8]| {
            setenv(name, value);
            envchanged = true;
        };
        // Options of the form --name=value
        let split = arg.iter().position(|&c| c == b'=').filter(|_| arg.starts_with(b"--"));
        if let Some(eq) = split {
            let value = &arg[eq + 1..];
            match &arg[..eq] {
                b"--exec-path" => git_set_exec_path(value),
                b"--git-dir" => export("GIT_DIR", value),
                b"--namespace" => export("GIT_NAMESPACE", value),
                b"--work-tree" => export("GIT_WORK_TREE", value),
                b"--config-env" => git_config_push_env(value),
                b"--list-cmds" => {
                    trace2::cmd_name("_query_");
                    if value == b"parseopt" {
                        let mut list = StringList::new();
                        list_builtins(&mut list, 0, NO_PARSEOPT);
                        for name in list.strings() {
                            printf!("{} ", b(name));
                        }
                        stdio::exit(0);
                    }
                    stdio::exit(list_cmds(value));
                }
                // attr.c reads the variable.
                b"--attr-source" => export("GIT_ATTR_SOURCE", value),
                name if name.starts_with(b"--exec-path") => query(&git_exec_path()),
                _ => missing(&format!("unknown option: {}", b(&arg))),
            }
            continue;
        }
        match &arg[..] {
            b"--exec-path" => query(&git_exec_path()),
            b"--html-path" => query(&system_path(b"share/doc/git-doc")),
            b"--man-path" => query(&system_path(b"share/man")),
            b"--info-path" => query(&system_path(b"share/info")),
            b"-p" | b"--paginate" => USE_PAGER_CHOICE.set(Some(true)),
            b"-P" | b"--no-pager" => {
                USE_PAGER_CHOICE.set(Some(false));
                envchanged = true;
            }
            b"--no-lazy-fetch" => {
                the_repository().fetch_if_missing.set(false);
                export("GIT_NO_LAZY_FETCH", b"1");
            }
            b"--no-replace-objects" => {
                disable_replace_refs();
                export("GIT_NO_REPLACE_OBJECTS", b"1");
            }
            b"--git-dir" => export("GIT_DIR", &args.next().unwrap_or_else(|| missing_directory("--git-dir"))),
            b"--namespace" => {
                let namespace = args.next().unwrap_or_else(|| missing("no namespace given for --namespace"));
                export("GIT_NAMESPACE", &namespace);
            }
            b"--work-tree" => {
                export("GIT_WORK_TREE", &args.next().unwrap_or_else(|| missing_directory("--work-tree")));
            }
            b"--bare" => {
                let cwd = xgetcwd();
                FORCE_BARE_REPOSITORY.set(true);
                if getenv("GIT_DIR").is_none() {
                    setenv("GIT_DIR", &cwd);
                }
                export("GIT_IMPLICIT_WORK_TREE", b"0");
            }
            b"-c" => {
                let text = args.next().unwrap_or_else(|| missing("-c expects a configuration string"));
                git_config_push_parameter(&text);
            }
            b"--config-env" => {
                let spec = args.next().unwrap_or_else(|| missing("no config key given for --config-env"));
                git_config_push_env(&spec);
            }
            b"--literal-pathspecs" => export("GIT_LITERAL_PATHSPECS", b"1"),
            b"--no-literal-pathspecs" => export("GIT_LITERAL_PATHSPECS", b"0"),
            b"--glob-pathspecs" => export("GIT_GLOB_PATHSPECS", b"1"),
            b"--noglob-pathspecs" => export("GIT_NOGLOB_PATHSPECS", b"1"),
            b"--icase-pathspecs" => export("GIT_ICASE_PATHSPECS", b"1"),
            b"--no-optional-locks" => export("GIT_OPTIONAL_LOCKS", b"0"),
            b"--shallow-file" => {
                let file = args.next().unwrap_or_else(|| missing("no file given for '--shallow-file' option"));
                export("GIT_SHALLOW_FILE", &file);
            }
            b"-C" => {
                let dir = args.next().unwrap_or_else(|| missing_directory("-C"));
                if !dir.is_empty() {
                    if chdir(&dir) != 0 {
                        die_errno!("cannot change to '{}'", b(&dir));
                    }
                    envchanged = true;
                }
            }
            b"--attr-source" => {
                let source = args.next().unwrap_or_else(|| missing("no attribute source given for --attr-source"));
                export("GIT_ATTR_SOURCE", &source);
            }
            b"--no-advice" => export("GIT_ADVICE", b"0"),
            _ => match arg.strip_prefix(b"--exec-path") {
                // Upstream takes anything that starts like this for the query.
                Some(_) => query(&git_exec_path()),
                None => missing(&format!("unknown option: {}", b(&arg))),
            },
        }
    }
    *argv = args.collect();
    envchanged
}

fn handle_alias(args: &mut Vec<Vec<u8>>, expanded_aliases: &mut Vec<Vec<u8>>) -> bool {
    let saved_errno = errno();
    let alias_command = args[0].clone();
    let Some(alias_string) = alias_lookup(&alias_command) else {
        set_errno(saved_errno);
        return false;
    };
    if args.len() == 2 && args[1] == b"-h" {
        eprintf!("'{}' is aliased to '{}'\n", b(&alias_command), b(&alias_string));
    }
    if let Some(shell_command) = alias_string.strip_prefix(b"!") {
        // Aliases expect GIT_PREFIX, GIT_DIR etc to be set
        setup_git_directory_gently(the_repository(), Some(&mut 0));
        commit_pager_choice();

        let mut child = ChildProcess { use_shell: true, clean_on_exit: true, ..ChildProcess::default() };
        child.wait_after_clean = true;
        child.trace2_child_class = Some("shell_alias");
        child.arg(shell_command).args(&args[1..]);
        trace2::cmd_alias(&alias_command, &child.args);
        trace2::cmd_name("_run_shell_alias_");

        let ret = run_command(&mut child);
        if ret >= 0 {
            // normal exit
            stdio::exit(ret);
        }
        die_errno!("while expanding alias '{}': '{}'", b(&alias_command), b(shell_command));
    }
    let mut new_argv =
        split_cmdline(&alias_string).unwrap_or_else(|e| die!("bad alias.{} string: {}", b(&alias_command), e));
    if handle_options(&mut new_argv) {
        die!(
            "alias '{}' changes environment variables.\nYou can use '!git' in the alias to do this",
            b(&alias_command)
        );
    }
    let Some(new_command) = new_argv.first() else { die!("empty alias for {}", b(&alias_command)) };
    if alias_command == *new_command {
        die!("recursive alias: {}", b(&alias_command));
    }

    expanded_aliases.push(alias_command.clone());
    if let Some(seen) = expanded_aliases.iter().position(|a| a == new_command) {
        let mut sb = Vec::new();
        for (i, item) in expanded_aliases.iter().enumerate() {
            addf!(sb, "\n  {}", b(item));
            if i == seen {
                sb.extend_from_slice(b" <==");
            } else if i == expanded_aliases.len() - 1 {
                sb.extend_from_slice(b" ==>");
            }
        }
        die!("alias loop detected: expansion of '{}' does not terminate:{}", b(&expanded_aliases[0]), b(&sb));
    }

    trace_argv_printf!(&new_argv, "trace: alias expansion: {} =>", b(&alias_command));
    trace2::cmd_alias(&alias_command, &new_argv);

    // Replace the alias with the new arguments.
    args.splice(..1, new_argv);
    set_errno(saved_errno);
    true
}

fn run_builtin(p: &CmdStruct, mut argv: Vec<Vec<u8>>, repo: &'static Repository) -> i32 {
    let Some(func) = p.func else { die!("not ported: git {}", p.cmd) };
    let mut run_setup = p.option & (RUN_SETUP | RUN_SETUP_GENTLY);
    let help = argv.len() == 2 && (argv[1] == b"-h" || argv[1] == b"--help-all");
    if help && run_setup & RUN_SETUP != 0 {
        // demote to GENTLY to allow 'git cmd -h' outside repo
        run_setup = RUN_SETUP_GENTLY;
    }

    let mut no_repo = 1;
    let prefix = if run_setup & RUN_SETUP != 0 {
        no_repo = 0;
        setup_git_directory(repo)
    } else if run_setup & RUN_SETUP_GENTLY != 0 {
        no_repo = 0;
        setup_git_directory_gently(repo, Some(&mut no_repo))
    } else {
        None
    };
    precompose_argv_prefix(&mut argv, None);
    if USE_PAGER_CHOICE.get().is_none() && run_setup != 0 && p.option & DELAY_PAGER_CONFIG == 0 {
        USE_PAGER_CHOICE.set(check_pager_config(repo, p.cmd.as_bytes()));
    }
    if USE_PAGER_CHOICE.get().is_none() && p.option & USE_PAGER != 0 {
        USE_PAGER_CHOICE.set(Some(true));
    }
    if run_setup != 0 && have_repository() {
        // get_git_dir() may set up repo, avoid that
        trace::repo_setup(repo);
    }
    commit_pager_choice();

    if !help && p.option & NEED_WORK_TREE != 0 {
        setup_work_tree(repo);
    }

    trace_argv_printf!(&argv, "trace: built-in: git");
    trace2::cmd_name(p.cmd);

    let status = func(argv, prefix, (no_repo == 0).then_some(repo));
    if status != 0 {
        return status;
    }

    // Somebody closed stdout?
    let Some(st) = fstat(1) else { return 0 };
    // Ignore write errors for pipes and sockets..
    if matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK) {
        return 0;
    }

    // Check for ENOSPC and EIO errors..
    if !stdio::flush_stdout() {
        die_errno!("write failure on standard output");
    }
    if stdout().error() {
        die!("unknown write failure on standard output");
    }
    if close(1) != 0 {
        die_errno!("close failed on standard output");
    }
    0
}

static COMMANDS: &[CmdStruct] = &[
    cmd("add", Some(add::cmd_add), RUN_SETUP | NEED_WORK_TREE),
    cmd("am", Some(am::cmd_am), RUN_SETUP | NEED_WORK_TREE),
    cmd("annotate", Some(blame::cmd_blame), RUN_SETUP),
    cmd("apply", Some(apply::cmd_apply), RUN_SETUP_GENTLY),
    cmd("archive", Some(archive::cmd_archive), RUN_SETUP_GENTLY),
    cmd("backfill", Some(backfill::cmd_backfill), RUN_SETUP),
    cmd("bisect", Some(bisect::cmd_bisect), RUN_SETUP),
    cmd("blame", Some(blame::cmd_blame), RUN_SETUP),
    cmd("branch", Some(branch::cmd_branch), RUN_SETUP | DELAY_PAGER_CONFIG),
    cmd("bugreport", Some(bugreport::cmd_bugreport), RUN_SETUP_GENTLY),
    cmd("bundle", Some(bundle::cmd_bundle), RUN_SETUP_GENTLY),
    cmd("cat-file", Some(cat_file::cmd_cat_file), RUN_SETUP),
    cmd("check-attr", Some(check_attr::cmd_check_attr), RUN_SETUP),
    cmd("check-ignore", Some(check_ignore::cmd_check_ignore), RUN_SETUP | NEED_WORK_TREE),
    cmd("check-mailmap", Some(check_mailmap::cmd_check_mailmap), RUN_SETUP),
    cmd("check-ref-format", Some(check_ref_format::cmd_check_ref_format), NO_PARSEOPT),
    cmd("checkout", Some(checkout::cmd_checkout), RUN_SETUP | NEED_WORK_TREE),
    cmd("checkout--worker", Some(checkout_worker::cmd_checkout_worker), RUN_SETUP | NEED_WORK_TREE),
    cmd("checkout-index", Some(checkout_index::cmd_checkout_index), RUN_SETUP | NEED_WORK_TREE),
    cmd("cherry", Some(log::cmd_cherry), RUN_SETUP),
    cmd("cherry-pick", Some(revert::cmd_cherry_pick), RUN_SETUP | NEED_WORK_TREE),
    cmd("clean", Some(clean::cmd_clean), RUN_SETUP | NEED_WORK_TREE),
    cmd("clone", Some(clone::cmd_clone), 0),
    cmd("column", Some(column::cmd_column), RUN_SETUP_GENTLY),
    cmd("commit", Some(commit::cmd_commit), RUN_SETUP | NEED_WORK_TREE),
    cmd("commit-graph", Some(commit_graph::cmd_commit_graph), RUN_SETUP),
    cmd("commit-tree", Some(commit_tree::cmd_commit_tree), RUN_SETUP),
    cmd("config", Some(config::cmd_config), RUN_SETUP_GENTLY | DELAY_PAGER_CONFIG),
    cmd("count-objects", Some(count_objects::cmd_count_objects), RUN_SETUP),
    cmd("credential", Some(credential::cmd_credential), RUN_SETUP_GENTLY | NO_PARSEOPT),
    cmd("credential-cache", Some(credential_cache::cmd_credential_cache), 0),
    cmd("credential-cache--daemon", Some(credential_cache_daemon::cmd_credential_cache_daemon), 0),
    cmd("credential-store", Some(credential_store::cmd_credential_store), 0),
    cmd("describe", Some(describe::cmd_describe), RUN_SETUP),
    cmd("diagnose", Some(diagnose::cmd_diagnose), RUN_SETUP_GENTLY),
    cmd("diff", Some(diff::cmd_diff), NO_PARSEOPT),
    cmd("diff-files", Some(diff_files::cmd_diff_files), RUN_SETUP | NEED_WORK_TREE | NO_PARSEOPT),
    cmd("diff-index", Some(diff_index::cmd_diff_index), RUN_SETUP | NO_PARSEOPT),
    cmd("diff-pairs", Some(diff_pairs::cmd_diff_pairs), RUN_SETUP),
    cmd("diff-tree", Some(diff_tree::cmd_diff_tree), RUN_SETUP | NO_PARSEOPT),
    cmd("difftool", Some(difftool::cmd_difftool), RUN_SETUP_GENTLY),
    cmd("fast-export", Some(fast_export::cmd_fast_export), RUN_SETUP),
    cmd("fast-import", Some(fast_import::cmd_fast_import), RUN_SETUP),
    cmd("fetch", Some(fetch::cmd_fetch), RUN_SETUP),
    cmd("fetch-pack", Some(fetch_pack::cmd_fetch_pack), RUN_SETUP | NO_PARSEOPT),
    cmd("fmt-merge-msg", Some(fmt_merge_msg::cmd_fmt_merge_msg), RUN_SETUP),
    cmd("for-each-ref", Some(for_each_ref::cmd_for_each_ref), RUN_SETUP),
    cmd("for-each-repo", Some(for_each_repo::cmd_for_each_repo), RUN_SETUP_GENTLY),
    cmd("format-patch", Some(log::cmd_format_patch), RUN_SETUP),
    cmd("format-rev", Some(name_rev::cmd_format_rev), RUN_SETUP),
    cmd("fsck", Some(fsck::cmd_fsck), RUN_SETUP),
    cmd("fsck-objects", Some(fsck::cmd_fsck), RUN_SETUP),
    cmd("fsmonitor--daemon", Some(fsmonitor_daemon::cmd_fsmonitor_daemon), RUN_SETUP),
    cmd("gc", Some(gc::cmd_gc), RUN_SETUP),
    cmd("get-tar-commit-id", Some(get_tar_commit_id::cmd_get_tar_commit_id), NO_PARSEOPT),
    cmd("grep", Some(grep::cmd_grep), RUN_SETUP_GENTLY),
    cmd("hash-object", Some(hash_object::cmd_hash_object), 0),
    cmd("help", Some(help_cmd::cmd_help), 0),
    cmd("history", None, RUN_SETUP),
    cmd("hook", Some(hook::cmd_hook), RUN_SETUP_GENTLY),
    cmd("index-pack", Some(index_pack::cmd_index_pack), RUN_SETUP_GENTLY | NO_PARSEOPT),
    cmd("init", Some(init_db::cmd_init_db), 0),
    cmd("init-db", Some(init_db::cmd_init_db), 0),
    cmd("interpret-trailers", Some(interpret_trailers::cmd_interpret_trailers), RUN_SETUP_GENTLY),
    cmd("last-modified", Some(last_modified::cmd_last_modified), RUN_SETUP),
    cmd("log", Some(log::cmd_log), RUN_SETUP),
    cmd("ls-files", Some(ls_files::cmd_ls_files), RUN_SETUP),
    cmd("ls-remote", Some(ls_remote::cmd_ls_remote), RUN_SETUP_GENTLY),
    cmd("ls-tree", Some(ls_tree::cmd_ls_tree), RUN_SETUP),
    cmd("mailinfo", Some(mailinfo::cmd_mailinfo), RUN_SETUP_GENTLY),
    cmd("mailsplit", Some(mailsplit::cmd_mailsplit), NO_PARSEOPT),
    cmd("maintenance", Some(gc::cmd_maintenance), RUN_SETUP),
    cmd("merge", Some(merge::cmd_merge), RUN_SETUP | NEED_WORK_TREE),
    cmd("merge-base", Some(merge_base::cmd_merge_base), RUN_SETUP),
    cmd("merge-file", Some(merge_file::cmd_merge_file), RUN_SETUP_GENTLY),
    cmd("merge-index", Some(merge_index::cmd_merge_index), RUN_SETUP | NO_PARSEOPT),
    cmd("merge-ours", Some(merge_ours::cmd_merge_ours), RUN_SETUP | NO_PARSEOPT),
    cmd("merge-recursive", Some(merge_recursive::cmd_merge_recursive), RUN_SETUP | NEED_WORK_TREE | NO_PARSEOPT),
    cmd("merge-recursive-ours", Some(merge_recursive::cmd_merge_recursive), RUN_SETUP | NEED_WORK_TREE | NO_PARSEOPT),
    cmd("merge-recursive-theirs", Some(merge_recursive::cmd_merge_recursive), RUN_SETUP | NEED_WORK_TREE | NO_PARSEOPT),
    cmd("merge-subtree", Some(merge_recursive::cmd_merge_recursive), RUN_SETUP | NEED_WORK_TREE | NO_PARSEOPT),
    cmd("merge-tree", Some(merge_tree::cmd_merge_tree), RUN_SETUP),
    cmd("mktag", Some(mktag::cmd_mktag), RUN_SETUP),
    cmd("mktree", Some(mktree::cmd_mktree), RUN_SETUP),
    cmd("multi-pack-index", Some(multi_pack_index::cmd_multi_pack_index), RUN_SETUP),
    cmd("mv", Some(mv::cmd_mv), RUN_SETUP | NEED_WORK_TREE),
    cmd("name-rev", Some(name_rev::cmd_name_rev), RUN_SETUP),
    cmd("notes", Some(notes::cmd_notes), RUN_SETUP),
    cmd("pack-objects", Some(pack_objects::cmd_pack_objects), RUN_SETUP),
    cmd("pack-redundant", Some(pack_redundant::cmd_pack_redundant), RUN_SETUP | NO_PARSEOPT | DEPRECATED),
    cmd("pack-refs", Some(pack_refs::cmd_pack_refs), RUN_SETUP),
    cmd("patch-id", Some(patch_id::cmd_patch_id), RUN_SETUP_GENTLY),
    cmd("pickaxe", Some(blame::cmd_blame), RUN_SETUP),
    cmd("prune", Some(prune::cmd_prune), RUN_SETUP),
    cmd("prune-packed", Some(prune_packed::cmd_prune_packed), RUN_SETUP),
    cmd("pull", Some(pull::cmd_pull), RUN_SETUP | NEED_WORK_TREE),
    cmd("push", Some(push::cmd_push), RUN_SETUP),
    cmd("range-diff", Some(range_diff::cmd_range_diff), RUN_SETUP | USE_PAGER),
    cmd("read-tree", Some(read_tree::cmd_read_tree), RUN_SETUP),
    cmd("rebase", Some(rebase::cmd_rebase), RUN_SETUP | NEED_WORK_TREE),
    cmd("receive-pack", Some(receive_pack::cmd_receive_pack), 0),
    cmd("reflog", Some(reflog::cmd_reflog), RUN_SETUP),
    cmd("refs", Some(refs::cmd_refs), RUN_SETUP),
    cmd("remote", Some(remote::cmd_remote), RUN_SETUP),
    cmd("remote-ext", Some(remote_ext::cmd_remote_ext), NO_PARSEOPT),
    cmd("remote-fd", Some(remote_fd::cmd_remote_fd), NO_PARSEOPT),
    cmd("repack", Some(repack::cmd_repack), RUN_SETUP),
    cmd("replace", Some(replace::cmd_replace), RUN_SETUP),
    cmd("replay", Some(replay::cmd_replay), RUN_SETUP),
    cmd("repo", Some(repo::cmd_repo), RUN_SETUP),
    cmd("rerere", Some(rerere::cmd_rerere), RUN_SETUP),
    cmd("reset", Some(reset::cmd_reset), RUN_SETUP),
    cmd("restore", Some(checkout::cmd_restore), RUN_SETUP | NEED_WORK_TREE),
    cmd("rev-list", Some(rev_list::cmd_rev_list), RUN_SETUP | NO_PARSEOPT),
    cmd("rev-parse", Some(rev_parse::cmd_rev_parse), NO_PARSEOPT),
    cmd("revert", Some(revert::cmd_revert), RUN_SETUP | NEED_WORK_TREE),
    cmd("rm", Some(rm::cmd_rm), RUN_SETUP),
    cmd("send-pack", Some(send_pack::cmd_send_pack), RUN_SETUP),
    cmd("shortlog", Some(shortlog::cmd_shortlog), RUN_SETUP_GENTLY | USE_PAGER),
    cmd("show", Some(log::cmd_show), RUN_SETUP),
    cmd("show-branch", Some(show_branch::cmd_show_branch), RUN_SETUP),
    cmd("show-index", Some(show_index::cmd_show_index), RUN_SETUP_GENTLY),
    cmd("show-ref", Some(show_ref::cmd_show_ref), RUN_SETUP),
    cmd("sparse-checkout", Some(sparse_checkout::cmd_sparse_checkout), RUN_SETUP),
    cmd("stage", Some(add::cmd_add), RUN_SETUP | NEED_WORK_TREE),
    cmd("stash", Some(stash::cmd_stash), RUN_SETUP | NEED_WORK_TREE),
    cmd("status", Some(commit::cmd_status), RUN_SETUP | NEED_WORK_TREE),
    cmd("stripspace", Some(stripspace::cmd_stripspace), 0),
    cmd("submodule--helper", Some(submodule_helper::cmd_submodule_helper), RUN_SETUP),
    cmd("switch", Some(checkout::cmd_switch), RUN_SETUP | NEED_WORK_TREE),
    cmd("submodule", Some(submodule::cmd_submodule), SCRIPT),
    cmd("symbolic-ref", Some(symbolic_ref::cmd_symbolic_ref), RUN_SETUP),
    cmd("tag", Some(tag::cmd_tag), RUN_SETUP | DELAY_PAGER_CONFIG),
    cmd("unpack-file", Some(unpack_file::cmd_unpack_file), RUN_SETUP | NO_PARSEOPT),
    cmd("unpack-objects", Some(unpack_objects::cmd_unpack_objects), RUN_SETUP | NO_PARSEOPT),
    cmd("update-index", Some(update_index::cmd_update_index), RUN_SETUP),
    cmd("update-ref", Some(update_ref::cmd_update_ref), RUN_SETUP),
    cmd("update-server-info", Some(update_server_info::cmd_update_server_info), RUN_SETUP),
    cmd("upload-archive", Some(upload_archive::cmd_upload_archive), NO_PARSEOPT),
    cmd("upload-archive--writer", Some(upload_archive::cmd_upload_archive_writer), NO_PARSEOPT),
    cmd("upload-pack", Some(upload_pack::cmd_upload_pack), 0),
    cmd("url-parse", Some(url_parse::cmd_url_parse), 0),
    cmd("var", Some(var::cmd_var), RUN_SETUP_GENTLY),
    cmd("verify-commit", Some(verify_commit::cmd_verify_commit), RUN_SETUP),
    cmd("verify-pack", Some(verify_pack::cmd_verify_pack), 0),
    cmd("verify-tag", Some(verify_tag::cmd_verify_tag), RUN_SETUP),
    cmd("version", Some(help::cmd_version), 0),
    cmd("whatchanged", Some(log::cmd_whatchanged), RUN_SETUP | DEPRECATED),
    cmd("worktree", Some(worktree::cmd_worktree), RUN_SETUP),
    cmd("write-tree", Some(write_tree::cmd_write_tree), RUN_SETUP),
];

fn get_builtin(s: &[u8]) -> Option<&'static CmdStruct> {
    COMMANDS.iter().find(|p| p.cmd.as_bytes() == s)
}

/// Calls the function of another builtin command.
pub fn call_builtin(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: &'static Repository) -> i32 {
    let Some(func) = get_builtin(&args[0]).and_then(|p| p.func) else {
        die!("not ported: git {}", b(&args[0]));
    };
    func(args, prefix, Some(repo))
}

pub fn is_builtin(s: &[u8]) -> bool {
    get_builtin(s).is_some()
}

fn list_builtins(out: &mut StringList, include_option: u32, exclude_option: u32) {
    if include_option != 0 && exclude_option != 0 {
        BUG!("'include_option' and 'exclude_option' are mutually exclusive");
    }
    for p in COMMANDS.iter().filter(|p| p.option & SCRIPT == 0) {
        if (include_option == 0 || p.option & include_option != 0) && p.option & exclude_option == 0 {
            out.append(p.cmd);
        }
    }
}

/// Adds the commands with a certain prefix, which is dropped from the names. It
/// has to start with `git-`.
pub fn load_builtin_commands(prefix: &[u8], cmds: &mut Cmdnames) {
    let Some(prefix) = prefix.strip_prefix(b"git-") else { BUG!("prefix '{}' must start with 'git-'", b(prefix)) };
    COMMANDS.iter().filter_map(|p| p.cmd.as_bytes().strip_prefix(prefix)).for_each(|name| cmds.add(name));
}

/// Returns only if the command is not built in.
fn handle_builtin(args: &mut Vec<Vec<u8>>) {
    // Turn "git cmd --help" into "git help --exclude-guides cmd"
    if args.get(1).is_some_and(|a| a == b"--help") {
        args.swap(0, 1);
        args[0] = b"help".to_vec();
        args.insert(2, b"--exclude-guides".to_vec());
    }
    if let Some(builtin) = get_builtin(&args[0]) {
        stdio::exit(run_builtin(builtin, std::mem::take(args), the_repository()));
    }
}

fn execv_dashed_external(argv: &[Vec<u8>]) {
    if USE_PAGER_CHOICE.get().is_none() && !is_builtin(&argv[0]) {
        USE_PAGER_CHOICE.set(check_pager_config(the_repository(), &argv[0]));
    }
    commit_pager_choice();

    let mut cmd = ChildProcess { clean_on_exit: true, wait_after_clean: true, ..ChildProcess::default() };
    cmd.arg(xstrfmt!("git-{}", b(&argv[0]))).args(&argv[1..]);
    cmd.silent_exec_failure = true;
    cmd.trace2_child_class = Some("dashed");
    trace2::cmd_name("_run_dashed_");

    // The code in run_command() logs trace2 child_start/child_exit
    // events, so we do not need to report exec/exec_result events here.
    trace_argv_printf!(&cmd.args, "trace: exec:");

    // If we fail because the command is not found, it is
    // OK to return. Otherwise, we just pass along the status code,
    // or our usual generic code if we were not even able to exec
    // the program.
    let status = run_command(&mut cmd);
    if status >= 0 {
        stdio::exit(status);
    } else if errno() != libc::ENOENT {
        stdio::exit(128);
    }
}

/// Returns whether an alias was expanded.
fn run_argv(args: &mut Vec<Vec<u8>>) -> bool {
    let mut done_alias = false;
    let mut expanded_aliases = Vec::new();
    loop {
        // Allow deprecated commands to be overridden by aliases. This
        // creates a seamless path forward for people who want to keep
        // using the name after it is gone, but want to skip the
        // deprecation complaint in the meantime.
        if get_builtin(&args[0]).is_some_and(|p| p.option & DEPRECATED != 0)
            && handle_alias(args, &mut expanded_aliases)
        {
            done_alias = true;
            continue;
        }
        // If we tried alias and futzed with our environment,
        // it no longer is safe to invoke builtins directly in
        // general.  We have to spawn them as dashed externals.
        if !done_alias {
            handle_builtin(args);
        } else if is_builtin(&args[0]) {
            // The current process is committed to launching a child process
            // and exiting. Note that the child will log the actual verb.
            trace2::cmd_name("_run_git_alias_");
            commit_pager_choice();

            let mut cmd = ChildProcess { clean_on_exit: true, wait_after_clean: true, ..ChildProcess::default() };
            cmd.arg("git").args(&*args);
            trace_argv_printf!(&cmd.args, "trace: exec:");
            cmd.silent_exec_failure = true;
            cmd.trace2_child_class = Some("git_alias");
            let err = run_command(&mut cmd);
            if err >= 0 || errno() != libc::ENOENT {
                stdio::exit(err);
            }
            die!("could not execute builtin {}", b(&args[0]));
        }

        // .. then try the external ones
        execv_dashed_external(args);

        // It could be an alias -- this works around the insanity
        // of overriding "git log" with "git show" by having
        // alias.log = show
        if !handle_alias(args, &mut expanded_aliases) {
            return done_alias;
        }
        done_alias = true;
    }
}

pub fn cmd_main(mut argv: Vec<Vec<u8>>) -> i32 {
    trace::command_performance(&argv);

    // "git-xxxx" is the same as "git xxxx", but we obviously:
    //
    //  - cannot take flags in between the "git" and the "xxxx".
    //  - cannot execute it externally (since it would just do
    //    the same thing over again)
    //
    // So we just directly call the builtin handler, and die if
    // that one cannot handle it.
    let name = argv.first().map_or(&b"git-help"[..], |a| a.rsplit(|&c| c == b'/').next().unwrap_or(a));
    if let Some(cmd) = name.strip_prefix(b"git-") {
        let cmd = cmd.to_vec();
        if argv.is_empty() {
            argv.push(Vec::new());
        }
        argv[0].clone_from(&cmd);
        handle_builtin(&mut argv);
        die!("cannot handle {} as a builtin", b(&cmd));
    }

    // Look for flags..
    argv.remove(0);
    handle_options(&mut argv);

    if argv.is_empty() {
        // The user didn't specify a command; give them help
        commit_pager_choice();
        printf!("usage: {}\n\n", GIT_USAGE_STRING);
        help::list_common_cmds_help();
        printf!("\n{}\n", GIT_MORE_INFO_STRING);
        stdio::exit(1);
    }

    match &argv[0][..] {
        b"--version" | b"-v" => argv[0] = b"version".to_vec(),
        b"--help" | b"-h" => argv[0] = b"help".to_vec(),
        _ => {}
    }
    let mut cmd = argv[0].clone();

    // We use PATH to find git commands, but we prepend some higher
    // precedence paths: the "--exec-path" option, the GIT_EXEC_PATH
    // environment, and the $(gitexecdir) from the Makefile at build
    // time.
    setup_path();

    let mut done_help = false;
    loop {
        let was_alias = run_argv(&mut argv);
        if errno() != libc::ENOENT {
            break;
        }
        if was_alias {
            eprintf!("expansion of alias '{}' failed; '{}' is not a git command\n", b(&cmd), b(&argv[0]));
            stdio::exit(1);
        }
        if done_help {
            break;
        }
        argv[0] = help::help_unknown_cmd(&cmd);
        cmd.clone_from(&argv[0]);
        done_help = true;
    }

    eprintf!("failed to run command '{}': {}\n", b(&cmd), strerror(errno()));
    1
}
