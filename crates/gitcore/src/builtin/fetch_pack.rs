//! `git fetch-pack`. Ported from builtin/fetch-pack.c.

use crate::connect::{
    CONNECT_DIAG_URL, CONNECT_VERBOSE, GitConnectService, discover_version, finish_connect, get_remote_heads,
    get_remote_refs, git_connect,
};
use crate::fetch_pack::{FetchPackArgs, fetch_pack, report_unmatched_refs};
use crate::hex::parse_oid_hex;
use crate::oid_array::OidArray;
use crate::parse::strtoimax;
use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF, PacketReader,
    packet_read_line, packet_trace_identity,
};
use crate::protocol::ProtocolVersion;
use crate::remote::{RefPtr, alloc_ref};
use crate::repository::{Repository, the_repository};
use crate::stdio::{flush_stdout, stdin};
use crate::strbuf;
use crate::transport::PackLockfiles;
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::close;

const USAGE: &str = "git fetch-pack [--all] [--stdin] [--quiet | -q] [--keep | -k] [--thin] \
                     [--include-tag] [--upload-pack=<git-upload-pack>] [--depth=<n>] \
                     [--no-progress] [--diag-url] [-v] [<host>:]<directory> [<refs>...]";

/// `<ref>`, `<oid>` or `<oid> <ref>`
fn sought_entry(name: &[u8]) -> RefPtr {
    let (oid, name) = match parse_oid_hex(name, the_repository().hash_algo()) {
        // <oid> <ref>, find refname
        Some((oid, [b' ', refname @ ..])) => (Some(oid), refname),
        // <oid>, leave oid as name
        Some((oid, [])) => (Some(oid), name),
        _ => (None, name),
    };
    let ref_ = alloc_ref(name);
    if let Some(oid) = oid {
        ref_.old_oid.set(oid);
    }
    ref_
}

/// Parses an option. Returns false if it is unknown.
fn parse_option(arg: &[u8], args: &mut FetchPackArgs, uses_pack_lockfiles: &mut bool) -> bool {
    match arg {
        b"--quiet" | b"-q" => args.quiet = true,
        b"--keep" | b"-k" => {
            args.lock_pack = args.keep_pack;
            args.keep_pack = true;
        }
        b"--thin" => args.use_thin_pack = true,
        b"--include-tag" => args.include_tag = true,
        b"--all" => args.fetch_all = true,
        b"--stdin" => args.stdin_refs = true,
        b"--diag-url" => args.diag_url = true,
        b"-v" => args.verbose = true,
        b"--deepen-relative" => args.deepen_relative = true,
        b"--no-progress" => args.no_progress = true,
        b"--stateless-rpc" => args.stateless_rpc = true,
        b"--lock-pack" => {
            args.lock_pack = true;
            *uses_pack_lockfiles = true;
        }
        b"--check-self-contained-and-connected" => args.check_self_contained_and_connected = true,
        b"--cloning" => args.cloning = true,
        b"--update-shallow" => args.update_shallow = true,
        b"--from-promisor" => args.from_promisor = true,
        b"--refetch" => args.refetch = true,
        b"--no-filter" => args.filter_options.set_no_filter(),
        _ => {
            let value = |name: &str| arg.strip_prefix(name.as_bytes());
            if let Some(value) = value("--upload-pack=").or_else(|| value("--exec=")) {
                args.uploadpack = value.to_vec();
            } else if let Some(value) = value("--depth=") {
                args.depth = strtoimax(value, 0).0 as i32;
            } else if let Some(value) = value("--shallow-since=") {
                args.deepen_since = Some(value.to_vec());
            } else if let Some(value) = value("--shallow-exclude=") {
                args.deepen_not.get_or_insert_default().append(value);
            } else if let Some(value) = value("--filter=") {
                args.filter_options.parse(value);
            } else {
                return false;
            }
        }
    }
    true
}

pub fn cmd_fetch_pack(argv: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    packet_trace_identity(b"fetch-pack");
    let mut args = FetchPackArgs { uploadpack: b"git-upload-pack".to_vec(), ..Default::default() };
    show_usage_if_asked(&argv, USAGE);
    repo.unwrap_or_else(the_repository).fetch_if_missing.set(false);

    let mut uses_pack_lockfiles = false;
    let mut rest = argv.iter().skip(1).peekable();
    while let Some(arg) = rest.next_if(|arg| arg.starts_with(b"-")) {
        if !parse_option(arg, &mut args, &mut uses_pack_lockfiles) {
            usagef!("{}", USAGE);
        }
    }
    let Some(dest) = rest.next() else { usagef!("{}", USAGE) };

    // Copy refs from cmdline to growable list, then append any refs from the
    // standard input:
    let mut sought: Vec<RefPtr> = rest.map(|name| sought_entry(name)).collect();
    if args.stdin_refs {
        if args.stateless_rpc {
            // in stateless RPC mode we use pkt-line to read from stdin, until we get a
            // flush packet
            while let Some(line) = packet_read_line(0) {
                sought.push(sought_entry(strbuf::until_nul(&line)));
            }
        } else {
            // read from stdin one ref per line, until EOF
            let mut line = Vec::new();
            while strbuf::getline_lf(&mut line, &mut stdin()) {
                sought.push(sought_entry(strbuf::until_nul(&line)));
            }
        }
    }

    let mut conn = None;
    let mut fd = [0, 1];
    if !args.stateless_rpc {
        let mut flags = if args.verbose { CONNECT_VERBOSE } else { 0 };
        if args.diag_url {
            flags |= CONNECT_DIAG_URL;
        }
        let Some((connection, fds)) = git_connect(dest, GitConnectService::UploadPack, &args.uploadpack, flags) else {
            return i32::from(!args.diag_url);
        };
        conn = Some(connection);
        fd = fds;
    }

    let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
    let mut reader = PacketReader::new(fd[0], None, options);
    let mut shallow = OidArray::default();
    let version = discover_version(&mut reader);
    let remote_refs = match version {
        ProtocolVersion::V2 => get_remote_refs(fd[1], &mut reader, false, None, None, args.stateless_rpc),
        _ => get_remote_heads(&mut reader, 0, None, Some(&mut shallow)),
    };

    let mut pack_lockfiles = PackLockfiles::default();
    let lockfiles = uses_pack_lockfiles.then_some(&mut pack_lockfiles);
    let fetched_refs = fetch_pack(&mut args, &mut fd, &remote_refs, &mut sought, &mut shallow, lockfiles, version);

    let mut lockfiles = pack_lockfiles.names();
    if let Some(lockfile) = lockfiles.next() {
        printf!("lock {}\n", b(lockfile));
        flush_stdout();
        for lockfile in lockfiles {
            warning!("Lockfile created but not reported: {}", b(lockfile));
        }
    }
    if args.check_self_contained_and_connected && args.self_contained_and_connected {
        printf!("connectivity-ok\n");
        flush_stdout();
    }
    close(fd[0]);
    close(fd[1]);
    if finish_connect(conn) != 0 {
        return 1;
    }

    // If the heads to pull were given, we should have consumed all of them by matching
    // the remote. Otherwise, 'git fetch remote no-such-ref' would silently succeed
    // without issuing an error.
    let unmatched = report_unmatched_refs(&sought);
    for ref_ in &fetched_refs {
        printf!("{} {}\n", ref_.old_oid.get(), b(&ref_.name));
    }
    i32::from(fetched_refs.is_empty() || unmatched)
}
