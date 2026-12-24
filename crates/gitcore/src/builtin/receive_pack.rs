//! `git receive-pack`. Ported from builtin/receive-pack.c.

use crate::abspath::absolute_path;
use crate::commit::find_commit_header;
use crate::commit_reach::repo_in_merge_bases;
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_int, git_config_int64, git_config_pathname,
    git_config_string, git_config_ulong, repo_config,
};
use crate::connect::{parse_feature_request, parse_feature_value, text_line};
use crate::connected::{CheckConnectedOptions, check_connected};
use crate::cstdlib::{atoi, c_str};
use crate::date::time_now;
use crate::environment::{DEFAULT_ABBREV, get_git_namespace, git_default_config, strip_namespace};
use crate::exec_cmd::setup_path;
use crate::fsck::is_valid_msg_type;
use crate::gettext::translated;
use crate::gpg_interface::{SignatureCheck, parse_signed_buffer};
use crate::hash::{HashAlgo, HashCtx, ObjectId};
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::hook::{FeedPipe, RunHooksOpt, find_hook, hook_exists, run_hooks_opt};
use crate::object::ObjectType;
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::transaction::{
    ODB_TRANSACTION_RECEIVE, OdbTransaction, WritePackOpts, odb_transaction_commit, odb_transaction_finalize,
};
use crate::odb::{ODB_HAS_OBJECT_FETCH_PROMISOR, ODB_HAS_OBJECT_RECHECK_PACKED};
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::parse::strtoumax;
use crate::parse_options::{opt_alias, opt_hidden_bool, opt_quiet, parse_options, usage_msg_opt};
use crate::pkt_line::{
    LARGE_PACKET_MAX, PACKET_READ_CHOMP_NEWLINE, PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF,
    PacketReadStatus, PacketReader, packet_buf_flush, packet_buf_write, packet_flush, packet_flush_gently,
    packet_trace_identity, packet_write_fmt, packet_write_fmt_gently,
};
use crate::protocol::{ProtocolVersion, determine_protocol_version_server};
use crate::refs::{
    REF_ISSYMREF, REF_TRANSACTION_ALLOW_FAILURE, REFNAME_ALLOW_ONELEVEL, RefTransaction, RefValue, Reference,
    RefsForEachRefOptions, check_refname_format, get_main_ref_store, hidden_refs_to_excludes, parse_hide_refs_config,
    ref_is_hidden,
};
use crate::remote::RefPushReport;
use crate::repository::{Repository, the_repository};
use crate::run_command::{
    Async, ChildProcess, finish_async, finish_command, pipe_command, prepare_auto_maintenance, run_command,
    start_async, start_command,
};
use crate::server_info::update_server_info;
use crate::setup::enter_repo;
use crate::shallow::{
    ShallowInfo, TRACE_SHALLOW, advertise_shallow_grafts, assign_shallow_commits_to_refs, commit_shallow_file,
    delayed_reachability_test, is_repository_shallow, register_shallow, remove_nonexistent_theirs_shallow,
    rollback_shallow_file, setup_alternate_shallow, setup_temporary_shallow,
};
use crate::sideband::send_sideband;
use crate::sigchain;
use crate::stdio::exit;
use crate::strmap::StrMap;
use crate::trace2;
use crate::usage::{b, errno};
use crate::version::git_user_agent_sanitized;
use crate::worktree::{Worktree, find_shared_symref, get_worktrees};
use crate::wrapper::{close, setenv, write_in_full, xread, xwrite};
use crate::write_or_die::write_or_die;
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

