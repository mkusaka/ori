//! Fetching with protocol version 2.

use super::v0::{receive_unshallow, write_deepen_requests};
use super::*;
use crate::connect::{check_stateless_delimiter, server_feature_v2, server_supports_feature, text_line};
use crate::fsck::{FsckOptions, FsckOptionsType, fsck_finish};
use crate::hex::{get_oid_hex, hex_to_bytes};
use crate::parse::git_env_bool;
use crate::pkt_line::{PACKET_READ_REDACT_URI_PATH, PacketReadStatus};
use crate::promisor_remote::{promisor_remote_construct_filter, promisor_remote_reply};
use crate::shallow::{is_repository_shallow, register_shallow};

fn add_shallow_requests(req_buf: &mut Vec<u8>, args: &FetchPackArgs) {
    write_deepen_requests(req_buf, args);
    if args.deepen_relative {
        packet_buf_write(req_buf, format_args!("deepen-relative\n"));
    }
}

fn add_wants(wants: &RefList, req_buf: &mut Vec<u8>) {
    let use_ref_in_want = server_supports_feature("fetch", "ref-in-want", false);
    for want in wants {
        let remote = want.old_oid.get();
        // If that object is complete (i.e. it is an ancestor of a local ref), we tell
        // them we have it but do not have to tell them about its ancestors, which they
        // already know about.
        //
        // We use lookup_object here because we are only interested in the case we
        // *know* the object is reachable and we have already scanned it.
        if is_complete(&remote) {
            continue;
        }
        if !use_ref_in_want || want.exact_oid.get() {
            packet_buf_write(req_buf, format_args!("want {remote}\n"));
        } else {
            packet_buf_write(req_buf, format_args!("want-ref {}\n", b(&want.name)));
        }
    }
}

/// Returns the number of "have" lines that were added.
pub(super) fn add_haves(
    negotiator: &mut dyn FetchNegotiator,
    req_buf: &mut Vec<u8>,
    haves_to_send: &mut i32,
    negotiation_include_oids: &[ObjectId],
) -> i32 {
    // Send unconditional haves from --negotiation-include
    for oid in &khash_order(negotiation_include_oids) {
        if let Some(commit) = lookup_commit(the_repository(), oid) {
            packet_buf_write(req_buf, format_args!("have {oid}\n"));
            negotiator.have_sent(commit);
        }
    }

    let mut haves_added = 0;
    while let Some(oid) = negotiator.next() {
        packet_buf_write(req_buf, format_args!("have {oid}\n"));
        haves_added += 1;
        if haves_added >= *haves_to_send {
            break;
        }
    }

    // Increase haves to send on next round
    *haves_to_send = next_flush(true, *haves_to_send);
    haves_added
}

/// Whether a section header in a server's response, which is not consumed, matches
/// `section`.
fn at_section_header(reader: &mut PacketReader<'_>, section: &str) -> bool {
    reader.peek() == PacketReadStatus::Normal && text_line(reader) == section.as_bytes()
}

/// Consumes a section header, and dies if it doesn't match what was expected.
pub(super) fn process_section_header(reader: &mut PacketReader<'_>, section: &str) {
    if !at_section_header(reader, section) {
        if reader.line().is_some() {
            die!("expected '{}', received '{}'", section, b(text_line(reader)));
        }
        die!("expected '{}'", section);
    }
    reader.read();
}

/// The number upstream has for a status.
fn status_number(reader: &PacketReader<'_>) -> i32 {
    reader.status as i32 - 1
}

fn at_section_end(reader: &PacketReader<'_>) -> bool {
    matches!(reader.status, PacketReadStatus::Flush | PacketReadStatus::Delim)
}

