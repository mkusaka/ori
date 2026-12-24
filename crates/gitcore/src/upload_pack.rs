//! Serving fetches: the server side of the pack protocol. Ported from
//! upload-pack.c.

use crate::abspath::{is_absolute_path, realpath_gently};
use crate::alloc::ObjectRef;
use crate::commit::{CommitList, for_each_commit_graft, list_iter};
use crate::commit_graph::{disable_commit_graph, lookup_commit_in_graph};
use crate::commit_reach::can_all_from_reach_with_flag;
use crate::config::{
    KeyValueInfo, config_error_nonbool, git_config_bool, git_config_int, git_config_string, git_config_ulong,
    git_protected_config, parse_config_key, repo_config,
};
use crate::connect::{parse_feature_request, parse_feature_value, text_line};
use crate::environment::{get_git_namespace, strip_namespace};
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::json_writer::JsonWriter;
use crate::list_objects_filter_options::{ListObjectsFilterChoice, ListObjectsFilterOptions};
use crate::object::{
    ObjectArray, ObjectType, PARSE_OBJECT_DISCARD_TREE, PARSE_OBJECT_SKIP_HASH_CHECK, add_object_array,
};
use crate::odb::{GeneratePackOptions, PackProgress};
use crate::oidset::OidSet;
use crate::parse::{git_env_bool, strtoimax, strtoumax};
use crate::pkt_line::{
    DEFAULT_PACKET_MAX, LARGE_PACKET_DATA_MAX, LARGE_PACKET_MAX, PACKET_READ_CHOMP_NEWLINE,
    PACKET_READ_DIE_ON_ERR_PACKET, PACKET_READ_GENTLE_ON_EOF, PacketReadStatus, PacketReader, PacketWriter,
    packet_delim, packet_flush, packet_fwrite, packet_fwrite_fmt, packet_write_fmt,
};
use crate::promisor_remote::repo_has_accepted_promisor_remote;
use crate::refs::{
    REF_ISSYMREF, Reference, RefsForEachRefOptions, expand_ref, get_main_ref_store, hidden_refs_to_excludes,
    parse_hide_refs_config, ref_is_hidden,
};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::setup::path_allowlist_config_apply;
use crate::shallow::{
    INFINITE_DEPTH, advertise_shallow_grafts, get_shallow_commits, get_shallow_commits_by_rev_list,
    is_repository_shallow, register_shallow, unregister_shallow,
};
use crate::sideband::send_sideband;
use crate::sigchain;
use crate::stdio::{Stream, exit, stdout};
use crate::strmap::StrMap;
use crate::trace::getnanotime;
use crate::trace2;
use crate::usage::{b, errno};
use crate::version::git_user_agent_sanitized;
use crate::wrapper::{close, read_in_full, sleep_millisec, xread, xwrite};
use crate::write_or_die::{fflush_or_die, write_or_die};
use std::collections::BTreeMap;
use std::fmt;

// Remember to update object flag allocation in object.h
const THEY_HAVE: u32 = 1 << 11;
const OUR_REF: u32 = 1 << 12;
const WANTED: u32 = 1 << 13;
const COMMON_KNOWN: u32 = 1 << 14;

const SHALLOW: u32 = 1 << 16;
const NOT_SHALLOW: u32 = 1 << 17;
const CLIENT_SHALLOW: u32 = 1 << 18;
const HIDDEN_REF: u32 = 1 << 19;

const ALL_FLAGS: u32 =
    THEY_HAVE | OUR_REF | WANTED | COMMON_KNOWN | SHALLOW | NOT_SHALLOW | CLIENT_SHALLOW | HIDDEN_REF;

// `enum allow_uor`: allowed unadvertised object requests

/// Allow specifying sha1 if it is a ref tip.
const ALLOW_TIP_SHA1: u32 = 0x01;
/// Allow request of a sha1 if it is reachable from a ref (possibly hidden ref).
const ALLOW_REACHABLE_SHA1: u32 = 0x02;
/// Allow request of any sha1. Implies ALLOW_TIP_SHA1 and ALLOW_REACHABLE_SHA1.
const ALLOW_ANY_SHA1: u32 = 0x07;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MultiAck {
    No,
    Simple,
    Detailed,
}

/// `struct upload_pack_data`
struct UploadPack {
    symref: Vec<(Vec<u8>, Vec<u8>)>, // v0 only
    want_obj: ObjectArray,
    have_obj: ObjectArray,
    wanted_refs: StrMap<ObjectId>, // v2 only
    hidden_refs: Vec<Vec<u8>>,

    shallows: ObjectArray,
    deepen_not: OidSet,
    extra_edge_obj: ObjectArray,
    depth: i32,
    deepen_since: u64,
    deepen_rev_list: bool,
    deepen_relative: bool,
    keepalive: i32,
    shallow_nr: usize,
    oldest_have: u64,

    timeout: u32,        // v0 only
    multi_ack: MultiAck, // v0 only

    /// 0 for no sideband, otherwise DEFAULT_PACKET_MAX or LARGE_PACKET_MAX
    use_sideband: usize,

    uri_protocols: Vec<Vec<u8>>,
    allow_uor: u32,

    filter_options: ListObjectsFilterOptions,
    allowed_filters: BTreeMap<Vec<u8>, bool>,

    writer: PacketWriter,

    pack_objects_hook: Option<Vec<u8>>,

    stateless_rpc: bool,               // v0 only
    no_done: bool,                     // v0 only
    daemon_mode: bool,                 // v0 only
    filter_capability_requested: bool, // v0 only

    use_thin_pack: bool,
    use_ofs_delta: bool,
    no_progress: bool,
    use_include_tag: bool,
    wait_for_done: bool,
    allow_filter: bool,
    allow_filter_fallback: bool,
    tree_filter_max_depth: u64,

    done: bool,                // v2 only
    allow_ref_in_want: bool,   // v2 only
    allow_sideband_all: bool,  // v2 only
    seen_haves: bool,          // v2 only
    allow_packfile_uris: bool, // v2 only
    advertise_sid: bool,
    sent_capabilities: bool,
}

fn reset_timeout(timeout: u32) {
    // SAFETY: only sets a timer.
    unsafe { libc::alarm(timeout) };
}

fn send_client_data(fd: i32, data: &[u8], use_sideband: usize) {
    if use_sideband != 0 {
        return send_sideband(1, Some(fd as u8), data, use_sideband);
    }
    // 3 is an emergency quit
    if fd == 2 || fd == 3 {
        // XXX: are we happy to lose stuff here?
        xwrite(2, data);
        return;
    }
    write_or_die(fd, data);
}