const USAGE: &[&str] = &["git receive-pack <git-dir>"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DenyAction {
    Unconfigured,
    Ignore,
    Warn,
    Refuse,
    UpdateInstead,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportStatusVersion {
    Unknown,
    V0,
    V2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NonceStatus {
    Unsolicited,
    Bad,
    Missing,
    Ok,
    Slop,
}

impl NonceStatus {
    fn name(self) -> &'static str {
        match self {
            NonceStatus::Unsolicited => "UNSOLICITED",
            NonceStatus::Bad => "BAD",
            NonceStatus::Missing => "MISSING",
            NonceStatus::Ok => "OK",
            NonceStatus::Slop => "SLOP",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UseKeepalive {
    Never,
    AfterNul,
    Always,
}

struct ProcReceiveRef {
    want_add: bool,
    want_delete: bool,
    want_modify: bool,
    negative_ref: bool,
    ref_prefix: Vec<u8>,
}

/// What `prepare_push_cert_sha1()` finds out about the push certificate.
struct CheckedCert {
    oid: Option<ObjectId>,
    sigcheck: SignatureCheck,
    nonce_status: NonceStatus,
}

const RUN_PROC_RECEIVE_SCHEDULED: u32 = 1;
const RUN_PROC_RECEIVE_RETURNED: u32 = 2;

struct Command {
    error_string: Option<Vec<u8>>,
    report: Vec<RefPushReport>,
    skip_update: bool,
    did_not_exist: bool,
    run_proc_receive: u32,
    index: usize,
    old_oid: ObjectId,
    new_oid: ObjectId,
    ref_name: Vec<u8>,
}

impl Command {
    /// `should_process_cmd()`
    fn should_process(&self) -> bool {
        self.error_string.is_none() && !self.skip_update
    }

    fn fail(&mut self, error: impl AsRef<[u8]>) {
        self.error_string = Some(error.as_ref().to_vec());
    }

    /// `command_singleton_iterator()`
    fn singleton_iterator(&self) -> impl FnMut() -> Option<ObjectId> {
        let mut next = Some(self.new_oid).filter(|oid| !oid.is_null());
        move || next.take()
    }
}

fn fail_all(commands: &mut [Command], error: &str) {
    commands.iter_mut().filter(|cmd| cmd.error_string.is_none()).for_each(|cmd| cmd.fail(error));
}

type Transaction = Rc<dyn OdbTransaction>;

/// The static variables of upstream.
struct ReceivePack {
    deny_deletes: bool,
    deny_non_fast_forwards: bool,
    deny_current_branch: DenyAction,
    deny_delete_current: DenyAction,
    receive_fsck_objects: Option<bool>,
    transfer_fsck_objects: Option<bool>,
    fsck_msg_types: Vec<u8>,
    advertise_atomic_push: bool,
    advertise_push_options: bool,
    advertise_sid: bool,
    max_input_size: i64,
    use_sideband: usize,
    use_atomic: bool,
    use_push_options: bool,
    quiet: bool,
    prefer_ofs_delta: bool,
    auto_update_server_info: bool,
    auto_gc: bool,
    reject_thin: bool,
    skip_connectivity_check: bool,
    stateless_rpc: bool,
    service_dir: Vec<u8>,
    head_name: Option<Vec<u8>>,
    sent_capabilities: bool,
    shallow_update: bool,
    push_cert: Vec<u8>,
    checked_cert: Option<CheckedCert>,
    push_cert_nonce: Option<Vec<u8>>,
    cert_nonce_seed: Option<Vec<u8>>,
    hidden_refs: Vec<Vec<u8>>,
    nonce_stamp_slop: i64,
    nonce_stamp_slop_limit: u64,
    use_keepalive: UseKeepalive,
    keepalive_in_sec: i32,
    proc_receive_ref: Vec<ProcReceiveRef>,
}

fn parse_deny_action(var: &[u8], value: Option<&[u8]>) -> DenyAction {
    for (name, action) in [
        ("ignore", DenyAction::Ignore),
        ("warn", DenyAction::Warn),
        ("refuse", DenyAction::Refuse),
        ("updateinstead", DenyAction::UpdateInstead),
    ] {
        if value.is_some_and(|value| value.eq_ignore_ascii_case(name.as_bytes())) {
            return action;
        }
    }
    if git_config_bool(var, value) { DenyAction::Refuse } else { DenyAction::Ignore }
}

/// `copy_to_sideband()`: its state is copied when the thread starts.
fn copy_to_sideband(input: i32, use_sideband: usize, mut use_keepalive: UseKeepalive, keepalive_in_sec: i32) {
    let mut data = [0; 128];
    if keepalive_in_sec <= 0 {
        use_keepalive = UseKeepalive::Never;
    }
    let mut keepalive_active = use_keepalive == UseKeepalive::Always;

    loop {
        if keepalive_active {
            let mut pfd = libc::pollfd { fd: input, events: libc::POLLIN, revents: 0 };
            // SAFETY: `pfd` is valid for the call.
            let ret = unsafe { libc::poll(&mut pfd, 1, keepalive_in_sec.wrapping_mul(1000)) };
            if ret < 0 {
                if errno() == libc::EINTR {
                    continue;
                }
                break;
            }
            if ret == 0 {
                // no data; send a keepalive packet
                write_or_die(1, b"0005\x01");
                continue;
            }
            // else there is actual data to read
        }

        let sz = xread(input, &mut data);
        if sz <= 0 {
            break;
        }
        let data = &data[..sz as usize];
        if use_keepalive == UseKeepalive::AfterNul
            && !keepalive_active
            && let Some(p) = data.iter().position(|&c| c == 0)
        {
            // The NUL tells us to start sending keepalives. Make sure we send
            // any other data we read along with it.
            keepalive_active = true;
            send_sideband(1, Some(2), &data[..p], use_sideband);
            send_sideband(1, Some(2), &data[p + 1..], use_sideband);
            continue;
        }

        // Either we're not looking for a NUL signal, or we didn't see it yet;
        // just pass along the data.
        send_sideband(1, Some(2), data, use_sideband);
    }
    close(input);
}

/// An async thread which redirects hook stderr over the sideband.
struct SidebandAsync {
    thread: Option<Async>,
    saved_stderr: i32,
}

fn hmac_hash(algo: HashAlgo, key_in: &[u8], text: &[u8]) -> ObjectId {
    const BLKSZ: usize = 64;
    let hash = |parts: &[&[u8]]| {
        let mut ctx = HashCtx::new(algo);
        parts.iter().for_each(|part| ctx.update(part));
        ctx.finish()
    };

    // RFC 2104 2. (1)
    let mut key = [0; BLKSZ];
    if BLKSZ < key_in.len() {
        let hashed = hash(&[key_in]);
        key[..algo.rawsz()].copy_from_slice(hashed.raw());
    } else {
        key[..key_in.len()].copy_from_slice(key_in);
    }

    // RFC 2104 2. (2) to (7)
    let inner = hash(&[&key.map(|c| c ^ 0x36), text]);
    hash(&[&key.map(|c| c ^ 0x5c), inner.raw()])
}

/// Whether both are equal. This operation is guaranteed to run in constant time
/// to avoid leaking data.
fn constant_memequal(a: &[u8], b: &[u8]) -> bool {
    std::hint::black_box(a.iter().zip(b).fold(0, |res, (a, b)| std::hint::black_box(res | (a ^ b)))) == 0
}

/// The first of the commands from `start` on for a reference.
fn find_command_by_refname(commands: &[Command], start: usize, refname: &[u8]) -> Option<usize> {
    (start..commands.len()).find(|&i| commands[i].ref_name == refname)
}

fn read_proc_receive_report(reader: &mut PacketReader<'_>, commands: &mut [Command], errmsg: &mut Vec<u8>) -> bool {
    let mut hint: Option<usize> = None;
    let mut have_report = false;
    let mut new_report = false;
    let mut ok = true;
    let mut once = false;
    let mut response = false;
    let split = |line: &[u8]| {
        let (head, rest) = match line.iter().position(|&c| c == b' ') {
            Some(p) => (&line[..p], Some(&line[p + 1..])),
            None => (line, None),
        };
        (head.to_vec(), rest.map(<[u8]>::to_vec))
    };

    loop {
        let status = reader.read();
        if status != PacketReadStatus::Normal {
            // Check whether proc-receive exited abnormally
            if status == PacketReadStatus::Eof && !response {
                errmsg.extend_from_slice(b"proc-receive exited abnormally");
                return false;
            }
            break;
        }
        response = true;

        let (head, rest) = split(text_line(reader));
        let Some(rest) = rest else {
            addf!(*errmsg, "proc-receive reported incomplete status line: '{}'\n", b(&head));
            ok = false;
            continue;
        };
        if head == b"option" {
            let Some(cmd) = hint.filter(|_| have_report || new_report).map(|i| &mut commands[i]) else {
                if !std::mem::replace(&mut once, true) {
                    errmsg.extend_from_slice(b"proc-receive reported 'option' without a matching 'ok/ng' directive\n");
                }
                ok = false;
                continue;
            };
            if std::mem::take(&mut new_report) {
                cmd.report.push(RefPushReport::default());
                have_report = true;
            }
            let Some(report) = cmd.report.last_mut() else { BUG!("no report for the option") };
            let (key, val) = split(&rest);
            let oid = || val.as_ref().and_then(|val| get_oid_hex(val, the_repository().hash_algo()));
            match &key[..] {
                b"refname" => report.ref_name = val,
                b"old-oid" => report.old_oid = oid().or(report.old_oid),
                b"new-oid" => report.new_oid = oid().or(report.new_oid),
                b"forced-update" => report.forced_update = true,
                // Fall through, let 'receive-pack' to execute it.
                b"fall-through" => cmd.run_proc_receive = 0,
                _ => {}
            }
            continue;
        }

        have_report = false;
        new_report = false;
        let (refname, error) = split(&rest);
        if head != b"ok" && head != b"ng" {
            addf!(*errmsg, "proc-receive reported bad status '{}' on ref '{}'\n", b(&head), b(&refname));
            ok = false;
            continue;
        }

        // first try searching at our hint, falling back to all refs
        hint = hint
            .and_then(|i| find_command_by_refname(commands, i, &refname))
            .or_else(|| find_command_by_refname(commands, 0, &refname));
        let Some(cmd) = hint.map(|i| &mut commands[i]) else {
            addf!(*errmsg, "proc-receive reported status on unknown ref: {}\n", b(&refname));
            ok = false;
            continue;
        };
        if cmd.run_proc_receive == 0 {
            addf!(*errmsg, "proc-receive reported status on unexpected ref: {}\n", b(&refname));
            ok = false;
            continue;
        }
        cmd.run_proc_receive |= RUN_PROC_RECEIVE_RETURNED;
        if head == b"ng" {
            cmd.error_string = Some(error.unwrap_or_else(|| b"failed".to_vec()));
            ok = false;
            continue;
        }
        new_report = true;
    }

    for cmd in commands {
        if cmd.run_proc_receive != 0
            && cmd.error_string.is_none()
            && cmd.run_proc_receive & RUN_PROC_RECEIVE_RETURNED == 0
        {
            cmd.fail("proc-receive failed to report status");
            ok = false;
        }
    }
    ok
}

const REFUSE_UNCONFIGURED_DENY_MSG: &str = "By default, updating the current branch in a non-bare repository
is denied, because it will make the index and work tree inconsistent
with what you pushed, and will require 'git reset --hard' to match
the work tree to HEAD.

You can set the 'receive.denyCurrentBranch' configuration variable
to 'ignore' or 'warn' in the remote repository to allow pushing into
its current branch; however, this is not recommended unless you
arranged to update its work tree to match what you pushed in some
other way.

To squelch this message and still keep the default behaviour, set
'receive.denyCurrentBranch' configuration variable to 'refuse'.";

const REFUSE_UNCONFIGURED_DENY_DELETE_CURRENT_MSG: &str =
    "By default, deleting the current branch is denied, because the next
'git clone' won't result in any file checked out, causing confusion.

You can set 'receive.denyDeleteCurrent' configuration variable to
'warn' or 'ignore' in the remote repository to allow deleting the
current branch, with or without a warning message.

To squelch this message, you can set it to 'refuse'.";

fn push_to_deploy(oid: &ObjectId, env: &[Vec<u8>], worktree: &Worktree) -> Result<(), &'static str> {
    // diff-index with either HEAD or an empty tree
    //
    // NEEDSWORK: is_null() cannot know whether it's an unborn HEAD or a corrupt
    // ref. It works for now because it's only needed to know if we are comparing
    // HEAD or an empty tree.
    let head =
        if worktree.head_oid.is_null() { the_repository().hash_algo().empty_tree().to_string() } else { "HEAD".into() };
    let run = |args: &[&str], in_worktree: bool, show_output: bool, error| {
        let mut child = ChildProcess::new();
        child.args(args);
        child.env.extend_from_slice(env);
        if in_worktree {
            child.dir = Some(worktree.path.clone());
        }
        child.no_stdin = true;
        child.stdout_to_stderr = show_output;
        child.no_stdout = !show_output;
        child.git_cmd = true;
        if run_command(&mut child) != 0 { Err(error) } else { Ok(()) }
    };
    run(&["update-index", "-q", "--ignore-submodules", "--refresh"], true, true, "Up-to-date check failed")?;
    run(&["diff-files", "--quiet", "--ignore-submodules", "--"], true, true, "Working directory has unstaged changes")?;
    run(
        &["diff-index", "--quiet", "--cached", "--ignore-submodules", &head, "--"],
        false,
        false,
        "Working directory has staged changes",
    )?;
    run(&["read-tree", "-u", "-m", &oid.to_string()], true, false, "Could not update working tree to new HEAD")
}

fn update_worktree(oid: &ObjectId, worktree: &Worktree) -> Result<(), &'static str> {
    if worktree.is_bare {
        return Err("denyCurrentBranch = updateInstead needs a worktree");
    }
    let env = vec![xstrfmt!("GIT_DIR={}", b(&absolute_path(&worktree.git_dir())))];

    // `push_to_checkout()`
    let invoked_hook = Cell::new(false);
    let mut opt = RunHooksOpt::force_serial();
    opt.invoked_hook = Some(&invoked_hook);
    opt.env.clone_from(&env);
    opt.env.push(xstrfmt!("GIT_WORK_TREE={}", b(&absolute_path(&worktree.path))));
    opt.args.push(oid.to_string().into_bytes());
    let declined = run_hooks_opt(Some(the_repository()), "push-to-checkout", opt) != 0;
    if invoked_hook.get() {
        return if declined { Err("push-to-checkout hook declined") } else { Ok(()) };
    }
    push_to_deploy(oid, &env, worktree)
}

/// Generates the response to be sent to the client invoking
/// 'git-receive-pack(1)'.
fn generate_report(buf: &mut Vec<u8>, commands: &[Command], unpack_status: &[u8], version: ReportStatusVersion) {
    let unpack_status = if unpack_status.is_empty() { b"ok" } else { unpack_status };
    packet_buf_write(buf, format_args!("unpack {}\n", b(unpack_status)));

    for cmd in commands {
        let ref_name = b(&cmd.ref_name);
        if let Some(error) = &cmd.error_string {
            packet_buf_write(buf, format_args!("ng {} {}\n", ref_name, b(error)));
            continue;
        }
        packet_buf_write(buf, format_args!("ok {ref_name}\n"));
        if version != ReportStatusVersion::V2 {
            continue;
        }
        for (count, report) in cmd.report.iter().enumerate() {
            if count > 0 {
                packet_buf_write(buf, format_args!("ok {ref_name}\n"));
            }
            if let Some(name) = &report.ref_name {
                packet_buf_write(buf, format_args!("option refname {}\n", b(name)));
            }
            if let Some(oid) = report.old_oid {
                packet_buf_write(buf, format_args!("option old-oid {oid}\n"));
            }
            if let Some(oid) = report.new_oid {
                packet_buf_write(buf, format_args!("option new-oid {oid}\n"));
            }
            if report.forced_update {
                packet_buf_write(buf, format_args!("option forced-update\n"));
            }
        }
    }
    packet_buf_flush(buf);
}

/// `linelen` tells where the line ends in `line`.
fn queue_command(commands: &mut Vec<Command>, line: &[u8], linelen: usize) {
    let algo = the_repository().hash_algo();
    let oid = |line| parse_oid_hex(line, algo).and_then(|(oid, rest)| Some((oid, rest.strip_prefix(b" ")?)));
    let parsed = oid(line).and_then(|(old_oid, rest)| Some((old_oid, oid(rest)?)));
    let Some((old_oid, (new_oid, refname))) = parsed.filter(|(_, (_, rest))| line.len() - rest.len() <= linelen) else {
        die!("protocol error: expected old/new/ref, got '{}'", b(line));
    };
    commands.push(Command {
        error_string: None,
        report: Vec::new(),
        skip_update: false,
        did_not_exist: false,
        run_proc_receive: 0,
        index: 0,
        old_oid,
        new_oid,
        ref_name: refname[..linelen - (line.len() - refname.len())].to_vec(),
    });
}

fn read_push_options(reader: &mut PacketReader<'_>) -> Vec<Vec<u8>> {
    let mut options = Vec::new();
    while reader.read() == PacketReadStatus::Normal {
        options.push(text_line(reader).to_vec());
    }
    options
}

impl ReceivePack {
    fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let status = parse_hide_refs_config(var, value, b"receive", &mut self.hidden_refs);
        if status != 0 {
            return status;
        }
        let bool = || git_config_bool(var, value);
        match var {
            b"receive.denydeletes" => self.deny_deletes = bool(),
            b"receive.denynonfastforwards" => self.deny_non_fast_forwards = bool(),
            b"receive.fsck.skiplist" => {
                let mut path = None;
                if git_config_pathname(&mut path, var, value) != 0 {
                    return -1;
                }
                if let Some(path) = path {
                    self.add_fsck_msg_type(b"skiplist", &path);
                }
            }
            b"receive.fsckobjects" => self.receive_fsck_objects = Some(bool()),
            b"transfer.fsckobjects" => self.transfer_fsck_objects = Some(bool()),
            b"receive.denycurrentbranch" => self.deny_current_branch = parse_deny_action(var, value),
            b"receive.denydeletecurrent" => self.deny_delete_current = parse_deny_action(var, value),
            b"repack.usedeltabaseoffset" => self.prefer_ofs_delta = bool(),
            b"receive.updateserverinfo" => self.auto_update_server_info = bool(),
            b"receive.autogc" => self.auto_gc = bool(),
            b"receive.shallowupdate" => self.shallow_update = bool(),
            b"receive.certnonceseed" => return git_config_string(&mut self.cert_nonce_seed, var, value),
            b"receive.certnonceslop" => self.nonce_stamp_slop_limit = git_config_ulong(var, value, kvi),
            b"receive.advertiseatomic" => self.advertise_atomic_push = bool(),
            b"receive.advertisepushoptions" => self.advertise_push_options = bool(),
            b"receive.keepalive" => self.keepalive_in_sec = git_config_int(var, value, kvi),
            b"receive.maxinputsize" => self.max_input_size = git_config_int64(var, value, kvi),
            b"receive.procreceiverefs" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                self.proc_receive_ref_append(value);
            }
            b"transfer.advertisesid" => self.advertise_sid = bool(),
            _ => {
                let Some(msg_id) = var.strip_prefix(b"receive.fsck.") else {
                    return git_default_config(var, value, kvi);
                };
                let Some(value) = value else { return config_error_nonbool(var) };
                if is_valid_msg_type(msg_id, value) {
                    self.add_fsck_msg_type(msg_id, value);
                } else {
                    warning!("skipping unknown msg id '{}'", b(msg_id));
                }
            }
        }
        0
    }

    fn add_fsck_msg_type(&mut self, msg_id: &[u8], value: &[u8]) {
        let separator = if self.fsck_msg_types.is_empty() { '=' } else { ',' };
        addf!(self.fsck_msg_types, "{}{}={}", separator, b(msg_id), b(value));
    }

    fn show_ref(&mut self, path: &[u8], oid: &ObjectId) {
        if self.sent_capabilities {
            return packet_write_fmt(1, format_args!("{} {}\n", oid, b(path)));
        }
        let mut cap = b"report-status report-status-v2 delete-refs side-band-64k quiet".to_vec();
        if self.advertise_atomic_push {
            cap.extend_from_slice(b" atomic");
        }
        if self.prefer_ofs_delta {
            cap.extend_from_slice(b" ofs-delta");
        }
        if let Some(nonce) = &self.push_cert_nonce {
            addf!(cap, " push-cert={}", b(nonce));
        }
        if self.advertise_push_options {
            cap.extend_from_slice(b" push-options");
        }
        if self.advertise_sid {
            addf!(cap, " session-id={}", b(&trace2::session_id()));
        }
        addf!(cap, " object-format={}", the_repository().hash_algo().name());
        addf!(cap, " agent={}", b(git_user_agent_sanitized()));
        packet_write_fmt(1, format_args!("{} {}\0{}\n", oid, b(path), b(&cap)));
        self.sent_capabilities = true;
    }

    fn show_ref_cb(&mut self, ref_: &Reference<'_>, seen: &mut OidSet) {
        let path = strip_namespace(ref_.name);
        if ref_is_hidden(path, ref_.name, &self.hidden_refs) {
            return;
        }
        // Advertise refs outside our current namespace as ".have" refs, so that
        // the client can use them to minimize data transfer but will otherwise
        // ignore them.
        let new = seen.insert(ref_.oid);
        match path {
            Some(path) => self.show_ref(path, &ref_.oid),
            None if new => self.show_ref(b".have", &ref_.oid),
            None => {}
        }
    }

    fn write_head_info(&mut self) {
        let r = the_repository();
        let mut seen = OidSet::default();
        // We need access to the reference names both with and without their
        // namespace, so the exclude patterns have to carry the namespace prefix.
        let exclude_patterns: Vec<_> = hidden_refs_to_excludes(&self.hidden_refs)
            .iter()
            .map(|pattern| [get_git_namespace(), pattern].concat())
            .collect();
        let opts = RefsForEachRefOptions { exclude_patterns: &exclude_patterns, ..Default::default() };
        get_main_ref_store(r).for_each_ref_ext(&opts, &mut |ref_| {
            self.show_ref_cb(ref_, &mut seen);
            0
        });
        r.objects().for_each_alternate_ref(&mut |oid| {
            if seen.insert(*oid) {
                self.show_ref(b".have", oid);
            }
        });

        if !self.sent_capabilities {
            self.show_ref(b"capabilities^{}", &r.hash_algo().null_oid());
        }
        advertise_shallow_grafts(1);
        // EOF
        packet_flush(1);
    }

    fn proc_receive_ref_append(&mut self, value: &[u8]) {
        let (flags, mut prefix) = match value.iter().position(|&c| c == b':') {
            Some(p) => (&value[..p], &value[p + 1..]),
            None => (&b"adm"[..], value),
        };
        while let Some(rest) = prefix.strip_suffix(b"/") {
            prefix = rest;
        }
        self.proc_receive_ref.push(ProcReceiveRef {
            want_add: flags.contains(&b'a'),
            want_delete: flags.contains(&b'd'),
            want_modify: flags.contains(&b'm'),
            negative_ref: flags.contains(&b'!'),
            ref_prefix: prefix.to_vec(),
        });
    }

    fn proc_receive_ref_matches(&self, cmd: &Command) -> bool {
        let (add, delete) = (cmd.old_oid.is_null(), cmd.new_oid.is_null());
        self.proc_receive_ref.iter().any(|p| {
            if (!p.want_add && add) || (!p.want_delete && delete) || (!p.want_modify && !add && !delete) {
                return false;
            }
            let remains = cmd.ref_name.strip_prefix(&p.ref_prefix[..]);
            remains.is_some_and(|remains| remains.is_empty() || remains[0] == b'/') != p.negative_ref
        })
    }

    fn report_message(&self, prefix: &str, args: fmt::Arguments<'_>) {
        let mut msg = xstrfmt!("{}{}", prefix, args);
        msg.truncate(4095);
        msg.push(b'\n');
        if self.use_sideband != 0 {
            send_sideband(1, Some(2), &msg, self.use_sideband);
        } else {
            xwrite(2, &msg);
        }
    }

    fn rp_warning(&self, args: fmt::Arguments<'_>) {
        self.report_message("warning: ", args);
    }

    fn rp_error(&self, args: fmt::Arguments<'_>) {
        self.report_message("error: ", args);
    }

    /// Starts a thread that passes on to the sideband what is written to its
    /// `in_`.
    fn start_muxer(&self) -> Option<Async> {
        let (use_sideband, use_keepalive, keepalive) = (self.use_sideband, self.use_keepalive, self.keepalive_in_sec);
        let mut muxer = Async::default();
        muxer.in_ = -1;
        let started = start_async(&mut muxer, move |input, _| {
            copy_to_sideband(input, use_sideband, use_keepalive, keepalive);
            0
        });
        (started == 0).then_some(muxer)
    }

    /// The original stderr is saved, and stderr is redirected to the input pipe
    /// of the thread.
    fn prepare_sideband_async(&self) -> SidebandAsync {
        let thread = if self.use_sideband != 0 { self.start_muxer() } else { None };
        let mut saved_stderr = -1;
        if let Some(thread) = &thread {
            // SAFETY: only affects descriptors that are owned here.
            unsafe {
                saved_stderr = libc::dup(2);
                if saved_stderr >= 0 {
                    libc::dup2(thread.in_, 2);
                }
            }
            close(thread.in_);
        }
        SidebandAsync { thread, saved_stderr }
    }

    fn prepare_push_cert_nonce(&self, stamp: u64) -> Vec<u8> {
        let text = xstrfmt!("{}:{}", b(&self.service_dir), stamp);
        let seed = self.cert_nonce_seed.as_deref().unwrap_or_default();
        // The seed is the text, not the key. Other instances of the server compare the nonce.
        // RFC 2104 5. HMAC-SHA1 or HMAC-SHA256
        xstrfmt!("{}-{}", stamp, hmac_hash(the_repository().hash_algo(), &text, seed))
    }

    fn check_nonce(&mut self, buf: &[u8]) -> NonceStatus {
        let Some(nonce) = find_commit_header(buf, "nonce") else { return NonceStatus::Missing };
        let Some(push_cert_nonce) = &self.push_cert_nonce else { return NonceStatus::Unsolicited };
        if push_cert_nonce == nonce {
            return NonceStatus::Ok;
        }

        // Without stateless RPC, the returned nonce MUST match what we gave out
        // earlier.
        //
        // In stateless mode, we may be receiving a nonce issued by another
        // instance of the server that serving the same repository, and the
        // timestamps may not match, but the nonce-seed and dir should match, so
        // we can recompute and report the time slop.
        //
        // In addition, when a nonce issued by another instance has timestamp
        // within receive.certnonceslop seconds, we pretend as if we issued that
        // nonce when reporting to the hook.
        //
        // nonce is concat(<seconds-since-epoch>, "-", <hmac>)
        if !self.stateless_rpc || !nonce.first().is_some_and(|c| (b'1'..=b'9').contains(c)) {
            return NonceStatus::Bad;
        }
        let (stamp, len) = strtoumax(nonce, 10);
        if nonce.get(len) != Some(&b'-') {
            return NonceStatus::Bad;
        }
        let expect = self.prepare_push_cert_nonce(stamp);
        // This is not even the right size, or not what we would have signed
        // earlier.
        if nonce.len() != expect.len() || !constant_memequal(&expect, nonce) {
            return NonceStatus::Bad;
        }

        // By how many seconds is this nonce stale?  Negative value would mean it
        // was issued by another server with its clock skewed in the future.
        let ostamp = strtoumax(push_cert_nonce, 10).0;
        self.nonce_stamp_slop = (ostamp as i64).wrapping_sub(stamp as i64);
        if self.nonce_stamp_slop_limit != 0 && self.nonce_stamp_slop.unsigned_abs() <= self.nonce_stamp_slop_limit {
            // Pretend as if the received nonce (which passes the HMAC check, so
            // it is not a forged by third-party) is what we issued.
            self.push_cert_nonce = Some(nonce.to_vec());
            return NonceStatus::Ok;
        }
        NonceStatus::Slop
    }

    /// Whether there is no push certificate or its push options are the same as
    /// the others.
    fn check_cert_push_options(&self, push_options: &[Vec<u8>]) -> bool {
        let mut buf = &self.push_cert[..];
        if buf.is_empty() {
            return true;
        }
        let mut options_seen = 0;
        while let Some(option) = find_commit_header(buf, "push-option") {
            if push_options.get(options_seen).is_none_or(|expected| expected != option) {
                return false;
            }
            options_seen += 1;
            let end = option.as_ptr() as usize - buf.as_ptr() as usize + option.len();
            buf = buf.get(end + 1..).unwrap_or_default();
        }
        options_seen == push_options.len()
    }

    /// `prepare_push_cert_sha1()`
    fn prepare_push_cert(&mut self, env: &mut Vec<Vec<u8>>) {
        if self.push_cert.is_empty() {
            return;
        }
        if self.checked_cert.is_none() {
            let push_cert = std::mem::take(&mut self.push_cert);
            let oid = the_repository().objects().write_object(&push_cert, ObjectType::Blob);
            let beginning_of_gpg_sig = parse_signed_buffer(&push_cert);
            let mut sigcheck =
                SignatureCheck { payload: push_cert[..beginning_of_gpg_sig].to_vec(), ..Default::default() };
            sigcheck.check(&push_cert[beginning_of_gpg_sig..]);
            let nonce_status = self.check_nonce(&push_cert[..beginning_of_gpg_sig]);
            self.checked_cert = Some(CheckedCert { oid, sigcheck, nonce_status });
            self.push_cert = push_cert;
        }
        let Some(CheckedCert { oid: Some(oid), sigcheck, nonce_status }) = &self.checked_cert else { return };
        env.push(xstrfmt!("GIT_PUSH_CERT={}", oid));
        env.push(xstrfmt!("GIT_PUSH_CERT_SIGNER={}", b(sigcheck.signer.as_deref().unwrap_or_default())));
        env.push(xstrfmt!("GIT_PUSH_CERT_KEY={}", b(sigcheck.key.as_deref().unwrap_or_default())));
        env.push(xstrfmt!("GIT_PUSH_CERT_STATUS={}", char::from(sigcheck.result)));
        if let Some(nonce) = &self.push_cert_nonce {
            env.push(xstrfmt!("GIT_PUSH_CERT_NONCE={}", b(nonce)));
            env.push(xstrfmt!("GIT_PUSH_CERT_NONCE_STATUS={}", nonce_status.name()));
            if *nonce_status == NonceStatus::Slop {
                env.push(xstrfmt!("GIT_PUSH_CERT_NONCE_SLOP={}", self.nonce_stamp_slop));
            }
        }
    }

    fn run_receive_hook(
        &mut self,
        commands: &[Command],
        hook_name: &str,
        skip_broken: bool,
        transaction: Option<&Transaction>,
        push_options: &[Vec<u8>],
    ) -> i32 {
        if !hook_exists(Some(the_repository()), hook_name) {
            return 0;
        }

        // What the hook reads, in as many pieces as upstream writes.
        let mut lines = Vec::new();
        for cmd in commands {
            if skip_broken && (cmd.error_string.is_some() || cmd.did_not_exist) {
                continue;
            }
            if cmd.report.is_empty() {
                lines.push(xstrfmt!("{} {} {}\n", cmd.old_oid, cmd.new_oid, b(&cmd.ref_name)));
            }
            for report in &cmd.report {
                let old_oid = report.old_oid.unwrap_or(cmd.old_oid);
                let new_oid = report.new_oid.unwrap_or(cmd.new_oid);
                let ref_name = report.ref_name.as_ref().unwrap_or(&cmd.ref_name);
                lines.push(xstrfmt!("{} {} {}\n", old_oid, new_oid, b(ref_name)));
            }
        }
        // if there are no valid commands, don't invoke the hook at all.
        if lines.is_empty() {
            return 0;
        }

        let mut opt = RunHooksOpt::default();
        for (i, option) in push_options.iter().enumerate() {
            opt.env.push(xstrfmt!("GIT_PUSH_OPTION_{}={}", i, b(option)));
        }
        opt.env.push(xstrfmt!("GIT_PUSH_OPTION_COUNT={}", push_options.len()));
        if let Some(transaction) = transaction {
            opt.env.extend(transaction.env());
        }
        self.prepare_push_cert(&mut opt.env);

        let sideband_async = self.prepare_sideband_async();
        let lines = &lines;
        opt.feed_pipe = Some(Box::new(move || -> FeedPipe<'_> {
            let mut lines = lines.iter();
            Box::new(move |hook_stdin_fd| {
                let Some(line) = lines.next() else { return 1 };
                if !write_in_full(hook_stdin_fd, line) {
                    // EPIPE: the child closed the pipe
                    return if errno() == libc::EPIPE { 1 } else { -1 };
                }
                i32::from(lines.len() == 0)
            })
        }));
        let ret = run_hooks_opt(Some(the_repository()), hook_name, opt);
        sideband_async.finish();
        ret
    }

    /// Runs a hook whose stderr goes to the sideband.
    fn run_hook_with_args(&self, hook_name: &str, args: Vec<Vec<u8>>) -> i32 {
        let sideband_async = self.prepare_sideband_async();
        let code = run_hooks_opt(Some(the_repository()), hook_name, RunHooksOpt { args, ..Default::default() });
        sideband_async.finish();
        code
    }

    fn run_update_hook(&self, cmd: &Command) -> i32 {
        if !hook_exists(Some(the_repository()), "update") {
            return 0;
        }
        let args = vec![cmd.ref_name.clone(), cmd.old_oid.to_string().into(), cmd.new_oid.to_string().into()];
        self.run_hook_with_args("update", args)
    }

    fn run_update_post_hook(&self, commands: &[Command]) {
        if !hook_exists(Some(the_repository()), "post-update") {
            return;
        }
        let updated = commands.iter().filter(|cmd| cmd.error_string.is_none() && !cmd.did_not_exist);
        let args: Vec<_> = updated.map(|cmd| cmd.ref_name.clone()).collect();
        if !args.is_empty() {
            self.run_hook_with_args("post-update", args);
        }
    }

    /// The hook replaces the report.
    fn run_receive_report_hook(&self, report: &mut Vec<u8>) -> i32 {
        let Some(hook_path) = find_hook(Some(the_repository()), "receive-report") else { return 0 };
        let mut proc_ = ChildProcess::new();
        proc_.arg(hook_path);
        proc_.trace2_hook_name = Some("receive-report".into());

        let sideband_async = self.prepare_sideband_async();
        let mut out = Vec::new();
        sigchain::push_ignore(libc::SIGPIPE);
        let hint = report.len();
        let ret = pipe_command(&mut proc_, Some(report), Some((&mut out, hint)), None);
        sigchain::pop(libc::SIGPIPE);
        sideband_async.finish();

        if ret == 0 {
            *report = out;
        }
        ret
    }

    fn run_proc_receive_hook(&self, commands: &mut [Command], push_options: &[Vec<u8>]) -> bool {
        let Some(hook_path) = find_hook(Some(the_repository()), "proc-receive") else {
            self.rp_error(format_args!("cannot find hook 'proc-receive'"));
            return false;
        };
        let mut proc_ = ChildProcess::new();
        proc_.arg(hook_path);
        proc_.in_ = -1;
        proc_.out = -1;
        proc_.trace2_hook_name = Some("proc-receive".into());

        let mut muxer = None;
        if self.use_sideband != 0 {
            muxer = self.start_muxer();
            let Some(muxer) = &muxer else { return false };
            proc_.err = muxer.in_;
        }
        if start_command(&mut proc_) != 0 {
            muxer.as_mut().map(finish_async);
            return false;
        }

        sigchain::push_ignore(libc::SIGPIPE);
        let mut errmsg = Vec::new();
        let mut ok = self.talk_to_proc_receive(&proc_, commands, push_options, &mut errmsg);

        close(proc_.in_);
        close(proc_.out);
        muxer.as_mut().map(finish_async);
        if finish_command(&mut proc_) != 0 {
            ok = false;
        }
        if !errmsg.is_empty() {
            self.rp_error(format_args!("{}", b(errmsg.strip_suffix(b"\n").unwrap_or(&errmsg))));
        }
        sigchain::pop(libc::SIGPIPE);
        ok
    }

    fn talk_to_proc_receive(
        &self,
        proc_: &ChildProcess,
        commands: &mut [Command],
        push_options: &[Vec<u8>],
        errmsg: &mut Vec<u8>,
    ) -> bool {
        // Version negotiaton
        let mut reader = PacketReader::new(proc_.out, None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF);
        let mut version = 0;
        let mut hook_use_push_options = false;
        let cap: Vec<_> = [(self.use_atomic, "atomic"), (self.use_push_options, "push-options")]
            .into_iter()
            .filter_map(|(set, name)| set.then_some(name))
            .collect();
        let mut code = if cap.is_empty() {
            packet_write_fmt_gently(proc_.in_, format_args!("version=1\n"))
        } else {
            packet_write_fmt_gently(proc_.in_, format_args!("version=1\0{}\n", cap.join(" ")))
        };
        if code == 0 {
            code = packet_flush_gently(proc_.in_);
        }
        while code == 0 {
            let status = reader.read();
            if status != PacketReadStatus::Normal {
                // Check whether proc-receive exited abnormally
                if status == PacketReadStatus::Eof {
                    code = -1;
                }
                break;
            }
            let packet = reader.line().unwrap_or_default();
            if packet.len() > 8
                && let Some(value) = packet.strip_prefix(b"version=")
            {
                version = atoi(c_str(value));
                let linelen = c_str(packet).len();
                if linelen < packet.len() && parse_feature_request(c_str(&packet[linelen + 1..]), "push-options") {
                    hook_use_push_options = true;
                }
            }
        }
        if code != 0 {
            errmsg.extend_from_slice(b"fail to negotiate version with proc-receive hook");
            return false;
        }
        if version != 0 && version != 1 {
            addf!(*errmsg, "proc-receive version '{}' is not supported", version);
            return false;
        }

        // Send commands
        let scheduled = commands.iter().filter(|cmd| cmd.run_proc_receive != 0 && cmd.should_process());
        let mut written = scheduled.map(|cmd| {
            packet_write_fmt_gently(proc_.in_, format_args!("{} {} {}", cmd.old_oid, cmd.new_oid, b(&cmd.ref_name)))
        });
        if written.any(|code| code != 0) || packet_flush_gently(proc_.in_) != 0 {
            errmsg.extend_from_slice(b"fail to write commands to proc-receive hook");
            return false;
        }

        // Send push options
        if hook_use_push_options {
            let mut written =
                push_options.iter().map(|option| packet_write_fmt_gently(proc_.in_, format_args!("{}", b(option))));
            if written.any(|code| code != 0) || packet_flush_gently(proc_.in_) != 0 {
                errmsg.extend_from_slice(b"fail to write push-options to proc-receive hook");
                return false;
            }
        }

        // Read result from proc-receive
        read_proc_receive_report(&mut reader, commands, errmsg)
    }

    fn update_shallow_ref(&self, cmd: &Command, si: &mut ShallowInfo) -> bool {
        let r = the_repository();
        trace_printf_key!(&TRACE_SHALLOW, "shallow: update_shallow_ref {}\n", b(&cmd.ref_name));
        let mut extra = OidArray::default();
        for i in 0..si.used_shallow.len() {
            let used = si.used_shallow[i].as_ref().is_some_and(|map| map[cmd.index / 32] & 1 << (cmd.index % 32) != 0);
            if used
                && !delayed_reachability_test(si, i)
                && let Some(shallow) = &si.shallow
            {
                extra.append(shallow.oid[i]);
            }
        }

        let mut shallow_lock = Default::default();
        let shallow_file = setup_alternate_shallow(&mut shallow_lock, Some(&extra));
        let opt = CheckConnectedOptions { shallow_file: Some(&shallow_file), ..Default::default() };
        if check_connected(r, &mut cmd.singleton_iterator(), &opt) != 0 {
            rollback_shallow_file(r, &mut shallow_lock);
            // For the next command.
            is_repository_shallow(r);
            return false;
        }
        commit_shallow_file(r, &mut shallow_lock);

        // Make sure setup_alternate_shallow() for the next ref does not lose
        // these new roots..
        for oid in &extra.oid {
            register_shallow(r, oid);
        }
        si.shallow_ref[cmd.index] = 0;
        true
    }

    /// Whether the reference needs new shallow commits, and is to be checked in
    /// `update_shallow_ref()`.
    fn needs_shallow(&self, si: &ShallowInfo, cmd: &Command) -> bool {
        self.shallow_update && si.shallow_ref.get(cmd.index).is_some_and(|&n| n != 0)
    }

    fn update(
        &self,
        transaction: &mut RefTransaction,
        cmd: &mut Command,
        si: &mut ShallowInfo,
    ) -> Result<(), &'static str> {
        let r = the_repository();
        let name = cmd.ref_name.clone();
        let worktrees = get_worktrees(r);
        let worktree = find_shared_symref(&worktrees, b"HEAD", &name);
        let mut do_update_worktree = None;

        // only refs/... are allowed
        let flags = if cmd.new_oid.is_null() { REFNAME_ALLOW_ONELEVEL } else { 0 };
        if !name.strip_prefix(b"refs/").is_some_and(|rest| check_refname_format(rest, flags)) {
            self.rp_error(format_args!("refusing to update funny ref '{}' remotely", b(&name)));
            return Err("funny refname");
        }
        let namespaced_name = [get_git_namespace(), &name].concat();

        if let Some(worktree) = worktree.filter(|worktree| !worktree.is_bare) {
            match self.deny_current_branch {
                DenyAction::Ignore => {}
                DenyAction::Warn => self.rp_warning(format_args!("updating the current branch")),
                DenyAction::Refuse | DenyAction::Unconfigured => {
                    self.rp_error(format_args!("refusing to update checked out branch: {}", b(&name)));
                    if self.deny_current_branch == DenyAction::Unconfigured {
                        self.rp_error(format_args!("{}", translated(REFUSE_UNCONFIGURED_DENY_MSG)));
                    }
                    return Err("branch is currently checked out");
                }
                // pass -- let other checks intervene first
                DenyAction::UpdateInstead => do_update_worktree = Some(worktree),
            }
        }

        let has_object_flags = ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR;
        if !cmd.new_oid.is_null() && !r.objects().has_object(&cmd.new_oid, has_object_flags) {
            error!("unpack should have generated {}, but I can't find it!", cmd.new_oid);
            return Err("bad pack");
        }

        if !cmd.old_oid.is_null() && cmd.new_oid.is_null() {
            if self.deny_deletes && name.starts_with(b"refs/heads/") {
                self.rp_error(format_args!("denying ref deletion for {}", b(&name)));
                return Err("deletion prohibited");
            }
            if worktree.is_some() || self.head_name.as_ref() == Some(&namespaced_name) {
                match self.deny_delete_current {
                    DenyAction::Ignore => {}
                    DenyAction::Warn => self.rp_warning(format_args!("deleting the current branch")),
                    DenyAction::Refuse | DenyAction::Unconfigured | DenyAction::UpdateInstead => {
                        if self.deny_delete_current == DenyAction::Unconfigured {
                            self.rp_error(format_args!("{}", translated(REFUSE_UNCONFIGURED_DENY_DELETE_CURRENT_MSG)));
                        }
                        self.rp_error(format_args!("refusing to delete the current branch: {}", b(&name)));
                        return Err("deletion of the current branch prohibited");
                    }
                }
            }
        }

        if self.deny_non_fast_forwards
            && !cmd.new_oid.is_null()
            && !cmd.old_oid.is_null()
            && name.starts_with(b"refs/heads/")
        {
            let old_object = r.parse_object(&cmd.old_oid).and_then(|o| o.as_commit());
            let new_object = r.parse_object(&cmd.new_oid).and_then(|o| o.as_commit());
            let (Some(old_commit), Some(new_commit)) = (old_object, new_object) else {
                error!("bad sha1 objects for {}", b(&name));
                return Err("bad ref");
            };
            match repo_in_merge_bases(r, old_commit, new_commit) {
                None => exit(128),
                Some(true) => {}
                Some(false) => {
                    self.rp_error(format_args!("denying non-fast-forward {} (you should pull first)", b(&name)));
                    return Err("non-fast-forward");
                }
            }
        }
        if self.run_update_hook(cmd) != 0 {
            self.rp_error(format_args!("hook declined to update {}", b(&name)));
            return Err("hook declined");
        }

        if let Some(worktree) = do_update_worktree {
            update_worktree(&cmd.new_oid, worktree)?;
        }

        let mut err = Vec::new();
        if cmd.new_oid.is_null() {
            let mut old = Some(RefValue::Oid(&cmd.old_oid));
            if r.parse_object(&cmd.old_oid).is_none() {
                old = None;
                if get_main_ref_store(r).ref_exists(&name) {
                    self.rp_warning(format_args!("allowing deletion of corrupt ref"));
                } else {
                    self.rp_warning(format_args!("deleting a non-existent ref"));
                    cmd.did_not_exist = true;
                }
            }
            if transaction.delete(&namespaced_name, old, 0, Some(b"push"), &mut err).is_err() {
                self.rp_error(format_args!("{}", b(&err)));
                return Err("failed to delete");
            }
        } else {
            if self.needs_shallow(si, cmd) && !self.update_shallow_ref(cmd, si) {
                return Err("shallow error");
            }
            let (new, old) = (RefValue::Oid(&cmd.new_oid), RefValue::Oid(&cmd.old_oid));
            if let Err(tx_err) = transaction.update(&namespaced_name, Some(new), Some(old), 0, Some(b"push"), &mut err)
            {
                self.rp_error(format_args!("{}", b(&err)));
                return Err(match tx_err {
                    tx_err if tx_err.is_generic() => "failed to update ref",
                    tx_err => tx_err.msg(),
                });
            }
        }
        Ok(())
    }

    fn check_aliased_update(&self, commands: &mut [Command], i: usize, by_name: &HashMap<Vec<u8>, usize>) {
        let r = the_repository();
        let refname = [get_git_namespace(), &commands[i].ref_name].concat();
        let (flags, target) = match get_main_ref_store(r).resolve_ref_unsafe(&refname, 0) {
            Ok(resolved) => (resolved.flags, Some(resolved.name)),
            Err(flags) => (flags, None),
        };
        if flags & REF_ISSYMREF == 0 {
            return;
        }
        let Some(target) = target else {
            self.rp_error(format_args!("refusing update to broken symref '{}'", b(&commands[i].ref_name)));
            commands[i].skip_update = true;
            commands[i].fail("broken symref");
            return;
        };
        let Some(&dst) = strip_namespace(&target).and_then(|dst_name| by_name.get(dst_name)) else { return };

        commands[i].skip_update = true;
        if commands[i].old_oid == commands[dst].old_oid && commands[i].new_oid == commands[dst].new_oid {
            return;
        }
        commands[dst].skip_update = true;

        let abbrev = |oid: &ObjectId| repo_find_unique_abbrev(r, oid, DEFAULT_ABBREV.get());
        let describe =
            |cmd: &Command| xstrfmt!("'{}' ({}..{})", b(&cmd.ref_name), abbrev(&cmd.old_oid), abbrev(&cmd.new_oid));
        self.rp_error(format_args!(
            "refusing inconsistent update between symref {} and its target {}",
            b(&describe(&commands[i])),
            b(&describe(&commands[dst]))
        ));
        for i in [i, dst] {
            commands[i].fail("inconsistent aliased update");
        }
    }

    fn check_aliased_updates(&self, commands: &mut [Command]) {
        let mut by_name = HashMap::new();
        for (i, cmd) in commands.iter().enumerate() {
            by_name.entry(cmd.ref_name.clone()).or_insert(i);
        }
        for i in 0..commands.len() {
            if commands[i].error_string.is_none() {
                self.check_aliased_update(commands, i, &by_name);
            }
        }
    }

    fn set_connectivity_errors(&self, commands: &mut [Command], si: &ShallowInfo, transaction: Option<&Transaction>) {
        for cmd in commands {
            if self.needs_shallow(si, cmd) {
                continue;
            }
            let env = transaction.map(|t| t.env()).unwrap_or_default();
            let opt = CheckConnectedOptions { env: &env, ..Default::default() };
            if check_connected(the_repository(), &mut cmd.singleton_iterator(), &opt) != 0 {
                cmd.fail("missing necessary objects");
            }
        }
    }

    fn reject_updates_to_hidden(&self, commands: &mut [Command]) {
        for cmd in commands {
            let refname_full = [get_git_namespace(), &cmd.ref_name].concat();
            if cmd.error_string.is_none() && ref_is_hidden(Some(&cmd.ref_name), &refname_full, &self.hidden_refs) {
                cmd.fail(if cmd.new_oid.is_null() {
                    "deny deleting a hidden ref"
                } else {
                    "deny updating a hidden ref"
                });
            }
        }
    }

    fn execute_commands_non_atomic(&self, commands: &mut [Command], si: &mut ShallowInfo) {
        // Reference updates, where D/F conflicts shouldn't arise due to one
        // reference being deleted, while the other being created are treated as
        // conflicts in batched updates. This is because we don't do conflict
        // resolution inside a transaction. To mitigate this, delete references in
        // a separate batch.
        //
        // NEEDSWORK: Add conflict resolution between deletion and creation of
        // reference updates within a transaction. With that, we can combine the
        // two phases.
        for deletions in [true, false] {
            // Lazily create a transaction only when we know there are updates to
            // be added.
            let mut transaction = None;
            for cmd in &mut *commands {
                if !cmd.should_process() || cmd.run_proc_receive != 0 || cmd.new_oid.is_null() != deletions {
                    continue;
                }
                let transaction = transaction.get_or_insert_with(|| {
                    get_main_ref_store(the_repository()).transaction_begin(REF_TRANSACTION_ALLOW_FAILURE)
                });
                cmd.error_string = self.update(transaction, cmd, si).err().map(Vec::from);
            }
            let Some(mut transaction) = transaction else { continue };

            let mut err = Vec::new();
            if transaction.commit(&mut err).is_err() {
                self.rp_error(format_args!("{}", b(&err)));
                commands.iter_mut().for_each(|cmd| cmd.fail("failed to update refs"));
                continue;
            }
            let mut failed_refs = StrMap::new();
            transaction.for_each_rejected_update(|update| {
                if !update.details.is_empty() {
                    self.rp_error(format_args!("{}", b(update.details)));
                }
                failed_refs.put(update.refname, update.err.msg());
            });
            for cmd in &mut *commands {
                if let Some(error) = failed_refs.get(&cmd.ref_name) {
                    cmd.fail(error);
                }
            }
        }
    }

    fn execute_commands_atomic(&self, commands: &mut [Command], si: &mut ShallowInfo) {
        let mut transaction = get_main_ref_store(the_repository()).transaction_begin(0);
        for i in 0..commands.len() {
            let cmd = &mut commands[i];
            if !cmd.should_process() || cmd.run_proc_receive != 0 {
                continue;
            }
            if let Err(error) = self.update(&mut transaction, cmd, si) {
                cmd.fail(error);
                return fail_all(commands, "atomic push failure");
            }
        }
        let mut err = Vec::new();
        if transaction.commit(&mut err).is_err() {
            self.rp_error(format_args!("{}", b(&err)));
            fail_all(commands, "atomic transaction failed");
        }
    }

    fn execute_commands(
        &mut self,
        commands: &mut [Command],
        unpacker_error: bool,
        si: &mut ShallowInfo,
        transaction: Option<&Transaction>,
        push_options: &[Vec<u8>],
    ) {
        if unpacker_error {
            commands.iter_mut().for_each(|cmd| cmd.fail("unpacker error"));
            return;
        }

        if !self.skip_connectivity_check {
            // If the thread cannot be started, continue without relaying sideband
            let mut muxer = if self.use_sideband != 0 { self.start_muxer() } else { None };
            let err_fd = muxer.as_ref().map_or(0, |muxer| muxer.in_);
            let env = transaction.map(|t| t.env()).unwrap_or_default();
            let opt = CheckConnectedOptions {
                err_fd,
                progress: err_fd != 0 && !self.quiet,
                env: &env,
                exclude_hidden_refs_section: Some("receive"),
                ..Default::default()
            };
            // `iterate_receive_command_list()`
            let mut new_oids = commands
                .iter()
                .filter(|cmd| !self.needs_shallow(si, cmd) && !cmd.new_oid.is_null() && !cmd.skip_update)
                .map(|cmd| cmd.new_oid);
            if check_connected(the_repository(), &mut || new_oids.next(), &opt) != 0 {
                self.set_connectivity_errors(commands, si, transaction);
            }
            muxer.as_mut().map(finish_async);
        }

        self.reject_updates_to_hidden(commands);

        // Try to find commands that have special prefix in their reference names,
        // and mark them to run an external "proc-receive" hook later.
        let mut run_proc_receive = false;
        for cmd in &mut *commands {
            if cmd.should_process() && self.proc_receive_ref_matches(cmd) {
                cmd.run_proc_receive = RUN_PROC_RECEIVE_SCHEDULED;
                run_proc_receive = true;
            }
        }

        if self.run_receive_hook(commands, "pre-receive", false, transaction, push_options) != 0 {
            return fail_all(commands, "pre-receive hook declined");
        }

        // If there is no command ready to run, should return directly to destroy
        // temporary data in the quarantine area.
        if commands.iter().all(|cmd| cmd.error_string.is_some()) {
            return;
        }

        // Now we'll start writing out refs, which means the objects need to be in
        // their final positions so that other processes can see them.
        if odb_transaction_commit(transaction) != 0 {
            return fail_all(commands, "unable to migrate objects to permanent storage");
        }

        self.check_aliased_updates(commands);

        self.head_name = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0).ok().map(|r| r.name);

        if run_proc_receive && !self.run_proc_receive_hook(commands, push_options) {
            for cmd in &mut *commands {
                if cmd.error_string.is_none()
                    && cmd.run_proc_receive & RUN_PROC_RECEIVE_RETURNED == 0
                    && (cmd.run_proc_receive != 0 || self.use_atomic)
                {
                    cmd.fail("fail to run proc-receive hook");
                }
            }
        }

        if self.use_atomic {
            self.execute_commands_atomic(commands, si);
        } else {
            self.execute_commands_non_atomic(commands, si);
        }

        // `BUG_if_skipped_connectivity_check()`
        if let Some(cmd) = commands.iter().find(|cmd| cmd.should_process() && self.needs_shallow(si, cmd)) {
            BUG!("connectivity check has not been run on ref {}", b(&cmd.ref_name));
        }
    }

    /// Appends to the other commands: the check of upstream that there are none
    /// looks at the end of their list, which is always empty.
    fn queue_commands_from_cert(&self, commands: &mut Vec<Command>) {
        let push_cert = &self.push_cert[..];
        let Some(boc) = push_cert.windows(2).position(|w| w == b"\n\n") else {
            die!("malformed push certificate {}", b(&push_cert[..push_cert.len().min(100)]));
        };
        let mut boc = boc + 2;
        let eoc = parse_signed_buffer(push_cert);
        while boc < eoc {
            let eol = push_cert[boc..eoc].iter().position(|&c| c == b'\n');
            let linelen = eol.unwrap_or(eoc - boc);
            queue_command(commands, &push_cert[boc..], linelen);
            boc += linelen + 1;
        }
    }

    fn read_features(&mut self, feature_list: &[u8], version: &mut ReportStatusVersion) {
        let requested = |feature| parse_feature_request(feature_list, feature);
        if requested("report-status") {
            *version = ReportStatusVersion::V0;
        }
        if requested("report-status-v2") {
            *version = ReportStatusVersion::V2;
        }
        if requested("side-band-64k") {
            self.use_sideband = LARGE_PACKET_MAX;
        }
        self.quiet |= requested("quiet");
        self.use_atomic |= self.advertise_atomic_push && requested("atomic");
        self.use_push_options |= self.advertise_push_options && requested("push-options");

        // The messages of upstream go on until the end of the list.
        let value = |feature| {
            let mut end = 0;
            let value = parse_feature_value(feature_list, feature, &mut end)?;
            Some((value, &feature_list[end - value.len()..]))
        };
        let sha1 = HashAlgo::Sha1.name().as_bytes();
        let (hash, rest) = value("object-format").unwrap_or((sha1, sha1));
        if the_repository().hash_algo().name().as_bytes() != hash {
            die!("error: unsupported object format '{}'", b(rest));
        }
        if let Some((_, client_sid)) = value("session-id") {
            trace2::data_string("transfer", None, "client-sid", client_sid);
        }
    }

    /// Returns whether a flush packet ended the commands.
    fn read_push_cert(&mut self, reader: &mut PacketReader<'_>) -> bool {
        let saved_options = reader.options;
        reader.options &= !PACKET_READ_CHOMP_NEWLINE;
        let true_flush = loop {
            match reader.read() {
                PacketReadStatus::Flush => break true,
                PacketReadStatus::Normal => {}
                _ => die!("protocol error: got an unexpected packet"),
            }
            match text_line(reader) {
                b"push-cert-end\n" => break false, // end of cert
                line => self.push_cert.extend_from_slice(line),
            }
        };
        reader.options = saved_options;
        true_flush
    }

    fn read_head_info(
        &mut self,
        reader: &mut PacketReader<'_>,
        shallow: &mut OidArray,
        version: &mut ReportStatusVersion,
    ) -> Vec<Command> {
        let mut commands = Vec::new();
        while reader.read() == PacketReadStatus::Normal {
            let packet = reader.line().unwrap_or_default();
            let line = c_str(packet);
            if packet.len() > 8
                && let Some(hex) = line.strip_prefix(b"shallow ")
            {
                let Some(oid) = get_oid_hex(hex, the_repository().hash_algo()) else {
                    die!("protocol error: expected shallow sha, got '{}'", b(hex));
                };
                shallow.append(oid);
                continue;
            }
            if line.len() < packet.len() {
                self.read_features(c_str(&packet[line.len() + 1..]), version);
            }
            if line == b"push-cert" {
                if self.read_push_cert(reader) {
                    break;
                }
                continue;
            }
            queue_command(&mut commands, line, line.len());
        }

        if !self.push_cert.is_empty() {
            self.queue_commands_from_cert(&mut commands);
        }
        commands
    }

    fn unpack_with_sideband(&mut self, transaction: &Transaction, shallow_file: Option<&[u8]>) -> Result<(), Vec<u8>> {
        let mut opts = WritePackOpts {
            fsck_objects: self.receive_fsck_objects.or(self.transfer_fsck_objects).unwrap_or(false),
            fsck_msg_types: self.fsck_msg_types.clone(),
            max_input_size: self.max_input_size,
            shallow_file: shallow_file.map(<[u8]>::to_vec),
            reject_thin: self.reject_thin,
            quiet: self.quiet,
            err_fd: 0,
        };
        if self.use_sideband == 0 {
            return transaction.write_pack(0, &opts);
        }

        self.use_keepalive = UseKeepalive::AfterNul;
        let Some(mut muxer) = self.start_muxer() else { return Ok(()) };
        opts.err_fd = muxer.in_;
        let ret = transaction.write_pack(0, &opts);
        finish_async(&mut muxer);
        ret
    }

    fn update_shallow_info(&mut self, commands: &mut [Command], si: &mut ShallowInfo, shallow_file: Option<&[u8]>) {
        remove_nonexistent_theirs_shallow(si);
        if si.ours.is_empty() && si.theirs.is_empty() {
            self.shallow_update = false;
            return;
        }

        for cmd in commands.iter_mut().filter(|cmd| !cmd.new_oid.is_null()) {
            cmd.index = si.refs.len();
            si.refs.append(cmd.new_oid);
        }

        if self.shallow_update {
            return prepare_shallow_update(si, shallow_file.unwrap_or_default());
        }

        let mut ref_status = vec![0; si.refs.len()];
        assign_shallow_commits_to_refs(si, None, Some(&mut ref_status));
        for cmd in commands.iter_mut().filter(|cmd| !cmd.new_oid.is_null()) {
            if ref_status[cmd.index] != 0 {
                cmd.fail("shallow update not allowed");
                cmd.skip_update = true;
            }
        }
    }

    fn report(&self, commands: &mut [Command], unpack_status: &[u8], version: ReportStatusVersion) {
        let mut buf = Vec::new();
        generate_report(&mut buf, commands, unpack_status, version);
        if self.run_receive_report_hook(&mut buf) != 0 {
            buf.clear();
            commands.iter_mut().for_each(|cmd| cmd.fail("receive-report hook failed"));
            generate_report(&mut buf, commands, unpack_status, version);
        }
        if self.use_sideband != 0 {
            send_sideband(1, Some(1), &buf, self.use_sideband);
        } else {
            write_or_die(1, &buf);
        }
    }

    fn receive(
        &mut self,
        reader: &mut PacketReader<'_>,
        mut commands: Vec<Command>,
        shallow: OidArray,
        version: ReportStatusVersion,
    ) {
        let r = the_repository();
        let push_options = if self.use_push_options { read_push_options(reader) } else { Vec::new() };
        if !self.check_cert_push_options(&push_options) {
            commands.iter_mut().for_each(|cmd| cmd.fail("inconsistent push options"));
        }

        let mut si = ShallowInfo::new(Some(shallow));
        if si.ours.is_empty() && si.theirs.is_empty() {
            self.shallow_update = false;
        }
        let mut transaction = None;
        let mut unpack_status = Vec::new();
        // `delete_only()`
        if !commands.iter().all(|cmd| cmd.new_oid.is_null()) {
            let alt_shallow_file =
                (!si.ours.is_empty() || !si.theirs.is_empty()).then(|| setup_temporary_shallow(si.shallow.as_ref()));
            transaction = r.objects().transaction_begin(ODB_TRANSACTION_RECEIVE);
            match &transaction {
                None => unpack_status.extend_from_slice(b"unable to start object transaction"),
                Some(transaction) => {
                    if let Err(err) = self.unpack_with_sideband(transaction, alt_shallow_file.as_deref()) {
                        unpack_status = err;
                    }
                }
            }
            self.update_shallow_info(&mut commands, &mut si, alt_shallow_file.as_deref());
        }
        self.use_keepalive = UseKeepalive::Always;
        self.execute_commands(&mut commands, !unpack_status.is_empty(), &mut si, transaction.as_ref(), &push_options);
        odb_transaction_finalize(transaction);

        sigchain::push_ignore(libc::SIGPIPE);
        if version != ReportStatusVersion::Unknown {
            self.report(&mut commands, &unpack_status, version);
        }
        sigchain::pop(libc::SIGPIPE);

        self.run_receive_hook(&commands, "post-receive", true, None, &push_options);
        self.run_update_post_hook(&commands);
        if self.auto_gc {
            let mut proc_ = ChildProcess::new();
            if prepare_auto_maintenance(r, true, &mut proc_) {
                proc_.no_stdin = true;
                proc_.stdout_to_stderr = true;
                proc_.err = if self.use_sideband != 0 { -1 } else { 0 };
                if start_command(&mut proc_) == 0 {
                    if self.use_sideband != 0 {
                        copy_to_sideband(proc_.err, self.use_sideband, self.use_keepalive, self.keepalive_in_sec);
                    }
                    finish_command(&mut proc_);
                }
            }
        }
        if self.auto_update_server_info {
            update_server_info(r, false);
        }
    }
}