/// Returns the next object that is common.
pub(super) fn process_ack(
    negotiator: &mut dyn FetchNegotiator,
    reader: &mut PacketReader<'_>,
    common_oid: &mut ObjectId,
    received_ready: &mut bool,
) -> bool {
    let repo = the_repository();
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        if line == b"NAK" {
            continue;
        }
        if let Some(arg) = line.strip_prefix(b"ACK ") {
            // An invalid object name is accepted.
            let mut raw = common_oid.raw().to_vec();
            let valid = hex_to_bytes(&mut raw, arg);
            *common_oid = ObjectId::from_raw(&raw, repo.hash_algo());
            if valid {
                let Some(commit) = lookup_commit(repo, common_oid) else { die!("invalid commit {}", common_oid) };
                negotiator.ack(commit);
            }
            return true;
        }
        if line == b"ready" {
            *received_ready = true;
            continue;
        }
        die!("unexpected acknowledgment line: '{}'", b(line));
    }
    if !at_section_end(reader) {
        die!("error processing acks: {}", status_number(reader));
    }

    // If an "acknowledgments" section is sent, a packfile is sent if and only if
    // "ready" was sent in this section. The other sections ("shallow-info" and
    // "wanted-refs") are sent only if a packfile is sent. Therefore, a DELIM is
    // expected if "ready" is sent, and a FLUSH otherwise.
    if *received_ready && reader.status != PacketReadStatus::Delim {
        die!("expected packfile to be sent after '{}'", "ready");
    }
    if !*received_ready && reader.status != PacketReadStatus::Flush {
        die!("expected no other sections to be sent after no '{}'", "ready");
    }
    false
}

/// `sought` is sorted.
fn receive_wanted_refs(reader: &mut PacketReader<'_>, sought: &[RefPtr]) {
    process_section_header(reader, "wanted-refs");
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        let parsed = parse_oid_hex(line, the_repository().hash_algo());
        let Some((oid, name)) = parsed.and_then(|(oid, rest)| Some((oid, rest.strip_prefix(b" ")?))) else {
            die!("expected wanted-ref, got '{}'", b(line));
        };
        let Ok(found) = sought.binary_search_by(|ref_| ref_.name[..].cmp(name)) else {
            die!("unexpected wanted-ref: '{}'", b(line));
        };
        sought[found].old_oid.set(oid);
    }
    if reader.status != PacketReadStatus::Delim {
        die!("error processing wanted refs: {}", status_number(reader));
    }
}

/// Lines of a hash, a blank and an URI.
fn receive_packfile_uris(reader: &mut PacketReader<'_>) -> Vec<Vec<u8>> {
    let hexsz = the_repository().hash_algo().hexsz();
    let mut uris = Vec::new();
    process_section_header(reader, "packfile-uris");
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        if line.get(hexsz) != Some(&b' ') {
            die!("expected '<hash> <uri>', got: {}", b(line));
        }
        uris.push(line.to_vec());
    }
    if reader.status != PacketReadStatus::Delim {
        die!("expected DELIM");
    }
    uris
}

pub(super) fn do_check_stateless_delimiter(stateless_rpc: bool, reader: &mut PacketReader<'_>) {
    check_stateless_delimiter(stateless_rpc, reader, tr!("git fetch-pack: expected response end packet"));
}

/// Downloads a pack, and returns its .keep file if there is one.
fn fetch_packfile_uri(line: &[u8], index_pack_args: &[Vec<u8>], gitmodules_oids: &mut OidSet) -> Option<Vec<u8>> {
    let repo = the_repository();
    let hexsz = repo.hash_algo().hexsz();
    let (hash, uri) = (&line[..hexsz], &line[hexsz + 1..]);
    let mut cmd = ChildProcess { git_cmd: true, no_stdin: true, out: -1, ..Default::default() };
    cmd.arg("http-fetch");
    cmd.arg(xstrfmt!("--packfile={}", b(hash)));
    cmd.args(index_pack_args.iter().map(|arg| xstrfmt!("--index-pack-arg={}", b(arg))));
    cmd.arg(uri);
    if start_command(&mut cmd) != 0 {
        die!("fetch-pack: unable to spawn http-fetch");
    }

    let mut kind = [0; 5];
    if read_in_full(cmd.out, &mut kind) != 5 || !matches!(&kind, b"keep\t" | b"pack\t") {
        die!("fetch-pack: expected pack or keep then TAB at start of http-fetch output");
    }
    let mut packhash = vec![0; hexsz + 1];
    if read_in_full(cmd.out, &mut packhash) != packhash.len() as isize || packhash.pop() != Some(b'\n') {
        die!("fetch-pack: expected hash then LF in http-fetch output");
    }
    parse_gitmodules_oids(cmd.out, gitmodules_oids);
    close(cmd.out);
    if finish_command(&mut cmd) != 0 {
        die!("fetch-pack: unable to finish http-fetch");
    }
    if hash != packhash {
        die!("fetch-pack: pack downloaded from {} does not match expected hash {}", b(uri), b(hash));
    }
    (&kind == b"keep\t")
        .then(|| xstrfmt!("{}/pack/pack-{}.keep", b(repo.objects().source().base().path()), b(&packhash)))
}