/// `struct output_state`
struct OutputState {
    /// We do writes no bigger than LARGE_PACKET_DATA_MAX - 1, because with
    /// sideband-64k the band designator takes up 1 byte of space. Because
    /// `relay_pack_data` keeps the last byte to itself, we make the buffer 1
    /// byte bigger than the intended maximum write size.
    buffer: Vec<u8>,
    used: usize,
    packfile_uris_started: bool,
    packfile_started: bool,
}

impl OutputState {
    /// Sends what is buffered but the last byte.
    fn send_all_but_last(&mut self, use_sideband: usize) {
        send_client_data(1, &self.buffer[..self.used - 1], use_sideband);
        self.buffer[0] = self.buffer[self.used - 1];
        self.used = 1;
    }

    /// Returns the result of reading, and whether data was sent.
    ///
    /// We keep the last byte to ourselves in case we detect broken rev-list, so
    /// that we can leave the stream corrupted. This is unfortunate --
    /// unpack-objects would happily accept a valid packdata with trailing
    /// garbage, so appending garbage after we pass all the pack data is not good
    /// enough to signal breakage to downstream.
    fn relay_pack_data(
        &mut self,
        pack_objects_out: i32,
        use_sideband: usize,
        write_packfile_line: bool,
    ) -> (isize, bool) {
        let mut did_send_data = false;
        let readsz = xread(pack_objects_out, &mut self.buffer[self.used..]);
        if readsz < 0 {
            return (readsz, did_send_data);
        }
        self.used += readsz as usize;

        while !self.packfile_started {
            if self.buffer[..self.used].starts_with(b"PACK") {
                self.packfile_started = true;
                if write_packfile_line {
                    if self.packfile_uris_started {
                        packet_delim(1);
                    }
                    packet_write_fmt(1, format_args!("\x01packfile\n"));
                    did_send_data = true;
                }
                break;
            }
            // Incomplete line.
            let Some(p) = self.buffer[..self.used].iter().position(|&c| c == b'\n') else {
                return (readsz, did_send_data);
            };
            if !self.packfile_uris_started {
                self.packfile_uris_started = true;
                if !write_packfile_line {
                    BUG!("packfile_uris requires sideband-all");
                }
                packet_write_fmt(1, format_args!("\x01packfile-uris\n"));
            }
            packet_write_fmt(1, format_args!("\x01{}\n", b(&self.buffer[..p])));
            did_send_data = true;
            self.buffer.copy_within(p + 1..self.used, 0);
            self.used -= p + 1;
        }

        // Make sure that we buffer some data before sending it to the client.
        // This significantly reduces the number of write(3p) syscalls.
        if readsz != 0 && self.used < self.buffer.len() * 2 / 3 {
            return (readsz, did_send_data);
        }

        if self.used > 1 {
            self.send_all_but_last(use_sideband);
        } else {
            send_client_data(1, &self.buffer[..self.used], use_sideband);
            self.used = 0;
        }
        (readsz, true)
    }
}

fn allow_hidden_refs(allow_uor: u32) -> bool {
    allow_uor & ALLOW_ANY_SHA1 == ALLOW_ANY_SHA1 || allow_uor & (ALLOW_TIP_SHA1 | ALLOW_REACHABLE_SHA1) == 0
}

fn is_our_ref(o: ObjectRef, allow_uor: u32) -> bool {
    o.has(if allow_hidden_refs(allow_uor) { 0 } else { HIDDEN_REF } | OUR_REF)
}

/// If it succeeds, it's up to the caller to close `cmd.out`.
fn do_reachable_revlist(cmd: &mut ChildProcess, src: &ObjectArray, allow_uor: u32) -> bool {
    let objects = &the_repository().parsed_objects;
    cmd.args(["rev-list", "--stdin"]);
    cmd.git_cmd = true;
    cmd.no_stderr = true;
    cmd.in_ = -1;
    cmd.out = -1;

    // If the next rev-list --stdin encounters an unknown commit, it
    // terminates, which will cause SIGPIPE in the write loop below.
    sigchain::push_ignore(libc::SIGPIPE);
    let started = start_command(cmd) == 0;
    let mut ok = started;
    if started {
        let mut cmd_in = Stream::from_fd(cmd.in_);
        for i in (0..objects.max_index()).rev() {
            if let Some(o) = objects.indexed(i).filter(|&o| is_our_ref(o, allow_uor)) {
                cmd_in.printf(format_args!("^{}\n", o.oid));
            }
        }
        for entry in src.iter().filter(|entry| !is_our_ref(entry.item, allow_uor)) {
            cmd_in.printf(format_args!("{}\n", entry.item.oid));
        }
        cmd_in.flush();
        ok = !cmd_in.error();
        cmd_in.close();
        cmd.in_ = -1;
    }
    sigchain::pop(libc::SIGPIPE);
    if started && !ok {
        close(cmd.out);
        cmd.out = -1;
    }
    ok
}

fn has_unreachable(src: &ObjectArray, allow_uor: u32) -> bool {
    let mut cmd = ChildProcess::new();
    if !do_reachable_revlist(&mut cmd, src, allow_uor) {
        return true;
    }
    // The commits out of the rev-list are not ancestors of our ref.
    let found = read_in_full(cmd.out, &mut [0]) != 0;
    close(cmd.out);
    // rev-list may have died by encountering a bad commit in the history, in
    // which case we do want to bail out even when it showed no commit.
    //
    // Otherwise, all the non-tip ones are ancestors of what we advertised.
    found || finish_command(&mut cmd) != 0
}

/// Returns whether the ref is hidden.
fn mark_our_ref(refname: Option<&[u8]>, refname_full: &[u8], oid: &ObjectId, hidden_refs: &[Vec<u8>]) -> bool {
    let o = the_repository().lookup_unknown_object(oid);
    let hidden = ref_is_hidden(refname, refname_full, hidden_refs);
    o.set_flags(if hidden { HIDDEN_REF } else { OUR_REF });
    hidden
}