impl SidebandAsync {
    /// Restores the original stderr and waits for the thread to finish.
    fn finish(self) {
        if self.saved_stderr >= 0 {
            // SAFETY: only affects descriptors that are owned here.
            unsafe { libc::dup2(self.saved_stderr, 2) };
            close(self.saved_stderr);
        }
        if let Some(mut thread) = self.thread {
            finish_async(&mut thread);
        }
    }
}

fn prepare_shallow_update(si: &mut ShallowInfo, shallow_file: &[u8]) {
    let nr = si.shallow.as_ref().map_or(0, OidArray::len);
    let mut used_shallow = vec![None; nr];
    assign_shallow_commits_to_refs(si, Some(&mut used_shallow), None);

    si.need_reachability_test = vec![false; nr];
    si.reachable = vec![false; nr];
    si.shallow_ref = vec![0; si.refs.len()];
    for (i, used) in used_shallow.iter().enumerate() {
        let Some(bitmap) = used else { continue };
        for (k, count) in si.shallow_ref.iter_mut().enumerate() {
            *count += i32::from(bitmap[k / 32] & 1 << (k % 32) != 0);
        }
        // true for those associated with some refs and belong in "ours" list aka
        // "step 7 not done yet"
        si.need_reachability_test[i] = si.ours.contains(&i) && bitmap.iter().any(|&word| word != 0);
    }
    si.used_shallow = used_shallow;

    // keep hooks happy by forcing a temporary shallow file via env variable
    // because we can't add --shallow-file to every command. check_connected()
    // will be done with true .git/shallow though.
    setenv("GIT_SHALLOW_FILE", shallow_file);
}

