//! The client side of pushing. Ported from send-pack.c.

use crate::connect::{server_feature_value, server_supports, server_supports_hash, text_line};
use crate::cstdlib::StrCase;
use crate::ctype::isalnum;
use crate::date::datestamp;
use crate::gpg_interface::{get_signing_key, get_signing_key_id, sign_buffer};
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::odb::{GeneratePackOptions, PackProgress};
use crate::oid_array::OidArray;
use crate::parse::git_parse_maybe_bool;
use crate::pkt_line::{
    LARGE_PACKET_MAX, PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PacketReadStatus, PacketReader,
    packet_buf_flush, packet_buf_write, packet_flush, recv_sideband,
};
use crate::remote::{Ref, RefPtr, RefPushReport, RefStatus};
use crate::repository::Repository;
use crate::run_command::{Async, ChildProcess, finish_async, finish_command, start_async, start_command};
use crate::shallow::is_repository_shallow;
use crate::sideband::{send_sideband, sideband_load_config};
use crate::string_list::StringList;
use crate::trace2;
use crate::transport::{reject_atomic_push, transport_anonymize_url};
use crate::usage::b;
use crate::version::git_user_agent_sanitized;
use crate::wrapper::{close, read_in_full, xread};
use crate::write_or_die::write_or_die;

/// At least one reference has been rejected by the remote side.
pub const ERROR_SEND_PACK_BAD_REF_STATUS: i32 = 1;

/// Whether to sign a push.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PushCert {
    #[default]
    Never,
    IfAsked,
    Always,
}

impl PushCert {
    /// A value as for `--signed`.
    pub fn parse(value: Option<&[u8]>) -> Option<PushCert> {
        match git_parse_maybe_bool(value) {
            Some(true) => Some(PushCert::Always),
            Some(false) => Some(PushCert::Never),
            None => value?.strcaseeq(b"if-asked").then_some(PushCert::IfAsked),
        }
    }

    /// `option_parse_push_signed()`
    pub fn parse_option(long_name: &str, arg: Option<&[u8]>, unset: bool) -> PushCert {
        if unset {
            return PushCert::Never;
        }
        PushCert::parse(arg).unwrap_or_else(|| die!("bad {} argument: {}", long_name, b(arg.unwrap_or_default())))
    }
}

/// `struct send_pack_args`
#[derive(Default)]
pub struct SendPackArgs {
    pub url: Option<Vec<u8>>,
    pub negotiation_include: StringList,
    pub negotiation_restrict: StringList,
    pub verbose: bool,
    pub quiet: bool,
    pub porcelain: bool,
    pub progress: bool,
    pub send_mirror: bool,
    pub force_update: bool,
    pub use_thin_pack: bool,
    pub use_ofs_delta: bool,
    pub dry_run: bool,
    pub push_cert: PushCert,
    pub stateless_rpc: bool,
    pub atomic: bool,
    pub disable_bitmaps: bool,
    pub push_options: Option<StringList>,
}

