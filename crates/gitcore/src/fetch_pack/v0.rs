//! Fetching with the protocol versions 0 and 1.

use super::*;
use crate::connect::{server_feature_value, server_supports, server_supports_hash, text_line};
use crate::date::approxidate;
use crate::fsck::{FsckOptions, FsckOptionsType, fsck_finish};
use crate::hex::get_oid_hex;
use crate::pkt_line::{LARGE_PACKET_MAX, PacketReadStatus};
use crate::shallow::{is_repository_shallow, register_shallow, unregister_shallow, write_shallow_commits};
use crate::sideband::send_sideband;
use crate::version::git_user_agent_sanitized;

/// The answer to a "have" line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ack {
    Nak = 0,
    Final,
    Continue,
    Common,
    Ready,
}

fn consume_shallow_list(args: &FetchPackArgs, reader: &mut PacketReader<'_>) {
    if !args.stateless_rpc || !args.deepen {
        return;
    }
    // If we sent a depth we will get back "duplicate" shallow and unshallow commands
    // every time there is a block of have lines exchanged.
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        if !line.starts_with(b"shallow ") && !line.starts_with(b"unshallow ") {
            die!("git fetch-pack: expected shallow list");
        }
    }
    if reader.status != PacketReadStatus::Flush {
        die!("git fetch-pack: expected a flush packet after shallow list");
    }
}

fn get_ack(reader: &mut PacketReader<'_>) -> (Ack, ObjectId) {
    let algo = the_repository().hash_algo();
    if reader.read() != PacketReadStatus::Normal {
        die!("git fetch-pack: expected ACK/NAK, got a flush packet");
    }
    let line = text_line(reader);
    if line == b"NAK" {
        return (Ack::Nak, algo.null_oid());
    }
    let Some((oid, rest)) = line.strip_prefix(b"ACK ").and_then(|arg| parse_oid_hex(arg, algo)) else {
        die!("git fetch-pack: expected ACK/NAK, got '{}'", b(line));
    };
    let has = |what: &[u8]| rest.windows(what.len()).any(|window| window == what);
    let ack = if has(b"continue") {
        Ack::Continue
    } else if has(b"common") {
        Ack::Common
    } else if has(b"ready") {
        Ack::Ready
    } else {
        Ack::Final
    };
    (ack, oid)
}

fn send_request(args: &FetchPackArgs, fd: i32, buf: &[u8]) {
    if args.stateless_rpc {
        send_sideband(fd, None, buf, LARGE_PACKET_MAX);
        packet_flush(fd);
    } else if !write_in_full(fd, buf) {
        die_errno!("unable to write to remote");
    }
}

/// Adds what limits the depth.
pub(super) fn write_deepen_requests(req_buf: &mut Vec<u8>, args: &FetchPackArgs) {
    if is_repository_shallow(the_repository()) {
        write_shallow_commits(req_buf, true, None);
    }
    if args.depth > 0 {
        packet_buf_write(req_buf, format_args!("deepen {}", args.depth));
    }
    if let Some(since) = &args.deepen_since {
        packet_buf_write(req_buf, format_args!("deepen-since {}", approxidate(since)));
    }
    for s in args.deepen_not.iter().flat_map(StringList::strings) {
        packet_buf_write(req_buf, format_args!("deepen-not {}", b(s)));
    }
}

/// Takes note of a shallow boundary that is gone.
pub(super) fn receive_unshallow(line: &[u8], arg: &[u8]) {
    let repo = the_repository();
    let Some(oid) = get_oid_hex(arg, repo.hash_algo()) else { die!("invalid unshallow line: {}", b(line)) };
    if repo.lookup_object(&oid).is_none() {
        die!("object not found: {}", b(line));
    }
    // make sure that it is parsed as shallow
    if repo.parse_object(&oid).is_none() {
        die!("error in object: {}", b(line));
    }
    if !unregister_shallow(repo, &oid) {
        die!("no shallow found: {}", b(line));
    }
}

