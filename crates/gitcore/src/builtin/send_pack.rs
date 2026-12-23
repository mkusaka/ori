//! `git send-pack`. Ported from builtin/send-pack.c.

use crate::config::{KeyValueInfo, repo_config};
use crate::connect::{
    CONNECT_VERBOSE, Connection, GitConnectService, REF_NORMAL, discover_version, finish_connect, get_remote_heads,
    git_connect,
};
use crate::environment::git_default_config;
use crate::oid_array::OidArray;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF, PacketReader, packet_read_line,
};
use crate::protocol::ProtocolVersion;
use crate::quote::quote_two_c_style;
use crate::refspec::Refspec;
use crate::remote::{
    MATCH_REFS_ALL, MATCH_REFS_MIRROR, MATCH_REFS_NONE, PushCasOption, RefPtr, RefStatus, get_local_heads,
    match_push_refs, remote_get, set_ref_status_for_push,
};
use crate::repository::{Repository, the_repository};
use crate::send_pack::{PushCert, SendPackArgs, send_pack};
use crate::stdio::stdin;
use crate::strbuf;
use crate::string_list::StringList;
use crate::transport::{
    TRANS_OPT_FORCE_IF_INCLUDES, transport_print_push_status, transport_refs_pushed, transport_update_tracking_ref,
};
use crate::usage::b;
use crate::wrapper::close;
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git send-pack [--mirror] [--dry-run] [--force]\n              \
                          [--receive-pack=<git-receive-pack>]\n              \
                          [--verbose] [--thin] [--atomic]\n              \
                          [--[no-]signed | --signed=(true|false|if-asked)]\n              \
                          [<host>:]<directory> (--all | <ref>...)"];

/// Tells a remote helper what became of the refs.
fn print_helper_status(refs: &[RefPtr]) {
    for ref_ in refs {
        let (res, msg) = match ref_.status.get() {
            RefStatus::None => ("error", Some("no match")),
            RefStatus::Ok => ("ok", None),
            RefStatus::UpToDate => ("ok", Some("up to date")),
            RefStatus::RejectNonFastForward => ("error", Some("non-fast forward")),
            RefStatus::RejectFetchFirst => ("error", Some("fetch first")),
            RefStatus::RejectNeedsForce => ("error", Some("needs force")),
            RefStatus::RejectStale => ("error", Some("stale info")),
            RefStatus::RejectRemoteUpdated => ("error", Some("remote ref updated since checkout")),
            RefStatus::RejectAlreadyExists => ("error", Some("already exists")),
            RefStatus::RejectNoDelete | RefStatus::RemoteReject => ("error", None),
            RefStatus::ExpectingReport => ("error", Some("expecting report")),
            RefStatus::RejectShallow | RefStatus::AtomicPushFailed => continue,
        };
        let mut buf = xstrfmt!("{} {}", res, b(&ref_.name));
        let remote_status = ref_.remote_status.borrow();
        if let Some(msg) = remote_status.as_deref().or(msg.map(str::as_bytes)) {
            buf.push(b' ');
            quote_two_c_style(&mut buf, b"", msg, 0);
        }
        buf.push(b'\n');

        if ref_.status.get() == RefStatus::Ok {
            for (i, report) in ref_.report.borrow().iter().enumerate() {
                if i > 0 {
                    addf!(buf, "ok {}\n", b(&ref_.name));
                }
                if let Some(name) = &report.ref_name {
                    addf!(buf, "option refname {}\n", b(name));
                }
                if let Some(oid) = report.old_oid {
                    addf!(buf, "option old-oid {}\n", oid);
                }
                if let Some(oid) = report.new_oid {
                    addf!(buf, "option new-oid {}\n", oid);
                }
                if report.forced_update {
                    buf.extend_from_slice(b"option forced-update\n");
                }
            }
        }
        write_or_die(1, &buf);
    }
}