impl UploadPack {
    /// `upload_pack_data_init()`
    fn new() -> UploadPack {
        UploadPack {
            symref: Vec::new(),
            want_obj: ObjectArray::new(),
            have_obj: ObjectArray::new(),
            wanted_refs: StrMap::new(),
            hidden_refs: Vec::new(),
            shallows: ObjectArray::new(),
            deepen_not: OidSet::default(),
            extra_edge_obj: ObjectArray::new(),
            depth: 0,
            deepen_since: 0,
            deepen_rev_list: false,
            deepen_relative: false,
            keepalive: 5,
            shallow_nr: 0,
            oldest_have: 0,
            timeout: 0,
            multi_ack: MultiAck::No,
            use_sideband: 0,
            uri_protocols: Vec::new(),
            allow_uor: 0,
            filter_options: ListObjectsFilterOptions::default(),
            allowed_filters: BTreeMap::new(),
            writer: PacketWriter::new(1),
            pack_objects_hook: None,
            stateless_rpc: false,
            no_done: false,
            daemon_mode: false,
            filter_capability_requested: false,
            use_thin_pack: false,
            use_ofs_delta: false,
            no_progress: false,
            use_include_tag: false,
            wait_for_done: false,
            allow_filter: false,
            allow_filter_fallback: true,
            tree_filter_max_depth: u64::MAX,
            done: false,
            allow_ref_in_want: false,
            allow_sideband_all: false,
            seen_haves: false,
            allow_packfile_uris: false,
            advertise_sid: false,
            sent_capabilities: false,
        }
    }

    fn fail(&self) -> ! {
        let abort_msg = "aborting due to possible repository corruption on the remote side.";
        send_client_data(3, abort_msg.as_bytes(), self.use_sideband);
        die!("git upload-pack: {}", abort_msg);
    }

    fn create_pack_file(&mut self, with_uri_protocols: bool) {
        let r = the_repository();
        let mut opts = GeneratePackOptions::default();
        if self.shallow_nr != 0 {
            for_each_commit_graft(r, &mut |graft| {
                if graft.parents.is_none() {
                    opts.shallows.append(graft.oid);
                }
                0
            });
            opts.shallow = true;
        }
        opts.wants.oid.extend(self.want_obj.iter().map(|entry| entry.item.oid));
        opts.haves.oid.extend(self.have_obj.iter().chain(&self.extra_edge_obj).map(|entry| entry.item.oid));

        opts.thin = self.use_thin_pack;
        if !self.no_progress {
            opts.progress = PackProgress::Standard;
        }
        opts.ofs_delta = self.use_ofs_delta;
        opts.include_tag = self.use_include_tag;
        opts.missing_allow_promisor = repo_has_accepted_promisor_remote(r);
        if self.filter_options.choice != ListObjectsFilterChoice::Disabled {
            opts.filter_spec = Some(self.filter_options.expand_spec().to_vec());
        }
        if with_uri_protocols {
            opts.uri_protocols.clone_from(&self.uri_protocols);
        }
        opts.pack_objects_hook.clone_from(&self.pack_objects_hook);
        opts.pack_fd = -1;
        opts.progress_fd = -1;

        let Some(mut generator) = r.objects().generate_pack(&opts) else {
            die!("git upload-pack: unable to generate pack");
        };
        drop(opts);

        let mut output_state = OutputState {
            buffer: vec![0; LARGE_PACKET_DATA_MAX],
            used: 0,
            packfile_uris_started: false,
            packfile_started: false,
        };
        let mut last_sent_ms = 0;

        // We read from generator.err to capture stderr output for the progress
        // bar, and generator.out to capture the pack data.
        loop {
            let now_ms = getnanotime() / 1_000_000;
            if last_sent_ms == 0 {
                last_sent_ms = now_ms;
            }
            reset_timeout(self.timeout);

            let mut pfd: Vec<libc::pollfd> = Vec::with_capacity(2);
            for fd in [generator.out, generator.err] {
                if fd >= 0 {
                    pfd.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
                }
            }
            if pfd.is_empty() {
                break;
            }

            let polltimeout_ms = if self.keepalive < 0 {
                -1
            } else {
                // The polling timeout needs to be adjusted based on the time we
                // have sent our last package. The longer it's been in the past,
                // the shorter the timeout becomes until we eventually don't block
                // at all.
                let elapsed = now_ms.wrapping_sub(last_sent_ms);
                ((self.keepalive.wrapping_mul(1000) as u64).wrapping_sub(elapsed) as i32).max(0)
            };

            // SAFETY: `pfd` is valid for the call.
            let ret = unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, polltimeout_ms) };
            if ret < 0 {
                if errno() != libc::EINTR {
                    error_errno!("poll failed, resuming");
                    sleep_millisec(1000);
                }
                continue;
            }
            let ready =
                |fd: i32| fd >= 0 && pfd.iter().any(|p| p.fd == fd && p.revents & (libc::POLLIN | libc::POLLHUP) != 0);

            if ready(generator.err) {
                // Status ready; we ship that in the side-band or dump to the
                // standard error.
                let mut progress = [0; 128];
                match xread(generator.err, &mut progress) {
                    0 => {
                        close(generator.err);
                        generator.err = -1;
                    }
                    sz if sz > 0 => {
                        send_client_data(2, &progress[..sz as usize], self.use_sideband);
                        last_sent_ms = now_ms;
                    }
                    _ => self.fail(),
                }
                // give priority to status messages
                continue;
            }

            if ready(generator.out) {
                let (result, did_send_data) =
                    output_state.relay_pack_data(generator.out, self.use_sideband, with_uri_protocols);
                if result == 0 {
                    close(generator.out);
                    generator.out = -1;
                } else if result < 0 {
                    self.fail();
                }
                if did_send_data {
                    last_sent_ms = now_ms;
                }
            }