fn receive_shallow_list(reader: &mut PacketReader<'_>) {
    let repo = the_repository();
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        if let Some(arg) = line.strip_prefix(b"shallow ") {
            let Some(oid) = get_oid_hex(arg, repo.hash_algo()) else { die!("invalid shallow line: {}", b(line)) };
            register_shallow(repo, &oid);
        } else if let Some(arg) = line.strip_prefix(b"unshallow ") {
            receive_unshallow(line, arg);
        } else {
            die!("expected shallow/unshallow, got {}", b(line));
        }
    }
}

impl FetchPack {
    /// What to ask for besides the first object.
    fn wanted_capabilities(&self, args: &FetchPackArgs, advertise_sid: bool) -> Vec<u8> {
        let mut c = Vec::new();
        for (wanted, name) in [
            (self.multi_ack == MultiAck::Detailed, " multi_ack_detailed"),
            (self.multi_ack == MultiAck::Yes, " multi_ack"),
            (self.no_done, " no-done"),
            (self.use_sideband == UseSideband::Large, " side-band-64k"),
            (self.use_sideband == UseSideband::Small, " side-band"),
            (args.deepen_relative, " deepen-relative"),
            (args.use_thin_pack, " thin-pack"),
            (args.no_progress, " no-progress"),
            (args.include_tag, " include-tag"),
            (self.prefer_ofs_delta, " ofs-delta"),
            (self.deepen_since_ok, " deepen-since"),
            (self.deepen_not_ok, " deepen-not"),
        ] {
            if wanted {
                c.extend_from_slice(name.as_bytes());
            }
        }
        if self.agent_supported {
            addf!(c, " agent={}", b(git_user_agent_sanitized()));
        }
        if advertise_sid && server_supports("session-id") {
            addf!(c, " session-id={}", b(&trace2::session_id()));
        }
        if args.filter_options.choice != ListObjectsFilterChoice::Disabled {
            c.extend_from_slice(b" filter");
        }
        c
    }