/// The progress of the negotiation.
struct Negotiation {
    negotiator: Box<dyn FetchNegotiator>,
    /// In the order in which the peer acknowledged them.
    common: Vec<ObjectId>,
    include_oids: Vec<ObjectId>,
    haves_to_send: i32,
    in_vain: i32,
    seen_ack: bool,
}

impl FetchPack {
    /// Returns whether "done" was sent.
    fn send_fetch_request(
        &self,
        negotiation: &mut Negotiation,
        fd_out: i32,
        args: &mut FetchPackArgs,
        wants: &RefList,
        sideband_all: bool,
    ) -> bool {
        let repo = the_repository();
        let supports = |feature| server_supports_feature("fetch", feature, false);
        let mut req_buf = Vec::new();
        write_command_and_capabilities(&mut req_buf, "fetch", args.server_options.as_ref());
        for (wanted, name) in [
            (args.use_thin_pack, "thin-pack"),
            (args.no_progress, "no-progress"),
            (args.include_tag, "include-tag"),
            (self.prefer_ofs_delta, "ofs-delta"),
            (sideband_all, "sideband-all"),
        ] {
            if wanted {
                packet_buf_write(&mut req_buf, format_args!("{name}"));
            }
        }

        // Add shallow-info and deepen request
        if supports("shallow") {
            add_shallow_requests(&mut req_buf, args);
        } else if is_repository_shallow(repo) || args.deepen {
            die!("Server does not support shallow requests");
        }

        // Add filter
        send_filter(args, &mut req_buf, supports("filter"));

        if supports("packfile-uris") {
            let known = self.uri_protocols.strings().filter(|s| matches!(*s, b"https" | b"http"));
            let to_send = known.collect::<Vec<_>>().join(&b","[..]);
            if !to_send.is_empty() {
                packet_buf_write(&mut req_buf, format_args!("packfile-uris {}", b(&to_send)));
            }
        }

        // add wants
        add_wants(wants, &mut req_buf);

        // Add all of the common commits we've found in previous rounds
        for oid in khash_order(&negotiation.common) {
            packet_buf_write(&mut req_buf, format_args!("have {oid}\n"));
        }

        let haves_added = add_haves(
            &mut *negotiation.negotiator,
            &mut req_buf,
            &mut negotiation.haves_to_send,
            &negotiation.include_oids,
        );
        negotiation.in_vain += haves_added;
        trace2::data_intmax("negotiation_v2", Some(repo), "haves_added", haves_added.into());
        trace2::data_intmax("negotiation_v2", Some(repo), "in_vain", negotiation.in_vain.into());
        let done = haves_added == 0 || (negotiation.seen_ack && negotiation.in_vain >= MAX_IN_VAIN);
        if done {
            packet_buf_write(&mut req_buf, format_args!("done\n"));
        }

        // Send request
        packet_buf_flush(&mut req_buf);
        if !write_in_full(fd_out, &req_buf) {
            die_errno!("unable to write request to remote");
        }
        done
    }