            // We hit the keepalive timeout without saying anything. If we have
            // pending data we flush it out to the caller now. Otherwise, we send
            // an empty message on the data sideband just to let the other side
            // know we're still working on it, but don't have any data yet.
            //
            // If we don't have a sideband channel, there's no room in the
            // protocol to say anything, so those clients are just out of luck.
            if ret == 0 && self.use_sideband != 0 {
                if output_state.packfile_started && output_state.used > 1 {
                    output_state.send_all_but_last(self.use_sideband);
                } else {
                    write_or_die(1, b"0005\x01");
                }
                last_sent_ms = now_ms;
            }
        }

        if generator.finish() != 0 {
            error!("git upload-pack: git-pack-objects died with error.");
            self.fail();
        }

        // flush the data
        if output_state.used > 0 {
            send_client_data(1, &output_state.buffer[..output_state.used], self.use_sideband);
        }
        if self.use_sideband != 0 {
            packet_flush(1);
        }
    }

    fn do_got_oid(&mut self, oid: &ObjectId) {
        let flags = PARSE_OBJECT_SKIP_HASH_CHECK | PARSE_OBJECT_DISCARD_TREE;
        let Some(o) = the_repository().parse_object_with_flags(oid, flags) else { die!("oops ({})", oid) };
        if let Some(commit) = o.as_commit() {
            if self.oldest_have == 0 || commit.date() < self.oldest_have {
                self.oldest_have = commit.date();
            }
            for parent in list_iter(commit.parents()) {
                parent.object.set_flags(THEY_HAVE);
            }
        }
        if !o.has(THEY_HAVE) {
            o.set_flags(THEY_HAVE);
            add_object_array(o, None, &mut self.have_obj);
        }
    }

    /// Returns the object name, and whether we have the object.
    fn got_oid(&mut self, hex: &[u8]) -> (ObjectId, bool) {
        let r = the_repository();
        let Some(oid) = get_oid_hex(hex, r.hash_algo()) else {
            die!("git upload-pack: expected SHA1 object, got '{}'", b(hex));
        };
        let has = r.objects().has_object(&oid, 0);
        if has {
            self.do_got_oid(&oid);
        }
        (oid, has)
    }

    fn ok_to_give_up(&self) -> bool {
        !self.have_obj.is_empty()
            && can_all_from_reach_with_flag(
                the_repository(),
                &self.want_obj,
                THEY_HAVE,
                COMMON_KNOWN,
                self.oldest_have,
                0,
            )
    }

    fn get_common_commits(&mut self, reader: &mut PacketReader<'_>) {
        let mut last_oid = the_repository().hash_algo().null_oid();
        let mut got_common = false;
        let mut got_other = false;
        let mut sent_ready = false;

        loop {
            reset_timeout(self.timeout);
            if reader.read() != PacketReadStatus::Normal {
                if self.multi_ack == MultiAck::Detailed && got_common && !got_other && self.ok_to_give_up() {
                    sent_ready = true;
                    packet_write_fmt(1, format_args!("ACK {last_oid} ready\n"));
                }
                if self.have_obj.is_empty() || self.multi_ack != MultiAck::No {
                    packet_write_fmt(1, format_args!("NAK\n"));
                }
                if self.no_done && sent_ready {
                    packet_write_fmt(1, format_args!("ACK {last_oid}\n"));
                    return;
                }
                if self.stateless_rpc {
                    exit(0);
                }
                got_common = false;
                got_other = false;
                continue;
            }
            let line = text_line(reader);
            if let Some(arg) = line.strip_prefix(b"have ") {
                let (oid, has) = self.got_oid(arg);
                if has {
                    got_common = true;
                    last_oid = oid;
                    match self.multi_ack {
                        MultiAck::Detailed => packet_write_fmt(1, format_args!("ACK {oid} common\n")),
                        MultiAck::Simple => packet_write_fmt(1, format_args!("ACK {oid} continue\n")),
                        MultiAck::No if self.have_obj.len() == 1 => packet_write_fmt(1, format_args!("ACK {oid}\n")),
                        MultiAck::No => {}
                    }
                } else {
                    // they have what we do not
                    got_other = true;
                    if self.multi_ack != MultiAck::No && self.ok_to_give_up() {
                        if self.multi_ack == MultiAck::Detailed {
                            sent_ready = true;
                            packet_write_fmt(1, format_args!("ACK {oid} ready\n"));
                        } else {
                            packet_write_fmt(1, format_args!("ACK {oid} continue\n"));
                        }
                    }
                }
                continue;
            }
            if line == b"done" {
                if self.have_obj.is_empty() {
                    packet_write_fmt(1, format_args!("NAK\n"));
                } else if self.multi_ack != MultiAck::No {
                    packet_write_fmt(1, format_args!("ACK {last_oid}\n"));
                }
                return;
            }
            die!("git upload-pack: expected SHA1 list, got '{}'", b(line));
        }
    }

    /// `for_each_namespaced_ref_1()`
    fn for_each_namespaced_ref(&mut self, f: fn(&mut UploadPack, &Reference<'_>)) {
        // If `allow_uor` allows fetching hidden refs, we need to mark all
        // references (including hidden ones), to check in `is_our_ref()`.
        //
        // Otherwise, we only care about whether each reference's object has the
        // OUR_REF bit set or not, so do not need to visit hidden references.
        let hidden_refs = self.hidden_refs.clone();
        let exclude_patterns =
            if allow_hidden_refs(self.allow_uor) { hidden_refs_to_excludes(&hidden_refs) } else { &[] };
        let opts =
            RefsForEachRefOptions { namespace: Some(get_git_namespace()), exclude_patterns, ..Default::default() };
        get_main_ref_store(the_repository()).for_each_ref_ext(&opts, &mut |ref_| {
            f(self, ref_);
            0
        });
    }

    fn check_non_tip(&self) {
        // In the normal in-process case without
        // uploadpack.allowReachableSHA1InWant, non-tip requests can never
        // happen.
        if (self.stateless_rpc || self.allow_uor & ALLOW_REACHABLE_SHA1 != 0)
            && !has_unreachable(&self.want_obj, self.allow_uor)
        {
            // All the non-tip ones are ancestors of what we advertised
            return;
        }
        // Pick one of them (we know there at least is one)
        if let Some(entry) = self.want_obj.iter().find(|entry| !is_our_ref(entry.item, self.allow_uor)) {
            error!("git upload-pack: not our ref {}", entry.item.oid);
            self.writer.error(format_args!("upload-pack: not our ref {}", entry.item.oid));
            exit(128);
        }
    }

    fn send_shallow(&mut self, result: CommitList) {
        for commit in list_iter(result) {
            let object = &commit.object;
            if !object.has(CLIENT_SHALLOW | NOT_SHALLOW) {
                self.writer.write(format_args!("shallow {}", object.oid));
                register_shallow(the_repository(), &object.oid);
                self.shallow_nr += 1;
            }
        }
    }

    fn send_unshallow(&mut self) {
        let r = the_repository();
        for entry in &self.shallows {
            let object = entry.item;
            if object.has(NOT_SHALLOW) {
                self.writer.write(format_args!("unshallow {}", object.oid));
                object.clear_flags(CLIENT_SHALLOW);
                // We want to _register_ "object" as shallow, but we also need to
                // traverse object's parents to deepen a shallow clone. Unregister
                // it for now so we can parse and add the parents to the want
                // list, then re-register it.
                unregister_shallow(r, &object.oid);
                object.set_parsed(false);
                let Some(commit) = object.as_commit() else { BUG!("{} is not a commit", object.oid) };
                commit.parse_or_die();
                for parent in list_iter(commit.parents()) {
                    add_object_array(parent.obj(), None, &mut self.want_obj);
                }
                add_object_array(object, None, &mut self.extra_edge_obj);
            }
            // make sure commit traversal conforms to client
            register_shallow(r, &object.oid);
        }
    }

    fn deepen(&mut self, depth: i32) {
        if depth == INFINITE_DEPTH && !is_repository_shallow(the_repository()) {
            for entry in &self.shallows {
                entry.item.set_flags(NOT_SHALLOW);
            }
        } else {
            let shallows = Some(&self.shallows);
            let result =
                get_shallow_commits(&self.want_obj, shallows, self.deepen_relative, depth, SHALLOW, NOT_SHALLOW);
            self.send_shallow(result);
        }
        self.send_unshallow();
    }

    fn deepen_by_rev_list(&mut self, argv: Vec<Vec<u8>>) {
        disable_commit_graph(the_repository());
        let result = get_shallow_commits_by_rev_list(argv, SHALLOW, NOT_SHALLOW);
        self.send_shallow(result);
        self.send_unshallow();
    }

    /// Returns whether a shallow list is sent.
    fn send_shallow_list(&mut self) -> bool {
        if self.depth > 0 && self.deepen_rev_list {
            die!("git upload-pack: deepen and deepen-since (or deepen-not) cannot be used together");
        }
        let sent = self.depth > 0 || self.deepen_rev_list;
        if self.depth > 0 {
            self.deepen(self.depth);
        } else if self.deepen_rev_list {
            let mut av = vec![b"rev-list".to_vec()];
            if self.deepen_since != 0 {
                av.push(xstrfmt!("--max-age={}", self.deepen_since));
            }
            if !self.deepen_not.is_empty() {
                av.push(b"--not".to_vec());
                av.extend(self.deepen_not.iter().map(|oid| oid.to_string().into_bytes()));
                av.push(b"--not".to_vec());
            }
            av.extend(self.want_obj.iter().map(|entry| entry.item.oid.to_string().into_bytes()));
            self.deepen_by_rev_list(av);
        } else {
            for entry in &self.shallows {
                register_shallow(the_repository(), &entry.item.oid);
            }
        }
        self.shallow_nr += self.shallows.len();
        sent
    }

    fn process_shallow(&mut self, line: &[u8]) -> bool {
        let r = the_repository();
        let Some(arg) = line.strip_prefix(b"shallow ") else { return false };
        let Some(oid) = get_oid_hex(arg, r.hash_algo()) else { die!(raw "invalid shallow line: {}", b(line)) };
        let Some(object) = r.parse_object(&oid) else { return true };
        if object.type_() != ObjectType::Commit {
            die!("invalid shallow object {}", oid);
        }
        if !object.has(CLIENT_SHALLOW) {
            object.set_flags(CLIENT_SHALLOW);
            add_object_array(object, None, &mut self.shallows);
        }
        true
    }

    fn process_deepen(&mut self, line: &[u8]) -> bool {
        let Some(arg) = line.strip_prefix(b"deepen ") else { return false };
        let (depth, end) = strtoimax(arg, 0);
        self.depth = depth as i32;
        if end != arg.len() || self.depth <= 0 {
            die!("Invalid deepen: {}", b(line));
        }
        true
    }

    fn process_deepen_since(&mut self, line: &[u8]) -> bool {
        let Some(arg) = line.strip_prefix(b"deepen-since ") else { return false };
        let (deepen_since, end) = strtoumax(arg, 0);
        // revisions.c's max_age -1 is special
        if end != arg.len() || deepen_since == u64::MAX {
            die!("Invalid deepen-since: {}", b(line));
        }
        self.deepen_since = deepen_since;
        self.deepen_rev_list = true;
        true
    }

    fn process_deepen_not(&mut self, line: &[u8]) -> bool {
        let Some(arg) = line.strip_prefix(b"deepen-not ") else { return false };
        match expand_ref(the_repository(), arg) {
            (1, Some((oid, _))) => _ = self.deepen_not.insert(oid),
            (0, _) => die!("git upload-pack: deepen-not is not a ref: {}", b(line)),
            _ => die!("git upload-pack: ambiguous deepen-not: {}", b(line)),
        }
        self.deepen_rev_list = true;
        true
    }

    fn send_err_and_die(&self, args: fmt::Arguments<'_>) -> ! {
        self.writer.error(args);
        die!("{}", args);
    }

    fn check_one_filter(&self, opts: &ListObjectsFilterOptions) {
        let key = opts.choice.config_name();
        if !self.allowed_filters.get(key.as_bytes()).copied().unwrap_or(self.allow_filter_fallback) {
            self.send_err_and_die(format_args!("filter '{key}' not supported"));
        }
        if let ListObjectsFilterChoice::TreeDepth(depth) = opts.choice
            && depth > self.tree_filter_max_depth
        {
            let max_depth = self.tree_filter_max_depth;
            self.send_err_and_die(format_args!("tree filter allows max depth {max_depth}, but got {depth}"));
        }
    }

    fn check_filter_recurse(&self, opts: &ListObjectsFilterOptions) {
        self.check_one_filter(opts);
        if let ListObjectsFilterChoice::Combine(sub) = &opts.choice {
            sub.iter().for_each(|sub| self.check_filter_recurse(sub));
        }
    }

    fn process_filter(&mut self, arg: &[u8]) {
        self.filter_options.die_if_populated();
        self.filter_options.parse(arg);
        // `die_if_using_banned_filter()`
        self.check_filter_recurse(&self.filter_options);
    }

    fn parse_wanted_object(&self, oid: &ObjectId) -> ObjectRef {
        let flags = PARSE_OBJECT_SKIP_HASH_CHECK | PARSE_OBJECT_DISCARD_TREE;
        the_repository().parse_object_with_flags(oid, flags).unwrap_or_else(|| {
            self.writer.error(format_args!("upload-pack: not our ref {oid}"));
            die!("git upload-pack: not our ref {}", oid);
        })
    }

    /// Returns whether the object was not wanted yet.
    fn add_want(&mut self, o: ObjectRef) -> bool {
        let new = !o.has(WANTED);
        if new {
            o.set_flags(WANTED);
            add_object_array(o, None, &mut self.want_obj);
        }
        new
    }

    fn receive_needs(&mut self, reader: &mut PacketReader<'_>) {
        let mut has_non_tip = false;
        self.shallow_nr = 0;
        loop {
            reset_timeout(self.timeout);
            if reader.read() != PacketReadStatus::Normal {
                break;
            }
            let line = text_line(reader);
            if self.process_shallow(line)
                || self.process_deepen(line)
                || self.process_deepen_since(line)
                || self.process_deepen_not(line)
            {
                continue;
            }

            if let Some(arg) = line.strip_prefix(b"filter ") {
                if !self.filter_capability_requested {
                    die!("git upload-pack: filtering capability not negotiated");
                }
                self.process_filter(arg);
                continue;
            }

            let algo = the_repository().hash_algo();
            let Some((oid, features)) = line.strip_prefix(b"want ").and_then(|arg| parse_oid_hex(arg, algo)) else {
                die!("git upload-pack: protocol error, expected to get object ID, not '{}'", b(line));
            };

            let requested = |feature| parse_feature_request(features, feature);
            self.deepen_relative |= requested("deepen-relative");
            if requested("multi_ack_detailed") {
                self.multi_ack = MultiAck::Detailed;
            } else if requested("multi_ack") {
                self.multi_ack = MultiAck::Simple;
            }
            self.no_done |= requested("no-done");
            self.use_thin_pack |= requested("thin-pack");
            self.use_ofs_delta |= requested("ofs-delta");
            if requested("side-band-64k") {
                self.use_sideband = LARGE_PACKET_MAX;
            } else if requested("side-band") {
                self.use_sideband = DEFAULT_PACKET_MAX;
            }
            self.no_progress |= requested("no-progress");
            self.use_include_tag |= requested("include-tag");
            self.filter_capability_requested |= self.allow_filter && requested("filter");
            if let Some(client_sid) = parse_feature_value(features, "session-id", &mut 0) {
                trace2::data_string("transfer", None, "client-sid", client_sid);
            }

            let o = self.parse_wanted_object(&oid);
            if self.add_want(o) && self.allow_uor & ALLOW_ANY_SHA1 != ALLOW_ANY_SHA1 && !is_our_ref(o, self.allow_uor) {
                has_non_tip = true;
            }
        }

        // We have sent all our refs already, and the other end should have
        // chosen out of them. When we are operating in the stateless RPC mode,
        // however, their choice may have been based on the set of older refs
        // advertised by another process that handled the initial request.
        if has_non_tip {
            self.check_non_tip();
        }

        if self.use_sideband == 0 && self.daemon_mode {
            self.no_progress = true;
        }

        if self.depth == 0 && !self.deepen_rev_list && self.shallows.is_empty() {
            return;
        }
        if self.send_shallow_list() {
            packet_flush(1);
        }
    }

    fn check_ref(&mut self, ref_: &Reference<'_>) {
        mark_our_ref(strip_namespace(ref_.name), ref_.name, &ref_.oid, &self.hidden_refs);
    }

    fn write_v0_ref(&mut self, ref_: &Reference<'_>, refname_nons: Option<&[u8]>) {
        if mark_our_ref(refname_nons, ref_.name, &ref_.oid, &self.hidden_refs) {
            return;
        }
        let name = b(refname_nons.unwrap_or(b"(null)"));
        let mut out = stdout();
        if self.sent_capabilities {
            packet_fwrite_fmt(&mut out, format_args!("{} {}\n", ref_.oid, name));
        } else {
            let mut buf = xstrfmt!(
                "{} {}\0multi_ack thin-pack side-band side-band-64k ofs-delta shallow deepen-since deepen-not \
                 deepen-relative no-progress include-tag multi_ack_detailed",
                ref_.oid,
                name
            );
            for (set, capability) in [
                (self.allow_uor & ALLOW_TIP_SHA1 != 0, " allow-tip-sha1-in-want"),
                (self.allow_uor & ALLOW_REACHABLE_SHA1 != 0, " allow-reachable-sha1-in-want"),
                (self.no_done, " no-done"),
            ] {
                if set {
                    buf.extend_from_slice(capability.as_bytes());
                }
            }
            for (symref, target) in &self.symref {
                addf!(buf, " symref={}:{}", b(symref), b(target));
            }
            if self.allow_filter {
                buf.extend_from_slice(b" filter");
            }
            if self.advertise_sid {
                addf!(buf, " session-id={}", b(&trace2::session_id()));
            }
            let algo = the_repository().hash_algo().name();
            addf!(buf, " object-format={} agent={}\n", algo, b(git_user_agent_sanitized()));
            packet_fwrite(&mut out, &buf);
            self.sent_capabilities = true;
        }
        if let Some(peeled) = ref_.get_peeled_oid(the_repository()) {
            packet_fwrite_fmt(&mut out, format_args!("{peeled} {name}^{{}}\n"));
        }
    }

    fn send_ref(&mut self, ref_: &Reference<'_>) {
        self.write_v0_ref(ref_, strip_namespace(ref_.name));
    }

    fn find_symref(&mut self, ref_: &Reference<'_>) {
        if ref_.flags & REF_ISSYMREF == 0 {
            return;
        }
        let target = get_main_ref_store(the_repository()).resolve_ref_unsafe(ref_.name, 0);
        let Some(target) = target.ok().filter(|target| target.flags & REF_ISSYMREF != 0) else {
            die!("'{}' is a symref but it is not?", b(ref_.name));
        };
        let strip = |name| strip_namespace(name).unwrap_or(b"(null)").to_vec();
        self.symref.push((strip(ref_.name), strip(&target.name)));
    }

    fn parse_object_filter_config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let Some((sub, key)) = parse_config_key(var, b"uploadpackfilter") else { return 0 };
        let Some(sub) = sub else {
            if key == b"allow" {
                self.allow_filter_fallback = git_config_bool(var, value);
            }
            return 0;
        };
        if key == b"allow" {
            self.allowed_filters.insert(sub.to_vec(), git_config_bool(var, value));
        } else if sub == b"tree" && key == b"maxdepth" {
            if value.is_none() {
                return config_error_nonbool(var);
            }
            self.allowed_filters.insert(sub.to_vec(), true);
            self.tree_filter_max_depth = git_config_ulong(var, value, kvi);
        }
        0
    }

    fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let mut allow = |uor: u32| {
            if git_config_bool(var, value) {
                self.allow_uor |= uor;
            } else {
                self.allow_uor &= !uor;
            }
        };
        match var {
            b"uploadpack.allowtipsha1inwant" => allow(ALLOW_TIP_SHA1),
            b"uploadpack.allowreachablesha1inwant" => allow(ALLOW_REACHABLE_SHA1),
            b"uploadpack.allowanysha1inwant" => allow(ALLOW_ANY_SHA1),
            b"uploadpack.keepalive" => {
                self.keepalive = match git_config_int(var, value, kvi) {
                    0 => -1,
                    keepalive => keepalive,
                }
            }
            b"uploadpack.allowfilter" => self.allow_filter = git_config_bool(var, value),
            b"uploadpack.allowrefinwant" => self.allow_ref_in_want = git_config_bool(var, value),
            b"uploadpack.allowsidebandall" => self.allow_sideband_all = git_config_bool(var, value),
            b"uploadpack.blobpackfileuri" => self.allow_packfile_uris |= value.is_some(),
            b"core.precomposeunicode" => {
                the_repository().cfg().precomposed_unicode.set(Some(git_config_bool(var, value)));
            }
            b"transfer.advertisesid" => self.advertise_sid = git_config_bool(var, value),
            _ => {}
        }
        if self.parse_object_filter_config(var, value, kvi) < 0 {
            return -1;
        }
        parse_hide_refs_config(var, value, b"uploadpack", &mut self.hidden_refs)
    }

    /// `get_upload_pack_config()`
    fn read_config(&mut self, r: &'static Repository) {
        repo_config(Some(r), &mut |var, value, kvi| self.config(var, value, kvi));
        git_protected_config(&mut |var, value, _| match var {
            b"uploadpack.packobjectshook" => git_config_string(&mut self.pack_objects_hook, var, value),
            _ => 0,
        });
        self.allow_sideband_all |= git_env_bool("GIT_TEST_SIDEBAND_ALL", false);
    }

    fn parse_want(&mut self, line: &[u8]) -> bool {
        let Some(arg) = line.strip_prefix(b"want ") else { return false };
        let Some(oid) = get_oid_hex(arg, the_repository().hash_algo()) else {
            die!("git upload-pack: protocol error, expected to get oid, not '{}'", b(line));
        };
        let o = self.parse_wanted_object(&oid);
        self.add_want(o);
        true
    }

    fn parse_want_ref(&mut self, line: &[u8]) -> bool {
        let r = the_repository();
        let Some(refname_nons) = line.strip_prefix(b"want-ref ") else { return false };
        let refname = [get_git_namespace(), refname_nons].concat();
        let oid = if ref_is_hidden(Some(refname_nons), &refname, &self.hidden_refs) {
            None
        } else {
            get_main_ref_store(r).read_ref(&refname)
        };
        let Some(oid) = oid else { self.send_err_and_die(format_args!("unknown ref {}", b(refname_nons))) };
        if self.wanted_refs.put(refname_nons, oid).is_some() {
            self.send_err_and_die(format_args!("duplicate want-ref {}", b(refname_nons)));
        }
        let commit = if refname_nons.starts_with(b"refs/tags/") { None } else { lookup_commit_in_graph(r, &oid) };
        let o = match commit {
            Some(commit) => commit.obj(),
            None => r.parse_object_or_die(&oid, Some(refname_nons)),
        };
        self.add_want(o);
        true
    }

    fn parse_have(&mut self, line: &[u8]) -> bool {
        let Some(arg) = line.strip_prefix(b"have ") else { return false };
        self.got_oid(arg);
        self.seen_haves = true;
        true
    }

    fn trace2_fetch_info(&self) {
        let mut jw = JsonWriter::new();
        jw.object_begin(false);
        jw.object_intmax("haves", self.have_obj.len() as i64);
        jw.object_intmax("wants", self.want_obj.len() as i64);
        jw.object_intmax("want-refs", self.wanted_refs.len() as i64);
        jw.object_intmax("depth", self.depth.into());
        jw.object_intmax("shallows", self.shallows.len() as i64);
        jw.object_bool("deepen-since", self.deepen_since != 0);
        jw.object_intmax("deepen-not", self.deepen_not.len() as i64);
        jw.object_bool("deepen-relative", self.deepen_relative);
        if self.filter_options.choice == ListObjectsFilterChoice::Disabled {
            jw.object_null("filter");
        } else {
            jw.object_string("filter", self.filter_options.choice.config_name());
        }
        jw.end();
        trace2::data_json("upload-pack", Some(the_repository()), "fetch-info", &jw);
    }

    fn process_args(&mut self, request: &mut PacketReader<'_>) {
        while request.read() == PacketReadStatus::Normal {
            let arg = text_line(request);
            if self.parse_want(arg) || (self.allow_ref_in_want && self.parse_want_ref(arg)) || self.parse_have(arg) {
                continue;
            }

            // process args like thin-pack
            let flag = match arg {
                b"thin-pack" => &mut self.use_thin_pack,
                b"ofs-delta" => &mut self.use_ofs_delta,
                b"no-progress" => &mut self.no_progress,
                b"include-tag" => &mut self.use_include_tag,
                b"done" => &mut self.done,
                b"wait-for-done" => &mut self.wait_for_done,
                b"deepen-relative" => &mut self.deepen_relative,
                b"sideband-all" if self.allow_sideband_all => &mut self.writer.use_sideband,
                _ => {
                    self.process_arg_with_value(arg);
                    continue;
                }
            };
            *flag = true;
        }

        if !self.writer.use_sideband {
            self.uri_protocols.clear();
        }
        if request.status != PacketReadStatus::Flush {
            die!("expected flush after fetch arguments");
        }
        if trace2::is_enabled() {
            self.trace2_fetch_info();
        }
    }

    fn process_arg_with_value(&mut self, arg: &[u8]) {
        // Shallow related arguments
        if self.process_shallow(arg)
            || self.process_deepen(arg)
            || self.process_deepen_since(arg)
            || self.process_deepen_not(arg)
        {
            return;
        }
        if let Some(p) = arg.strip_prefix(b"filter ").filter(|_| self.allow_filter) {
            return self.process_filter(p);
        }
        if let Some(p) = arg.strip_prefix(b"packfile-uris ").filter(|_| self.allow_packfile_uris) {
            if !self.uri_protocols.is_empty() {
                self.send_err_and_die(format_args!("multiple packfile-uris lines forbidden"));
            }
            self.uri_protocols = p.split(|&c| c == b',').map(<[u8]>::to_vec).collect();
            return;
        }
        // ignore unknown lines maybe?
        die!(raw "unexpected line: '{}'", b(arg));
    }

    /// Returns whether we are ready to send the pack.
    fn send_acks(&self) -> bool {
        self.writer.write(format_args!("acknowledgments\n"));
        if self.have_obj.is_empty() {
            self.writer.write(format_args!("NAK\n"));
        }
        for ack in &self.have_obj {
            self.writer.write(format_args!("ACK {}\n", ack.item.oid));
        }
        let ready = !self.wait_for_done && self.ok_to_give_up();
        if ready {
            self.writer.write(format_args!("ready\n"));
        }
        ready
    }

    fn process_haves_and_send_acks(&self) -> bool {
        if self.done {
            return true;
        }
        let ready = self.send_acks();
        if ready {
            self.writer.delim();
        } else {
            self.writer.flush();
        }
        ready
    }

    fn send_wanted_ref_info(&self) {
        if self.wanted_refs.is_empty() {
            return;
        }
        self.writer.write(format_args!("wanted-refs\n"));
        for (name, oid) in self.wanted_refs.iter() {
            self.writer.write(format_args!("{} {}\n", oid, b(name)));
        }
        self.writer.delim();
    }

    fn send_shallow_info(&mut self) {
        // No shallow info needs to be sent
        let r = the_repository();
        if self.depth == 0 && !self.deepen_rev_list && self.shallows.is_empty() && !is_repository_shallow(r) {
            return;
        }
        self.writer.write(format_args!("shallow-info\n"));
        if !self.send_shallow_list() && is_repository_shallow(r) {
            self.deepen(INFINITE_DEPTH);
        }
        packet_delim(1);
    }
}