    /// Returns whether there is a common commit, or nothing to negotiate.
    fn find_common(
        &mut self,
        negotiator: &mut dyn FetchNegotiator,
        args: &mut FetchPackArgs,
        fd: [i32; 2],
        refs: &RefList,
    ) -> bool {
        let repo = the_repository();
        let advertise_sid = repo.config_get_bool("transfer.advertisesid").unwrap_or(false);
        if args.stateless_rpc && self.multi_ack == MultiAck::Yes {
            die!("the option '{}' requires '{}'", "--stateless-rpc", "multi_ack_detailed");
        }
        let mut reader = new_reader(fd[0]);

        mark_tips(negotiator, args.negotiation_restrict_tips.as_ref());
        self.insert_alternates(negotiator);

        let mut req_buf = Vec::new();
        for ref_ in refs {
            let remote = ref_.old_oid.get();
            // If that object is complete (i.e. it is an ancestor of a local ref), we tell
            // them we have it but do not have to tell them about its ancestors, which
            // they already know about.
            //
            // We use lookup_object here because we are only interested in the case we
            // *know* the object is reachable and we have already scanned it.
            if !args.refetch && is_complete(&remote) {
                continue;
            }
            let c = if req_buf.is_empty() { self.wanted_capabilities(args, advertise_sid) } else { Vec::new() };
            packet_buf_write(&mut req_buf, format_args!("want {}{}\n", remote, b(&c)));
        }
        if req_buf.is_empty() {
            packet_flush(fd[1]);
            return true;
        }

        write_deepen_requests(&mut req_buf, args);
        send_filter(args, &mut req_buf, self.server_supports_filtering);
        packet_buf_flush(&mut req_buf);
        let mut state_len = req_buf.len();

        if args.deepen {
            send_request(args, fd[1], &req_buf);
            receive_shallow_list(&mut reader);
        } else if !args.stateless_rpc {
            send_request(args, fd[1], &req_buf);
        }
        if !args.stateless_rpc {
            // If we aren't using the stateless-rpc interface we don't need to retain the
            // headers.
            req_buf.clear();
            state_len = 0;
        }

        trace2::region_enter("fetch-pack", "negotiation_v0_v1", Some(repo));
        let data = |key, value: i32| trace2::data_intmax("negotiation_v0_v1", Some(repo), key, value.into());
        let leave_round = |round: i32| {
            trace2::region_leave_printf("negotiation_v0_v1", "round", Some(repo), format_args!("{round}"));
        };
        let mut flushes = 0;
        let mut found = false;
        let mut count = 0;
        let mut flush_at = INITIAL_FLUSH;
        let mut negotiation_round = 0;
        let mut haves = 0;
        let mut in_vain = 0;
        let mut got_continue = false;
        let mut got_ready = false;

        // Send unconditional haves from --negotiation-include
        for oid in khash_order(&existing_oids(args.negotiation_include_tips.as_ref())) {
            packet_buf_write(&mut req_buf, format_args!("have {oid}\n"));
            print_verbose!(args, "have {}", oid);
            count += 1;
            if let Some(commit) = lookup_commit(repo, &oid) {
                negotiator.have_sent(commit);
            }
        }

        'negotiation: while let Some(oid) = negotiator.next() {
            packet_buf_write(&mut req_buf, format_args!("have {oid}\n"));
            print_verbose!(args, "have {}", oid);
            in_vain += 1;
            haves += 1;
            count += 1;
            if flush_at > count {
                continue;
            }

            negotiation_round += 1;
            let round = format_args!("{}", negotiation_round);
            trace2::region_enter_printf("negotiation_v0_v1", "round", Some(repo), round);
            data("haves_added", haves);
            data("in_vain", in_vain);
            haves = 0;
            packet_buf_flush(&mut req_buf);
            send_request(args, fd[1], &req_buf);
            req_buf.truncate(state_len);
            flushes += 1;
            flush_at = next_flush(args.stateless_rpc, count);

            // We keep one window "ahead" of the other side, and will wait for an ACK only
            // on the next one
            if !args.stateless_rpc && count == INITIAL_FLUSH {
                continue;
            }

            consume_shallow_list(args, &mut reader);
            loop {
                let (ack, result_oid) = get_ack(&mut reader);
                if ack == Ack::Nak {
                    break;
                }
                print_verbose!(args, "got {} {} {}", "ack", ack as i32, result_oid);
                found = true;
                if ack == Ack::Final {
                    leave_round(negotiation_round);
                    flushes = 0;
                    self.multi_ack = MultiAck::No;
                    break 'negotiation;
                }
                let Some(commit) = lookup_commit(repo, &result_oid) else { die!("invalid commit {}", result_oid) };
                let was_common = negotiator.ack(commit);
                if args.stateless_rpc && ack == Ack::Common && !was_common {
                    // We need to replay the have for this object on the next RPC request so
                    // the peer knows it is in common with us.
                    packet_buf_write(&mut req_buf, format_args!("have {result_oid}\n"));
                    state_len = req_buf.len();
                    haves += 1;
                    // Reset in_vain because an ack for this commit has not been seen.
                    in_vain = 0;
                } else if !args.stateless_rpc || ack != Ack::Common {
                    in_vain = 0;
                }
                got_continue = true;
                got_ready |= ack == Ack::Ready;
            }
            flushes -= 1;
            leave_round(negotiation_round);
            if got_continue && MAX_IN_VAIN < in_vain {
                print_verbose!(args, "giving up");
                break; // give up
            }
            if got_ready {
                break;
            }
        }
        trace2::region_leave("fetch-pack", "negotiation_v0_v1", Some(repo));
        data("total_rounds", negotiation_round);
        let send_done = !got_ready || !self.no_done;
        if send_done {
            packet_buf_write(&mut req_buf, format_args!("done\n"));
            send_request(args, fd[1], &req_buf);
        }
        print_verbose!(args, "done");
        if !found {
            self.multi_ack = MultiAck::No;
            flushes += 1;
        }
        if send_done {
            consume_shallow_list(args, &mut reader);
        }
        while flushes != 0 || self.multi_ack != MultiAck::No {
            let (ack, result_oid) = get_ack(&mut reader);
            if ack != Ack::Nak {
                print_verbose!(args, "got {} ({}) {}", "ack", ack as i32, result_oid);
                if ack == Ack::Final {
                    return true;
                }
                self.multi_ack = MultiAck::Yes;
                continue;
            }
            flushes -= 1;
        }
        // it is no error to fetch into a completely empty repo
        count == 0 || found
    }

    /// Takes note of the capabilities of the server, and drops requests it does not
    /// support.
    fn check_capabilities(&mut self, args: &mut FetchPackArgs) {
        let repo = the_repository();
        let supports = |feature: &str| {
            let ret = server_supports(feature);
            if ret && args.verbose {
                eprintf!("{}\n", tr!("Server supports {}", feature));
            }
            ret
        };
        if let Some(agent) = server_feature_value("agent") {
            self.agent_supported = true;
            if !agent.is_empty() {
                print_verbose!(args, "Server version is {}", b(&agent));
            }
        }
        if !supports("shallow") && (args.depth > 0 || is_repository_shallow(repo)) {
            die!("Server does not support shallow clients");
        }
        let deepen = args.depth > 0 || args.deepen_since.is_some() || args.deepen_not.is_some();
        if supports("multi_ack_detailed") {
            self.multi_ack = MultiAck::Detailed;
            self.no_done |= supports("no-done") && args.stateless_rpc;
        } else if supports("multi_ack") {
            self.multi_ack = MultiAck::Yes;
        }
        if supports("side-band-64k") {
            self.use_sideband = UseSideband::Large;
        } else if supports("side-band") {
            self.use_sideband = UseSideband::Small;
        }
        self.allow_unadvertised_object_request |= supports("allow-tip-sha1-in-want");
        self.allow_unadvertised_object_request |= supports("allow-reachable-sha1-in-want");
        let use_thin_pack = supports("thin-pack");
        let no_progress = supports("no-progress");
        let include_tag = supports("include-tag");
        self.prefer_ofs_delta &= supports("ofs-delta");
        if supports("filter") {
            self.server_supports_filtering = true;
        } else if args.filter_options.choice != ListObjectsFilterChoice::Disabled {
            warning!("filtering not recognized by server, ignoring");
        }
        if supports("deepen-since") {
            self.deepen_since_ok = true;
        } else if args.deepen_since.is_some() {
            die!("Server does not support --shallow-since");
        }
        if supports("deepen-not") {
            self.deepen_not_ok = true;
        } else if args.deepen_not.is_some() {
            die!("Server does not support --shallow-exclude");
        }
        if !supports("deepen-relative") && args.deepen_relative {
            die!("Server does not support --deepen");
        }
        if !server_supports_hash(repo.hash_algo().name()).0 {
            die!("Server does not support this repository's object format");
        }
        args.deepen |= deepen;
        args.use_thin_pack &= use_thin_pack;
        args.no_progress &= no_progress;
        args.include_tag &= include_tag;
    }

    pub(super) fn do_fetch_pack(
        &mut self,
        args: &mut FetchPackArgs,
        fd: &mut [i32; 2],
        orig_refs: &[RefPtr],
        sought: &mut [RefPtr],
        si: &ShallowInfo,
        pack_lockfiles: Option<&mut StringList<Tempfile>>,
    ) -> RefList {
        let repo = the_repository();
        let mut refs = copy_ref_list(orig_refs);
        let mut negotiator = new_negotiator(args);
        sort_by_name(&mut refs);
        sort_by_name(sought);
        self.check_capabilities(args);

        self.mark_complete_and_common_ref(&mut *negotiator, args, &refs);
        self.filter_refs(args, &mut refs, sought);
        if !args.refetch && everything_local(args, &refs) {
            packet_flush(fd[1]);
            return refs;
        }
        // When cloning, it is not unusual to have no common commit.
        if !self.find_common(&mut *negotiator, args, *fd, &refs) && !args.keep_pack {
            warning!("no common commits");
        }

        if args.stateless_rpc {
            packet_flush(fd[1]);
        }
        if args.deepen {
            self.alternate_shallow_file = Some(setup_alternate_shallow(&mut self.shallow_lock, None));
        } else {
            self.use_shallow_info(args, si);
        }

        let mut fsck_options = FsckOptions::new(repo, FsckOptionsType::MissingGitmodules);
        self.get_pack(args, fd, pack_lockfiles, None, sought, &mut fsck_options.gitmodules_found);
        if fsck_finish(&mut fsck_options) != 0 {
            die!("fsck failed");
        }
        refs
    }
}