    fn receive_shallow_info(&mut self, args: &mut FetchPackArgs, reader: &mut PacketReader<'_>, si: &mut ShallowInfo) {
        let repo = the_repository();
        let mut shallows = OidArray::default();
        let mut unshallow_received = false;
        process_section_header(reader, "shallow-info");
        while reader.read() == PacketReadStatus::Normal {
            let line = text_line(reader);
            if let Some(arg) = line.strip_prefix(b"shallow ") {
                let Some(oid) = get_oid_hex(arg, repo.hash_algo()) else { die!("invalid shallow line: {}", b(line)) };
                shallows.append(oid);
            } else if let Some(arg) = line.strip_prefix(b"unshallow ") {
                receive_unshallow(line, arg);
                unshallow_received = true;
            } else {
                die!("expected shallow/unshallow, got {}", b(line));
            }
        }
        if !at_section_end(reader) {
            die!("error processing shallow info: {}", status_number(reader));
        }

        if args.deepen || unshallow_received {
            // Treat these as shallow lines caused by our depth settings. In v0, these
            // lines cannot cause refs to be rejected; do the same.
            for oid in &shallows.oid {
                register_shallow(repo, oid);
            }
            self.alternate_shallow_file = Some(setup_alternate_shallow(&mut self.shallow_lock, None));
            args.deepen = true;
        } else if !shallows.is_empty() {
            // Treat these as shallow lines caused by the remote being shallow. In v0,
            // remote refs that reach these objects are rejected (unless --update-shallow
            // is set); do the same.
            *si = ShallowInfo::new(Some(shallows));
            self.use_shallow_info(args, si);
        } else {
            self.alternate_shallow_file = None;
        }
    }

    /// Asks for objects until the server is ready to send the pack.
    fn negotiate(
        &mut self,
        args: &mut FetchPackArgs,
        negotiation: &mut Negotiation,
        fd_out: i32,
        reader: &mut PacketReader<'_>,
        refs: &RefList,
    ) {
        let repo = Some(the_repository());
        let mut negotiation_round = 0;
        let mut common_oid = the_repository().hash_algo().null_oid();
        trace2::region_enter("fetch-pack", "negotiation_v2", repo);
        loop {
            negotiation_round += 1;
            let leave_round = || {
                let round = format_args!("{}", negotiation_round);
                trace2::region_leave_printf("negotiation_v2", "round", repo, round);
            };
            let round = format_args!("{}", negotiation_round);
            trace2::region_enter_printf("negotiation_v2", "round", repo, round);
            if self.send_fetch_request(negotiation, fd_out, args, refs, reader.use_sideband) {
                leave_round();
                break;
            }

            // Process ACKs/NAKs
            let mut received_ready = false;
            process_section_header(reader, "acknowledgments");
            while process_ack(&mut *negotiation.negotiator, reader, &mut common_oid, &mut received_ready) {
                negotiation.in_vain = 0;
                negotiation.seen_ack = true;
                negotiation.common.push(common_oid);
            }
            leave_round();
            if received_ready {
                // Don't check for response delimiter; get_pack() will read the rest of
                // this response.
                break;
            }
            do_check_stateless_delimiter(args.stateless_rpc, reader);
        }
        trace2::region_leave("fetch-pack", "negotiation_v2", repo);
        trace2::data_intmax("negotiation_v2", repo, "total_rounds", negotiation_round);
    }

    /// Replaces an 'auto' filter by the one that the promisor remotes suggest.
    fn resolve_auto_filter(args: &mut FetchPackArgs) {
        let options = &mut args.filter_options;
        if options.choice != ListObjectsFilterChoice::Auto {
            return;
        }
        let constructed_filter = promisor_remote_construct_filter(the_repository());
        options.release();
        // Disallow 'auto' as a result of the resolution of this 'auto' filter below
        options.allow_auto_filter = false;
        if let Some(filter) = constructed_filter
            && let Err(err) = options.gently_parse(&filter)
        {
            die!("couldn't resolve 'auto' filter '{}': {}", b(&filter), b(&err));
        }
    }