pub fn cmd_receive_pack(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let quiet = Cell::new(0i32);
    let skip_connectivity_check = Cell::new(false);
    let stateless_rpc = Cell::new(false);
    let advertise_refs = Cell::new(false);
    let reject_thin = Cell::new(false);
    let options = [
        opt_quiet(&quiet, "quiet"),
        opt_hidden_bool(0, "skip-connectivity-check", &skip_connectivity_check, ""),
        opt_hidden_bool(0, "stateless-rpc", &stateless_rpc, ""),
        opt_hidden_bool(0, "http-backend-info-refs", &advertise_refs, ""),
        opt_alias(0, "advertise-refs", "http-backend-info-refs"),
        opt_hidden_bool(0, "reject-thin-pack-for-testing", &reject_thin, ""),
    ];

    packet_trace_identity(b"receive-pack");

    parse_options(&mut args, prefix, &options, USAGE, 0);
    if args.len() > 1 {
        usage_msg_opt(tr!("too many arguments"), USAGE, &options);
    }
    let Some(service_dir) = args.pop() else {
        usage_msg_opt(tr!("you must specify a directory"), USAGE, &options);
    };

    let mut data = ReceivePack {
        deny_deletes: false,
        deny_non_fast_forwards: false,
        deny_current_branch: DenyAction::Unconfigured,
        deny_delete_current: DenyAction::Unconfigured,
        receive_fsck_objects: None,
        transfer_fsck_objects: None,
        fsck_msg_types: Vec::new(),
        advertise_atomic_push: true,
        advertise_push_options: false,
        advertise_sid: false,
        max_input_size: 0,
        use_sideband: 0,
        use_atomic: false,
        use_push_options: false,
        quiet: quiet.get() != 0,
        prefer_ofs_delta: true,
        auto_update_server_info: false,
        auto_gc: true,
        reject_thin: reject_thin.get(),
        skip_connectivity_check: skip_connectivity_check.get(),
        stateless_rpc: stateless_rpc.get(),
        service_dir,
        head_name: None,
        sent_capabilities: false,
        shallow_update: false,
        push_cert: Vec::new(),
        checked_cert: None,
        push_cert_nonce: None,
        cert_nonce_seed: None,
        hidden_refs: Vec::new(),
        nonce_stamp_slop: 0,
        nonce_stamp_slop_limit: 0,
        use_keepalive: UseKeepalive::Never,
        keepalive_in_sec: 5,
        proc_receive_ref: Vec::new(),
    };

    setup_path();

    let r = the_repository();
    if enter_repo(r, &data.service_dir, 0).is_none() {
        die!("'{}' does not appear to be a git repository", b(&data.service_dir));
    }

    repo_config(Some(r), &mut |var, value, kvi| data.config(var, value, kvi));
    if data.cert_nonce_seed.is_some() {
        data.push_cert_nonce = Some(data.prepare_push_cert_nonce(time_now() as u64));
    }

    // push support for protocol v2 has not been implemented yet, so ignore the
    // request to use v2 and fallback to using v0. v1 is just the original
    // protocol with a version string.
    let advertise = advertise_refs.get() || !data.stateless_rpc;
    if determine_protocol_version_server() == ProtocolVersion::V1 && advertise {
        packet_write_fmt(1, format_args!("version 1\n"));
    }
    if advertise {
        data.write_head_info();
    }
    if advertise_refs.get() {
        return 0;
    }

    let mut reader = PacketReader::new(0, None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET);
    let mut shallow = OidArray::default();
    let mut version = ReportStatusVersion::Unknown;
    let commands = data.read_head_info(&mut reader, &mut shallow, &mut version);
    if !commands.is_empty() {
        data.receive(&mut reader, commands, shallow, version);
    }
    if data.use_sideband != 0 {
        packet_flush(1);
    }
    0
}