/// Whether the operator of the server lists the repository as one that may
/// fetch missing objects while it is served.
pub fn upload_pack_lazy_fetch_trusted(r: &'static Repository) -> bool {
    // A served repository is identified by its git directory, as `upload-pack`
    // uses enter_repo() instead of the usual repository discovery, so its
    // worktree, if any, is never known here.
    let Some(repo_path) = realpath_gently(r.git_dir()) else { return false };
    let mut trusted = false;
    git_protected_config(&mut |var, value, _| {
        if var == b"uploadpack.lazyfetchtrusted" {
            path_allowlist_config_apply(var, value, &repo_path, &mut trusted, |path| {
                // Only absolute paths make sense here. Unlike 'safe.directory',
                // "." is not accepted, as the served repository is always
                // identified by an absolute path.
                let ok = is_absolute_path(path);
                if !ok {
                    warning!("{} '{}' not absolute", b(var), b(path));
                }
                ok
            });
        }
        0
    });
    trusted
}

pub fn upload_pack(advertise_refs: bool, stateless_rpc: bool, timeout: i32) {
    let mut data = UploadPack::new();
    data.read_config(the_repository());

    data.stateless_rpc = stateless_rpc;
    data.timeout = timeout as u32;
    data.daemon_mode = timeout != 0;

    let head_ref = |data: &mut UploadPack, f: fn(&mut UploadPack, &Reference<'_>)| {
        get_main_ref_store(the_repository()).head_ref_namespaced(&mut |ref_| {
            f(data, ref_);
            0
        });
    };
    head_ref(&mut data, UploadPack::find_symref);

    if advertise_refs || !data.stateless_rpc {
        reset_timeout(data.timeout);
        data.no_done |= advertise_refs;
        head_ref(&mut data, UploadPack::send_ref);
        data.for_each_namespaced_ref(UploadPack::send_ref);
        if !data.sent_capabilities {
            let name = b"capabilities^{}";
            let oid = the_repository().hash_algo().null_oid();
            data.write_v0_ref(&Reference { name, target: None, oid, peeled_oid: None, flags: 0 }, Some(name));
        }
        // fflush stdout before calling advertise_shallow_grafts because send_ref
        // uses stdio.
        fflush_or_die(&mut stdout());
        advertise_shallow_grafts(1);
        packet_flush(1);
    } else {
        head_ref(&mut data, UploadPack::check_ref);
        data.for_each_namespaced_ref(UploadPack::check_ref);
    }

    if !advertise_refs {
        let mut reader = PacketReader::new(0, None, PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET);
        data.receive_needs(&mut reader);

        // An EOF at this exact point in negotiation should be acceptable from
        // stateless clients as they will consume the shallow list before doing
        // subsequent rpc with haves/etc.
        if data.stateless_rpc {
            reader.options |= PACKET_READ_GENTLE_ON_EOF;
        }
        if !data.want_obj.is_empty() && reader.peek() != PacketReadStatus::Eof {
            reader.options &= !PACKET_READ_GENTLE_ON_EOF;
            data.get_common_commits(&mut reader);
            data.create_pack_file(false);
        }
    }
}