    pub(super) fn do_fetch_pack_v2(
        &mut self,
        args: &mut FetchPackArgs,
        fd: &mut [i32; 2],
        orig_refs: &[RefPtr],
        sought: &mut [RefPtr],
        si: &mut ShallowInfo,
        mut pack_lockfiles: Option<&mut StringList<Tempfile>>,
    ) -> RefList {
        let repo = the_repository();
        let mut refs = copy_ref_list(orig_refs);
        let mut fsck_options = FsckOptions::new(repo, FsckOptionsType::MissingGitmodules);

        if let Some(info) = server_feature_v2("promisor-remote") {
            promisor_remote_reply(&info);
        }
        Self::resolve_auto_filter(args);

        let mut negotiator = new_negotiator(args);
        let mut reader = new_reader(fd[0]);
        if git_env_bool("GIT_TEST_SIDEBAND_ALL", true) && server_supports_feature("fetch", "sideband-all", false) {
            reader.use_sideband = true;
            reader.me = "fetch-pack";
        }

        // v2 supports these by default
        self.allow_unadvertised_object_request = true;
        self.use_sideband = UseSideband::Large;
        args.deepen |= args.depth > 0 || args.deepen_since.is_some() || args.deepen_not.is_some();

        // Filter 'refs' by 'sought' and those that aren't local
        sort_by_name(&mut refs);
        sort_by_name(sought);
        self.mark_complete_and_common_ref(&mut *negotiator, args, &refs);
        self.filter_refs(args, &mut refs, sought);
        let done = !args.refetch && everything_local(args, &refs);
        mark_tips(&mut *negotiator, args.negotiation_restrict_tips.as_ref());
        let include_oids = existing_oids(args.negotiation_include_tips.as_ref());
        self.insert_alternates(&mut *negotiator);

        let mut packfile_uris = Vec::new();
        let mut index_pack_args = Vec::new();
        if !done {
            let mut negotiation = Negotiation {
                negotiator,
                common: Vec::new(),
                include_oids,
                haves_to_send: INITIAL_FLUSH,
                in_vain: 0,
                seen_ack: false,
            };
            self.negotiate(args, &mut negotiation, fd[1], &mut reader, &refs);

            // Check for shallow-info section
            if at_section_header(&mut reader, "shallow-info") {
                self.receive_shallow_info(args, &mut reader, si);
            }
            if at_section_header(&mut reader, "wanted-refs") {
                receive_wanted_refs(&mut reader, sought);
            }

            // get the pack(s)
            if git_env_bool("GIT_TRACE_REDACT", true) {
                reader.options |= PACKET_READ_REDACT_URI_PATH;
            }
            if at_section_header(&mut reader, "packfile-uris") {
                packfile_uris = receive_packfile_uris(&mut reader);
            }
            // We don't expect more URIs. Reset to avoid expensive URI check.
            reader.options &= !PACKET_READ_REDACT_URI_PATH;

            process_section_header(&mut reader, "packfile");

            // this is the final request we'll make of the server; do a half-duplex
            // shutdown to indicate that they can hang up as soon as the pack is sent.
            close(fd[1]);
            fd[1] = -1;

            let index_pack_args = (!packfile_uris.is_empty()).then_some(&mut index_pack_args);
            let oids = &mut fsck_options.gitmodules_found;
            self.get_pack(args, fd, pack_lockfiles.as_deref_mut(), index_pack_args, sought, oids);
            do_check_stateless_delimiter(args.stateless_rpc, &mut reader);
        }

        if !packfile_uris.is_empty() {
            trace2::region_enter("fetch-pack", "packfile-uris", Some(repo));
            trace2::data_intmax("fetch-pack", Some(repo), "packfile-uris/count", packfile_uris.len() as i64);
            for line in &packfile_uris {
                let keep = fetch_packfile_uri(line, &index_pack_args, &mut fsck_options.gitmodules_found);
                if let (Some(keep), Some(pack_lockfiles)) = (keep, &mut pack_lockfiles) {
                    super::append_lockfile(pack_lockfiles, keep, args);
                }
            }
            trace2::region_leave("fetch-pack", "packfile-uris", Some(repo));
        }

        if fsck_finish(&mut fsck_options) != 0 {
            die!("fsck failed");
        }
        refs
    }
}
