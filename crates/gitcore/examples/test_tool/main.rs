//! Rust counterpart of upstream's t/helper/test-tool for ported subsystems.

// Every command has the same signature, whether or not it edits `args`.
#![allow(clippy::ptr_arg)]

mod checks;
mod connection;
mod files;
mod hook;
mod index;
mod objects;
mod parse_options;
mod path_walk;
mod pkt_line;
mod progress;
mod refs;
mod run_command;
mod shallow;
mod simple_ipc;
mod submodule;
mod trace2;

use gitcore::string_list::StringList;
use gitcore::usage::b;
use gitcore::{die, eprintf, error, exec_cmd, help, procinfo, setup, stdio, strbuf};
use std::os::unix::ffi::OsStringExt;

type Cmd = fn(&mut Vec<Vec<u8>>) -> i32;

const CMDS: &[(&str, Cmd)] = &[
    ("add-files", checks::cmd_add_files),
    ("cache-tree", index::cmd_cache_tree),
    ("check-connected", connection::cmd_check_connected),
    ("check-mailmap", objects::cmd_check_mailmap),
    ("column-filter", cmd_column_filter),
    ("mapped-object", objects::cmd_mapped_object),
    ("dump-cache-tree", index::cmd_dump_cache_tree),
    ("dump-fsmonitor", index::cmd_dump_fsmonitor),
    ("dump-split-index", index::cmd_dump_split_index),
    ("early-scan-options", parse_options::cmd_early_scan_options),
    ("files", files::cmd_files),
    ("fsmonitor-client", index::cmd_fsmonitor_client),
    ("fork-point", objects::cmd_fork_point),
    ("fsck-names", checks::cmd_fsck_names),
    ("fsck-objects", checks::cmd_fsck_objects),
    ("get-oid-mb", objects::cmd_get_oid_mb),
    ("hash-object", checks::cmd_hash_object),
    ("help", cmd_help),
    ("hook", hook::cmd_hook),
    ("ingest-pack", checks::cmd_ingest_pack),
    ("init", refs::cmd_init),
    ("interpret-branch-name", objects::cmd_interpret_branch_name),
    ("lazy-init-name-hash", index::cmd_lazy_init_name_hash),
    ("mktag", checks::cmd_mktag),
    ("object-info", connection::cmd_object_info),
    ("overlay-tree", index::cmd_overlay_tree),
    ("pack-refs", refs::cmd_pack_refs),
    ("parse-options", parse_options::cmd_parse_options),
    ("parse-options-flags", parse_options::cmd_parse_options_flags),
    ("parse-subcommand", parse_options::cmd_parse_subcommand),
    ("path-walk", path_walk::cmd_path_walk),
    ("pkt-line", pkt_line::cmd_pkt_line),
    ("progress", progress::cmd_progress),
    ("promisor-remote", objects::cmd_promisor_remote),
    ("protocol-version", connection::cmd_protocol_version),
    ("read-cache", index::cmd_read_cache),
    ("ref-store", refs::cmd_ref_store),
    ("reflog", refs::cmd_reflog),
    ("refs", refs::cmd_refs),
    ("rev-parse", objects::cmd_rev_parse),
    ("run-command", run_command::cmd_run_command),
    ("scrap-cache-tree", index::cmd_scrap_cache_tree),
    ("shallow", shallow::cmd_shallow),
    ("simple-ipc", simple_ipc::cmd_simple_ipc),
    ("string-list", cmd_string_list),
    ("submodule", submodule::cmd_submodule),
    ("trace2", trace2::cmd_trace2),
    ("update-ref", refs::cmd_update_ref),
    ("worktree", refs::cmd_worktree),
    ("write-cache", index::cmd_write_cache),
];