pub fn upload_pack_v2(r: &'static Repository, request: &mut PacketReader<'_>) -> i32 {
    r.parsed_objects.clear_flags(ALL_FLAGS);

    let mut data = UploadPack::new();
    data.use_sideband = LARGE_PACKET_MAX;
    data.read_config(r);

    data.process_args(request);

    // Request didn't contain any 'want' lines (and the request does not contain
    // "wait-for-done", in which it is reasonable to just send 'have's without
    // 'want's); guess they didn't want anything.
    if data.want_obj.is_empty() && !data.wait_for_done {
        return 0;
    }
    // If the request had 'have' lines, ACK them. Otherwise we can immediately go
    // to construct and send a pack.
    if data.seen_haves && !data.process_haves_and_send_acks() {
        return 0;
    }
    data.send_shallow_info();
    data.send_wanted_ref_info();
    let with_uri_protocols = !data.uri_protocols.is_empty();
    if !with_uri_protocols {
        data.writer.write(format_args!("packfile\n"));
    }
    data.create_pack_file(with_uri_protocols);
    0
}

/// The value of the capability "fetch", which is always advertised.
pub fn upload_pack_advertise(r: &'static Repository) -> Vec<u8> {
    let mut data = UploadPack::new();
    data.read_config(r);
    let mut value = b"shallow wait-for-done".to_vec();
    for (set, feature) in [
        (data.allow_filter, " filter"),
        (data.allow_ref_in_want, " ref-in-want"),
        (data.allow_sideband_all, " sideband-all"),
        (data.allow_packfile_uris, " packfile-uris"),
    ] {
        if set {
            value.extend_from_slice(feature.as_bytes());
        }
    }
    value
}