pub fn cmd_send_pack(mut argv: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let repo = repo.unwrap_or_else(the_repository);
    let verbose = Cell::new(0);
    let receivepack: RefCell<OptString> = RefCell::new(Some(b"git-receive-pack".to_vec()));
    let remote_name: RefCell<OptString> = RefCell::default();
    let send_all = Cell::new(false);
    let dry_run = Cell::new(false);
    let send_mirror = Cell::new(false);
    let force_update = Cell::new(false);
    let push_cert = Cell::new(PushCert::Never);
    let push_options = RefCell::new(StringList::default());
    let progress = Cell::new(None::<bool>);
    let use_thin_pack = Cell::new(false);
    let atomic = Cell::new(false);
    let stateless_rpc = Cell::new(false);
    let from_stdin = Cell::new(false);
    let helper_status = Cell::new(false);
    let cas = RefCell::new(PushCasOption::default());
    let force_if_includes = Cell::new(false);

    let mut options = opt_verbosity(&verbose).to_vec();
    options.extend([
        opt_string(0, "receive-pack", &receivepack, "receive-pack", "receive pack program"),
        opt_string(0, "exec", &receivepack, "receive-pack", "receive pack program"),
        opt_string(0, "remote", &remote_name, "remote", "remote name"),
        opt_bool(0, "all", &send_all, "push all refs"),
        opt_bool(b'n', "dry-run", &dry_run, "dry run"),
        opt_bool(0, "mirror", &send_mirror, "mirror all refs"),
        opt_bool(b'f', "force", &force_update, "force updates"),
        opt_callback(0, "signed", "(yes|no|if-asked)", "GPG sign the push", |_, arg, unset| {
            push_cert.set(PushCert::parse_option("signed", arg, unset));
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_string_list(0, "push-option", &push_options, "server-specific", "option to transmit"),
        opt_bool(0, "progress", &progress, "force progress reporting"),
        opt_bool(0, "thin", &use_thin_pack, "use thin pack"),
        opt_bool(0, "atomic", &atomic, "request atomic transaction on remote side"),
        opt_bool(0, "stateless-rpc", &stateless_rpc, "use stateless RPC protocol"),
        opt_bool(0, "stdin", &from_stdin, "read refs from stdin"),
        opt_bool(0, "helper-status", &helper_status, "print status from remote helper"),
        opt_callback(
            0,
            "force-with-lease",
            "<refname>:<expect>",
            "require old value of ref to be at this value",
            |_, arg, unset| cas.borrow_mut().parse(arg, unset),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_bool(0, TRANS_OPT_FORCE_IF_INCLUDES, &force_if_includes, "require remote updates to be integrated locally"),
    ]);

    // The option replaces the value of push.gpgSign, even if it is not given.
    repo_config(Some(repo), &mut |k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo| {
        if k == b"push.gpgsign" && PushCert::parse(v).is_none() {
            return error!("invalid value for '{}'", b(k));
        }
        git_default_config(k, v, kvi)
    });
    parse_options(&mut argv, prefix, &options, USAGE, 0);

    let mut rs = Refspec::new_push(repo.hash_algo());
    let Some((dest, refspecs)) = argv.split_first() else { usage_with_options(USAGE, &options) };
    rs.append_all(refspecs);

    let quiet = false;
    let push_options = push_options.take();
    let mut args = SendPackArgs {
        // C stores the number in a bit.
        verbose: verbose.get() & 1 != 0,
        dry_run: dry_run.get(),
        send_mirror: send_mirror.get(),
        force_update: force_update.get(),
        quiet,
        push_cert: push_cert.get(),
        use_thin_pack: use_thin_pack.get(),
        atomic: atomic.get(),
        stateless_rpc: stateless_rpc.get(),
        push_options: (!push_options.is_empty()).then_some(push_options),
        url: Some(dest.clone()),
        ..Default::default()
    };

    if from_stdin.get() {
        if args.stateless_rpc {
            while let Some(buf) = packet_read_line(0) {
                rs.append(&buf);
            }
        } else {
            let mut line = Vec::new();
            while strbuf::getline(&mut line, &mut stdin()) {
                rs.append(&line);
            }
        }
    }

    // --all and --mirror are incompatible; neither makes sense with any refspecs.
    let send_all = send_all.get();
    if (!rs.items.is_empty() && (send_all || args.send_mirror)) || (send_all && args.send_mirror) {
        usage_with_options(USAGE, &options);
    }

    let remote = remote_name.borrow().as_ref().map(|name| {
        let remote = remote_get(Some(name));
        remote
            .filter(|remote| remote.has_url(dest))
            .unwrap_or_else(|| die!("Destination {} is not a uri for {}", b(dest), b(name)))
    });

    args.progress = progress.get().unwrap_or_else(|| !args.quiet && isatty(2));

    let mut conn = None;
    let mut fd = [0, 1];
    if !args.stateless_rpc {
        let flags = if args.verbose { CONNECT_VERBOSE } else { 0 };
        let receivepack = receivepack.borrow().clone().unwrap_or_default();
        if let Some((connection, fds)) = git_connect(dest, GitConnectService::ReceivePack, &receivepack, flags) {
            conn = Some(connection);
            fd = fds;
        }
    }

    let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
    let mut reader = PacketReader::new(fd[0], None, options);
    if discover_version(&mut reader) == ProtocolVersion::V2 {
        die!(raw "support for protocol v2 not implemented yet");
    }
    let mut extra_have = OidArray::default();
    let mut shallow = OidArray::default();
    let mut remote_refs = get_remote_heads(&mut reader, REF_NORMAL, Some(&mut extra_have), Some(&mut shallow));

    let mut flags = MATCH_REFS_NONE;
    if send_all {
        flags |= MATCH_REFS_ALL;
    }
    if args.send_mirror {
        flags |= MATCH_REFS_MIRROR;
    }

    // match them up
    if match_push_refs(&get_local_heads(), &mut remote_refs, &mut rs, flags) != 0 {
        close(fd[1]);
        close(fd[0]);
        finish_connect(conn);
        return -1;
    }
    let mut cas = cas.take();
    if !cas.is_empty() {
        cas.apply(remote, &remote_refs);
        cas.use_force_if_includes |= force_if_includes.get();
    }

    set_ref_status_for_push(&remote_refs, args.send_mirror, args.force_update);

    let is_socket = conn.as_ref().is_some_and(Connection::is_socket);
    let mut ret = send_pack(repo, &mut args, &mut fd, is_socket, &remote_refs, &extra_have);

    if helper_status.get() {
        print_helper_status(&remote_refs);
    }
    close(fd[1]);
    close(fd[0]);
    ret |= finish_connect(conn);

    if !helper_status.get() {
        transport_print_push_status(dest, &remote_refs, args.verbose, false);
    }
    if !args.dry_run
        && let Some(remote) = remote
    {
        for ref_ in &remote_refs {
            transport_update_tracking_ref(remote, ref_, args.verbose);
        }
    }
    if ret == 0 && !transport_refs_pushed(&remote_refs) {
        // stable plumbing output; do not modify or localize
        eprintf!("Everything up-to-date\n");
    }
    ret
}