/// Makes a pack stream and spits it out into file descriptor fd.
fn pack_objects(
    r: &'static Repository,
    fd: i32,
    refs: &[RefPtr],
    haves: impl Iterator<Item = ObjectId>,
    args: &SendPackArgs,
) -> i32 {
    trace2::region_enter("send_pack", "pack_objects", Some(r));
    let mut opts = GeneratePackOptions {
        thin: args.use_thin_pack,
        ofs_delta: args.use_ofs_delta,
        progress: if args.progress { PackProgress::Verbose } else { PackProgress::None },
        shallow: is_repository_shallow(r),
        disable_bitmaps: args.disable_bitmaps,
        // The pack is either written directly to the remote's descriptor, or, in the
        // case of a stateless RPC, read back from a pipe so that we can wrap the pack
        // data into pkt-lines.
        pack_fd: if args.stateless_rpc { -1 } else { fd },
        ..Default::default()
    };

    // The remote end may have advertised objects that we do not have in our object
    // database. Skip those, as we cannot use them as boundary.
    let known_values = refs.iter().map(|ref_| ref_.old_oid.get()).filter(|oid| !oid.is_null());
    for oid in haves.chain(known_values).filter(|oid| r.objects().has_object(oid, 0)) {
        opts.haves.append(oid);
    }
    for oid in refs.iter().map(|ref_| ref_.new_oid.get()).filter(|oid| !oid.is_null()) {
        opts.wants.append(oid);
    }

    let Some(generator) = r.objects().generate_pack(&opts) else { die!("git pack-objects failed") };
    if args.stateless_rpc {
        let mut buf = vec![0; LARGE_PACKET_MAX];
        while let Ok(n @ 1..) = usize::try_from(xread(generator.out, &mut buf)) {
            send_sideband(fd, None, &buf[..n], LARGE_PACKET_MAX);
        }
        close(generator.out);
    }
    let rc = generator.finish();
    trace2::region_leave("send_pack", "pack_objects", Some(r));
    rc
}

fn receive_unpack_status(reader: &mut PacketReader<'_>) -> i32 {
    if reader.read() != PacketReadStatus::Normal {
        return error!("unexpected flush packet while reading remote unpack status");
    }
    let line = text_line(reader);
    match line.strip_prefix(b"unpack ") {
        Some(b"ok") => 0,
        Some(status) => error!("remote unpack failed: {}", b(status)),
        None => error!("unable to parse remote unpack status: {}", b(line)),
    }
}

/// Splits at the first blank.
fn split_word(line: &[u8]) -> (&[u8], Option<&[u8]>) {
    match line.iter().position(|c| *c == b' ') {
        Some(blank) => (&line[..blank], Some(&line[blank + 1..])),
        None => (line, None),
    }
}

/// Reads the report of the remote side, and takes over the statuses of the refs.
fn receive_status(r: &'static Repository, reader: &mut PacketReader<'_>, refs: &[RefPtr]) -> i32 {
    trace2::region_enter("send_pack", "receive_status", Some(r));
    let mut hint: Option<usize> = None;
    // Whether options add to the last report, or need a new one.
    let (mut report, mut new_report) = (false, false);
    let mut once = false;
    let mut ret = receive_unpack_status(reader);
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        let (head, Some(rest)) = split_word(line) else {
            ret = error!("invalid status line from remote: {}", b(line));
            break;
        };

        if head == b"option" {
            let Some(hint) = hint.filter(|_| report || new_report) else {
                if !std::mem::replace(&mut once, true) {
                    error!("'option' without a matching 'ok/ng' directive");
                }
                ret = -1;
                continue;
            };
            let mut reports = refs[hint].report.borrow_mut();
            if std::mem::take(&mut new_report) {
                reports.push(RefPushReport::default());
                report = true;
            }
            let Some(last) = reports.last_mut() else { continue };
            let (key, val) = split_word(rest);
            let parse_oid = || Some(parse_oid_hex(val?, r.hash_algo())?.0);
            match key {
                b"refname" => last.ref_name = val.map(<[u8]>::to_vec),
                b"old-oid" => last.old_oid = parse_oid().or(last.old_oid),
                b"new-oid" => last.new_oid = parse_oid().or(last.new_oid),
                b"forced-update" => last.forced_update = true,
                _ => {}
            }
            continue;
        }

        report = false;
        new_report = false;
        if head != b"ok" && head != b"ng" {
            ret = error!("invalid ref status from remote: {}", b(head));
            break;
        }
        let (refname, msg) = split_word(rest);
        // first try searching at our hint, falling back to all refs
        let is_named = |ref_: &RefPtr| ref_.name == refname;
        let start = hint.unwrap_or(0);
        let later = refs[start..].iter().position(is_named).map(|at| start + at);
        hint = later.or_else(|| refs.iter().position(is_named));
        let Some(found) = hint else {
            warning!("remote reported status on unknown ref: {}", b(refname));
            continue;
        };
        let ref_ = &refs[found];
        if !matches!(ref_.status.get(), RefStatus::ExpectingReport | RefStatus::Ok | RefStatus::RemoteReject) {
            warning!("remote reported status on unexpected ref: {}", b(refname));
            continue;
        }
        if head == b"ng" {
            ref_.status.set(RefStatus::RemoteReject);
            *ref_.remote_status.borrow_mut() = Some(msg.unwrap_or(b"failed").to_vec());
        } else {
            ref_.status.set(RefStatus::Ok);
            *ref_.remote_status.borrow_mut() = msg.map(<[u8]>::to_vec);
            new_report = true;
        }
    }
    trace2::region_leave("send_pack", "receive_status", Some(r));
    ret
}