/// `<colopts> <width> <indent> <padding>`: copies its input through the filter.
/// Ends with what each call returned, in and out of turn.
fn cmd_column_filter(args: &mut Vec<Vec<u8>>) -> i32 {
    use gitcore::column::{ColumnOptions, run_column_filter, stop_column_filter};
    let number = |i: usize| gitcore::cstdlib::atoi(&args[i]);
    let indent = Some(args[3].clone()).filter(|indent| !indent.is_empty());
    let opts = ColumnOptions { width: number(2), indent, padding: number(4), nl: None };
    let mut input = Vec::new();
    strbuf::read(&mut input, 0, 0);
    gitcore::printf!("before\n");
    let (first, second) = (run_column_filter(number(1) as u32, Some(&opts)), run_column_filter(0, None));
    stdio::stdout().write(&input);
    let (third, fourth) = (stop_column_filter(), stop_column_filter());
    gitcore::printf!("after {} {} {} {}\n", first, second, third, fourth);
    0
}

/// t/helper/test-string-list.c
fn cmd_string_list(args: &mut Vec<Vec<u8>>) -> i32 {
    if args.len() == 2 && args[1] == b"sort" {
        let mut sb = Vec::new();
        strbuf::read(&mut sb, 0, 0);
        if sb.last() == Some(&b'\n') {
            sb.pop();
        }
        let mut list: StringList = StringList::new();
        list.split(&sb, b"\n", None);
        list.sort();
        list.strings().for_each(stdio::puts);
        return 0;
    }
    let name = args.get(1).map_or(&b"(there was none)"[..], |a| a);
    eprintf!("{}: unknown function name: {}\n", b(&args[0]), b(name));
    1
}

/// Not in upstream's test-tool: the listings that `git help` prints.
fn cmd_help(args: &mut Vec<Vec<u8>>) -> i32 {
    let args: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
    match args[1..] {
        [b"common"] => help::list_common_cmds_help(),
        [b"guides"] => help::list_guides_help(),
        [b"user-interfaces"] => help::list_user_interfaces_help(),
        [b"developer-interfaces"] => help::list_developer_interfaces_help(),
        [b"all"] => help::list_all_cmds_help(None::<fn() -> _>, None::<fn() -> _>),
        [b"category", cat] => {
            let mut list = StringList::new();
            help::list_cmds_by_category(&mut list, cat);
            list.strings().for_each(stdio::puts);
        }
        _ => die!("unknown listing"),
    }
    0
}

/// init_git() of common-init.c, as far as the commands here need it.
fn init_git(argv: &[Vec<u8>]) {
    gitcore::trace2::initialize_clock();
    setup::sanitize_stdfds();
    // SAFETY: restores the default disposition before any thread exists.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    exec_cmd::git_resolve_executable_dir(&argv[0]);
    gitcore::repository::the_repository().initialize();
    gitcore::trace2::initialize();
    gitcore::trace2::cmd_start(argv);
    procinfo::collect_process_info(procinfo::ProcessInfoReason::Startup);
}

fn main() {
    let mut args: Vec<Vec<u8>> = std::env::args_os().map(OsStringExt::into_vec).collect();
    init_git(&args);
    gitcore::usage::set_bug_exit_code(99);
    args.remove(0);
    if args.first().is_some_and(|a| a == b"-C") && args.len() > 1 {
        let dir = args.drain(..2).next_back().unwrap();
        if std::env::set_current_dir(std::ffi::OsString::from_vec(dir)).is_err() {
            die!("could not change the directory");
        }
    }
    let Some(name) = args.first() else {
        eprintf!("usage: test_tool <toolname> [args]\n");
        stdio::exit(128);
    };
    match CMDS.iter().find(|(n, _)| n.as_bytes() == name) {
        Some((name, f)) => {
            gitcore::trace2::cmd_name(name);
            gitcore::trace2::cmd_list_config();
            gitcore::trace2::cmd_list_env_vars();
            stdio::exit(f(&mut args))
        }
        None => {
            error!("there is no tool named '{}'", b(name));
            stdio::exit(128);
        }
    }
}
