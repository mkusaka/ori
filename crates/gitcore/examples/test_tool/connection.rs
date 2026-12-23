//! Parts of the transport that do not have a command yet.

use gitcore::connected::{CheckConnectedOptions, check_connected};
use gitcore::pkt_line::*;
use gitcore::protocol::determine_protocol_version_server;
use gitcore::repository::the_repository;
use gitcore::{die, hex, printf, setup, stdio, strbuf};

/// The part of `serve-v2 --stateless-rpc` that handles `object-info`.
pub fn cmd_object_info(_args: &mut Vec<Vec<u8>>) -> i32 {
    setup::setup_git_directory_gently(the_repository(), None);
    let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
    let mut reader = PacketReader::new(0, None, options);
    while reader.read() != PacketReadStatus::Delim {}
    gitcore::protocol_caps::cap_object_info(the_repository(), &mut reader)
}

pub fn cmd_protocol_version(_args: &mut Vec<Vec<u8>>) -> i32 {
    printf!("{}\n", determine_protocol_version_server() as i32);
    0
}

/// `[--deepen] [--quiet] [--progress] [--hidden=<section>] [--lockfile=<path>]`:
/// checks the objects named on stdin.
pub fn cmd_check_connected(args: &mut Vec<Vec<u8>>) -> i32 {
    setup::setup_git_directory_gently(the_repository(), None);
    let mut opt = CheckConnectedOptions::default();
    for arg in &args[1..] {
        match std::str::from_utf8(arg).unwrap_or_default() {
            "--deepen" => opt.is_deepening_fetch = true,
            "--quiet" => opt.quiet = true,
            "--progress" => opt.progress = true,
            arg => match arg.split_once('=') {
                Some(("--hidden", section)) => opt.exclude_hidden_refs_section = Some(section),
                Some(("--lockfile", path)) => opt.self_contained_pack_lockfile = Some(path.as_bytes()),
                _ => die!("unknown option {}", arg),
            },
        }
    }
    let mut line = Vec::new();
    let mut next = || {
        strbuf::getline(&mut line, &mut stdio::stdin())
            .then(|| hex::get_oid_hex(&line, the_repository().hash_algo()).unwrap_or_else(|| die!("bad name")))
    };
    let ret = check_connected(the_repository(), &mut next, &opt);
    printf!("{}\n", ret);
    0
}