fn advertise_shallow_grafts_buf(r: &'static Repository, sb: &mut Vec<u8>) {
    if !is_repository_shallow(r) {
        return;
    }
    crate::commit::for_each_commit_graft(r, &mut |graft| {
        if graft.parents.is_none() {
            packet_buf_write(sb, format_args!("shallow {}\n", graft.oid));
        }
        0
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    Send,
    NoPush,
    StatusRejected,
    UpToDate,
}

fn check_to_send_update(ref_: &Ref, args: &SendPackArgs) -> Check {
    if ref_.peer().is_none() && !args.send_mirror {
        return Check::NoPush;
    }
    // Check for statuses set by set_ref_status_for_push()
    match ref_.status.get() {
        RefStatus::RejectNonFastForward
        | RefStatus::RejectAlreadyExists
        | RefStatus::RejectFetchFirst
        | RefStatus::RejectNeedsForce
        | RefStatus::RejectStale
        | RefStatus::RejectRemoteUpdated
        | RefStatus::RejectNoDelete => Check::StatusRejected,
        RefStatus::UpToDate => Check::UpToDate,
        // already passed checks on the local side, or of course OK
        _ => Check::Send,
    }
}

/// Returns whether there is anything to update.
fn generate_push_cert(
    req_buf: &mut Vec<u8>,
    remote_refs: &[RefPtr],
    args: &SendPackArgs,
    cap_string: &[u8],
    push_cert_nonce: &[u8],
) -> bool {
    let signing_key_id = get_signing_key_id().unwrap_or_default();
    let signing_key = get_signing_key();
    let mut cert = b"certificate version 0.1\n".to_vec();
    addf!(cert, "pusher {} ", b(&signing_key_id));
    datestamp(&mut cert);
    cert.push(b'\n');
    if let Some(url) = args.url.as_ref().filter(|url| !url.is_empty()) {
        addf!(cert, "pushee {}\n", b(&transport_anonymize_url(url)));
    }
    if !push_cert_nonce.is_empty() {
        addf!(cert, "nonce {}\n", b(push_cert_nonce));
    }
    for option in args.push_options.iter().flat_map(StringList::strings) {
        addf!(cert, "push-option {}\n", b(option));
    }
    cert.push(b'\n');

    let mut update_seen = false;
    for ref_ in remote_refs.iter().filter(|ref_| check_to_send_update(ref_, args) == Check::Send) {
        update_seen = true;
        addf!(cert, "{} {} {}\n", ref_.old_oid.get(), ref_.new_oid.get(), b(&ref_.name));
    }
    if !update_seen {
        return false;
    }

    let mut signature = Vec::new();
    if sign_buffer(&cert, &mut signature, signing_key.as_deref(), 0) != 0 {
        die!("failed to sign the push certificate");
    }
    cert.extend(signature);

    packet_buf_write(req_buf, format_args!("push-cert\0{}", b(cap_string)));
    for line in cert.split_inclusive(|c| *c == b'\n') {
        packet_buf_write(req_buf, format_args!("{}", b(line)));
    }
    packet_buf_write(req_buf, format_args!("push-cert-end\n"));
    true
}

const NONCE_LEN_LIMIT: usize = 256;

fn reject_invalid_nonce(nonce: &[u8]) {
    let valid = |c: &u8| isalnum(*c) || b"-./+=_".contains(c);
    if NONCE_LEN_LIMIT <= nonce.len() || !nonce.iter().all(valid) {
        die!("the receiving end asked to sign an invalid nonce <{}>", b(nonce));
    }
}

fn get_commons_through_negotiation(r: &'static Repository, args: &SendPackArgs, remote_refs: &[RefPtr]) -> OidArray {
    let mut commons = OidArray::default();
    let mut child = ChildProcess { git_cmd: true, no_stdin: true, out: -1, ..Default::default() };
    child.args(["fetch", "--negotiate-only"]);
    let nr_args = child.args.len();
    if args.negotiation_restrict.is_empty() {
        let values = remote_refs.iter().map(|ref_| ref_.new_oid.get()).filter(|oid| !oid.is_null());
        child.args(values.map(|oid| format!("--negotiation-restrict={oid}")));
    } else {
        child.args(args.negotiation_restrict.strings().map(|s| xstrfmt!("--negotiation-restrict={}", b(s))));
    }
    child.args(args.negotiation_include.strings().map(|s| xstrfmt!("--negotiation-include={}", b(s))));
    if child.args.len() == nr_args {
        return commons;
    }
    child.arg(args.url.as_deref().unwrap_or_default());

    if start_command(&mut child) != 0 {
        die!("send-pack: unable to fork off fetch subprocess");
    }
    let mut hex_hash = vec![0; r.hash_algo().hexsz() + 1]; // hash + NL
    loop {
        let read_len = read_in_full(child.out, &mut hex_hash);
        if read_len == 0 {
            break;
        }
        if read_len != hex_hash.len() as isize {
            die!("invalid length read {}", read_len);
        }
        match parse_oid_hex(&hex_hash, r.hash_algo()) {
            Some((oid, b"\n")) => commons.append(oid),
            _ => die!("invalid hash"),
        }
    }
    if finish_command(&mut child) != 0 {
        // The information that push negotiation provides is useful but not mandatory.
        warning!("push negotiation failed; proceeding anyway with push");
    }
    commons
}

/// The nonce for a push certificate, if one is to be sent.
fn push_cert_nonce(args: &SendPackArgs) -> Option<Vec<u8>> {
    if args.push_cert == PushCert::Never {
        return None;
    }
    let nonce = server_feature_value("push-cert");
    match &nonce {
        Some(nonce) => reject_invalid_nonce(nonce),
        None if args.push_cert == PushCert::Always => die!("the receiving end does not support --signed push"),
        None => {
            warning!("not sending a push certificate since the receiving end does not support --signed push");
        }
    }
    nonce
}

/// Computes a packfile and writes it to a file descriptor. `fd[0]` is the file
/// descriptor used as input for the packet reader, whereas `fd[1]` is the file
/// descriptor the packfile will be written to.
///
/// Returns 0 on success, non-zero otherwise. Negative return values indicate a
/// generic error, whereas positive return values indicate specific error
/// conditions as documented with the `ERROR_SEND_PACK_*` constants.
pub fn send_pack(
    r: &'static Repository,
    args: &mut SendPackArgs,
    fd: &mut [i32; 2],
    conn_is_socket: bool,
    remote_refs: &[RefPtr],
    extra_have: &OidArray,
) -> i32 {
    let out = fd[1];
    if remote_refs.is_empty() {
        eprintf!("No refs in common and none specified; doing nothing.\nPerhaps you should specify a branch.\n");
        return 0;
    }

    let mut commons = OidArray::default();
    if r.config_get_bool("push.negotiate").unwrap_or(false) {
        trace2::region_enter("send_pack", "push_negotiate", Some(r));
        commons = get_commons_through_negotiation(r, args, remote_refs);
        trace2::region_leave("send_pack", "push_negotiate", Some(r));
    }
    if let Some(use_bitmaps) = r.config_get_bool("push.usebitmaps") {
        args.disable_bitmaps = !use_bitmaps;
    }
    let advertise_sid = r.config_get_bool("transfer.advertisesid").unwrap_or(false);

    // Does the other end support the reporting?
    let status_report =
        ["report-status-v2", "report-status"].into_iter().find(|capability| server_supports(capability));
    let allow_deleting_refs = server_supports("delete-refs");
    args.use_ofs_delta |= server_supports("ofs-delta");
    let use_sideband = server_supports("side-band-64k");
    args.use_thin_pack &= !server_supports("no-thin");
    let (supports_hash, object_format_supported) = server_supports_hash(r.hash_algo().name());
    if !supports_hash {
        die!("the receiving end does not support this repository's hash algorithm");
    }
    let push_cert_nonce = push_cert_nonce(args);
    if args.atomic && !server_supports("atomic") {
        die!("the receiving end does not support --atomic push");
    }
    if args.push_options.is_some() && !server_supports("push-options") {
        die!("the receiving end does not support push options");
    }

    let mut cap_buf = Vec::new();
    if let Some(capability) = status_report {
        addf!(cap_buf, " {}", capability);
    }
    if use_sideband {
        cap_buf.extend_from_slice(b" side-band-64k");
    }
    if server_supports("quiet") && (args.quiet || !args.progress) {
        cap_buf.extend_from_slice(b" quiet");
    }
    if args.atomic {
        cap_buf.extend_from_slice(b" atomic");
    }
    if args.push_options.is_some() {
        cap_buf.extend_from_slice(b" push-options");
    }
    if object_format_supported {
        addf!(cap_buf, " object-format={}", r.hash_algo().name());
    }
    if server_supports("agent") {
        addf!(cap_buf, " agent={}", b(git_user_agent_sanitized()));
    }
    if advertise_sid && server_supports("session-id") {
        addf!(cap_buf, " session-id={}", b(&trace2::session_id()));
    }

    // NEEDSWORK: why does delete-refs have to be so specific to send-pack machinery
    // that set_ref_status_for_push() cannot set this bit for us???
    for ref_ in remote_refs.iter().filter(|ref_| ref_.deletion.get() && !allow_deleting_refs) {
        ref_.status.set(RefStatus::RejectNoDelete);
    }

    // Clear the status for each ref and see if we need to send the pack data.
    let mut need_pack_data = false;
    for ref_ in remote_refs {
        match check_to_send_update(ref_, args) {
            Check::Send => {}
            // When we know the server would reject a ref update if we were to send it and
            // we're trying to send the refs atomically, abort the whole operation.
            Check::StatusRejected if args.atomic => {
                reject_atomic_push(remote_refs, args.send_mirror);
                error!("atomic push failed for ref {}. status: {}", b(&ref_.name), ref_.status.get() as i32);
                packet_flush(out);
                return ERROR_SEND_PACK_BAD_REF_STATUS;
            }
            _ => continue,
        }
        need_pack_data |= !ref_.deletion.get();
        let unreported = args.dry_run || status_report.is_none();
        ref_.status.set(if unreported { RefStatus::Ok } else { RefStatus::ExpectingReport });
    }

    let mut req_buf = Vec::new();
    let mut cmds_sent = false;
    if !args.dry_run {
        advertise_shallow_grafts_buf(r, &mut req_buf);

        // Finally, tell the other end!
        if let Some(nonce) = &push_cert_nonce {
            cmds_sent = generate_push_cert(&mut req_buf, remote_refs, args, &cap_buf, nonce);
            trace2::printf(format_args!("Generated push certificate"));
        } else {
            for ref_ in remote_refs.iter().filter(|ref_| check_to_send_update(ref_, args) == Check::Send) {
                let (old, new, name) = (ref_.old_oid.get(), ref_.new_oid.get(), b(&ref_.name));
                if cmds_sent {
                    packet_buf_write(&mut req_buf, format_args!("{old} {new} {name}"));
                } else {
                    packet_buf_write(&mut req_buf, format_args!("{old} {new} {name}\0{}", b(&cap_buf)));
                    cmds_sent = true;
                }
            }
        }
    }
    if let Some(push_options) = &args.push_options {
        packet_buf_flush(&mut req_buf);
        for option in push_options.strings() {
            packet_buf_write(&mut req_buf, format_args!("{}", b(option)));
        }
    }

    if !args.stateless_rpc {
        write_or_die(out, &req_buf);
        packet_flush(out);
    } else if !args.dry_run && (cmds_sent || is_repository_shallow(r)) {
        packet_buf_flush(&mut req_buf);
        send_sideband(out, None, &req_buf, LARGE_PACKET_MAX);
    }

    let mut demux = None;
    if use_sideband && cmds_sent {
        let mut task = Async::default();
        task.out = -1;
        task.isolate_sigpipe = true;
        sideband_load_config();
        let input = fd[0];
        let sideband_demux = move |_, out| {
            let ret = recv_sideband("send-pack", input, out) as i32;
            close(out);
            ret
        };
        if start_async(&mut task, sideband_demux) != 0 {
            die!("send-pack: unable to fork off sideband demultiplexer");
        }
        demux = Some(task);
    }
    let input = demux.as_ref().map_or(fd[0], |demux| demux.out);
    let mut reader = PacketReader::new(input, None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET);

    if need_pack_data && cmds_sent {
        let haves = extra_have.oid.iter().chain(&commons.oid).copied();
        if pack_objects(r, out, remote_refs, haves, args) < 0 {
            if args.stateless_rpc {
                close(out);
            }
            if conn_is_socket {
                // SAFETY: only takes a descriptor.
                unsafe { libc::shutdown(fd[0], libc::SHUT_WR) };
            }
            // Do not even bother with the return value; we know we are failing, and just
            // want the error() side effects, as well as marking refs with their remote
            // status (if we get one).
            if status_report.is_some() {
                receive_status(r, &mut reader, remote_refs);
            }
            if let Some(mut demux) = demux {
                close(demux.out);
                finish_async(&mut demux);
            }
            fd[1] = -1;
            return -1;
        }
        if !args.stateless_rpc {
            // Consumed by the pack generator in pack_objects()
            fd[1] = -1;
        }
    }
    if args.stateless_rpc && cmds_sent {
        packet_flush(out);
    }

    let reported = status_report.is_some() && cmds_sent;
    let mut ret = if reported { receive_status(r, &mut reader, remote_refs) } else { 0 };
    if args.stateless_rpc {
        packet_flush(out);
    }
    if let Some(mut demux) = demux {
        close(demux.out);
        if finish_async(&mut demux) != 0 {
            ret = error!(raw "error in sideband demultiplexer");
        }
    }
    if ret < 0 {
        return ret;
    }
    let is_fine = |ref_: &RefPtr| matches!(ref_.status.get(), RefStatus::None | RefStatus::UpToDate | RefStatus::Ok);
    if remote_refs.iter().all(is_fine) { 0 } else { ERROR_SEND_PACK_BAD_REF_STATUS }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_cert_values() {
        assert_eq!(PushCert::parse(Some(b"yes")), Some(PushCert::Always));
        assert_eq!(PushCert::parse(None), Some(PushCert::Always));
        assert_eq!(PushCert::parse(Some(b"0")), Some(PushCert::Never));
        assert_eq!(PushCert::parse(Some(b"If-Asked")), Some(PushCert::IfAsked));
        assert_eq!(PushCert::parse(Some(b"maybe")), None);
    }

    #[test]
    fn words() {
        assert_eq!(split_word(b"ng ref some reason"), (&b"ng"[..], Some(&b"ref some reason"[..])));
        assert_eq!(split_word(b"ok"), (&b"ok"[..], None));
    }
}
