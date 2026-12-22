//! Rust counterpart of upstream's t/helper/test-tool for ported subsystems.

// Every command has the same signature, whether or not it edits `args`.
#![allow(clippy::ptr_arg)]

mod parse_options;
mod pkt_line;
mod worktree;

use gitcore::string_list::StringList;
use gitcore::usage::b;
use gitcore::{die, eprintf, error, help, stdio, strbuf};
use std::os::unix::ffi::OsStringExt;

type Cmd = fn(&mut Vec<Vec<u8>>) -> i32;

const CMDS: &[(&str, Cmd)] = &[
    ("early-scan-options", parse_options::cmd_early_scan_options),
    ("help", cmd_help),
    ("parse-options", parse_options::cmd_parse_options),
    ("parse-options-flags", parse_options::cmd_parse_options_flags),
    ("parse-subcommand", parse_options::cmd_parse_subcommand),
    ("pkt-line", pkt_line::cmd_pkt_line),
    ("string-list", cmd_string_list),
    ("worktree", worktree::cmd_worktree),
];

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

fn main() {
    let mut args: Vec<Vec<u8>> = std::env::args_os().skip(1).map(OsStringExt::into_vec).collect();
    gitcore::usage::set_bug_exit_code(99);
    let Some(name) = args.first() else {
        eprintf!("usage: test_tool <toolname> [args]\n");
        stdio::exit(128);
    };
    match CMDS.iter().find(|(n, _)| n.as_bytes() == name) {
        Some((_, f)) => stdio::exit(f(&mut args)),
        None => {
            error!("there is no tool named '{}'", b(name));
            stdio::exit(128);
        }
    }
}
