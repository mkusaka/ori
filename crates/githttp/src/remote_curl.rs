//! `git remote-http` and its aliases: the remote helper for HTTP and FTP.
//! Ported from remote-curl.c.

use crate::curl::version_num;
use crate::http::*;
use crate::http_walker::get_http_walker;
use curl_sys::*;
use gitcore::connect::{REF_NORMAL, discover_version, get_remote_heads};
use gitcore::cstdlib::{c_str, strtol, strtoumax};
use gitcore::environment::get_log_output_encoding;
use gitcore::git_zlib::GitZstream;
use gitcore::hash::HashAlgo;
use gitcore::hex::{get_oid_hex, parse_oid_hex};
use gitcore::oid_array::OidArray;
use gitcore::parse::git_env_bool;
use gitcore::pkt_line::*;
use gitcore::protocol::{ProtocolVersion, get_protocol_version_config};
use gitcore::quote::unquote_c_style;
use gitcore::remote::{RefList, RefPtr, alloc_ref, remote_get, resolve_remote_symref};
use gitcore::repository::the_repository;
use gitcore::run_command::{ChildProcess, finish_command, run_command, start_command};
use gitcore::setup::setup_git_directory_gently;
use gitcore::stdio::{exit, flush_stdout, stdin};
use gitcore::transport::transport_anonymize_url;
use gitcore::url::end_url_with_slash;
use gitcore::usage::b;
use gitcore::utf8::reencode_string;
use gitcore::walker::{Target, WalkerOptions, walker_fetch};
use gitcore::wrapper::{close, xread};
use gitcore::write_or_die::write_or_die;
use gitcore::{BUG, addf, die, eprintf, error, printf, strbuf, trace2, warning, xstrfmt};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushCert {
    Never,
    IfAsked,
    Always,
}

struct Options {
    verbosity: i32,
    depth: u64,
    deepen_since: Option<Vec<u8>>,
    deepen_not: Vec<Vec<u8>>,
    push_options: Vec<Vec<u8>>,
    filter: Option<Vec<u8>>,
    progress: bool,
    check_self_contained_and_connected: bool,
    cloning: bool,
    update_shallow: bool,
    followtags: bool,
    dry_run: bool,
    thin: bool,
    push_cert: PushCert,
    deepen_relative: bool,
    /// See the documentation of the corresponding flag in fetch_pack.rs.
    from_promisor: bool,
    refetch: bool,
    atomic: bool,
    object_format: bool,
    force_if_includes: bool,
    hash_algo: Option<HashAlgo>,
}

enum SetOption {
    Ok,
    Invalid,
    Unsupported,
}

struct Discovery {
    service: Vec<u8>,
    /// Without the header of the service.
    buf: Vec<u8>,
    refs: RefList,
    version: ProtocolVersion,
    proto_git: bool,
}

/// The global state of remote-curl.c
struct RemoteCurl {
    /// always ends with a trailing slash
    url: Vec<u8>,
    options: Options,
    cas_options: Vec<Vec<u8>>,
    last_discovery: Option<Rc<Discovery>>,
}

/// Tries to detect the hash algorithm used by the remote repository when using
/// the dumb HTTP transport. As dumb transports cannot tell us the object hash
/// directly have to derive it from the advertised ref lengths.
fn detect_hash_algo(buf: &[u8]) -> Option<HashAlgo> {
    match buf.iter().position(|&c| c == b'\t') {
        // In case the remote has no refs we have no way to reliably determine
        // the object hash used by that repository. In that case we simply fall
        // back to SHA1, which may or may not be correct.
        None => Some(HashAlgo::Sha1),
        Some(len) => HashAlgo::by_length(len / 2),
    }
}

fn show_http_message(kind: &[u8], charset: &[u8], msg: &[u8]) {
    // We only show text/plain parts, as other types are likely
    // to be ugly to look at on the user's terminal.
    if kind != b"text/plain" {
        return;
    }
    let reencoded =
        if charset.is_empty() { None } else { reencode_string(msg, &get_log_output_encoding(), Some(charset)) };
    let mut msg = reencoded.unwrap_or_else(|| msg.to_vec());
    strbuf::trim(&mut msg);
    if !msg.is_empty() {
        c_str(&msg).split(|&c| c == b'\n').for_each(|line| eprintf!("remote: {}\n", b(line)));
    }
}

fn get_protocol_http_header(version: ProtocolVersion) -> Option<Vec<u8>> {
    (version > ProtocolVersion::V0).then(|| xstrfmt!("Git-Protocol: version={}", version as i32))
}

/// Returns where the part for the service starts if this is smart HTTP.
fn check_smart_http(buf: &[u8], service: &[u8], kind: &[u8]) -> Option<usize> {
    // If we don't see x-$service-advertisement, then it's not smart-http.
    // But once we do, we commit to it and assume any other protocol
    // violations are hard errors.
    let rest = kind.strip_prefix(b"application/x-").and_then(|p| p.strip_prefix(service));
    if rest != Some(b"-advertisement") {
        return None;
    }

    let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_DIE_ON_ERR_PACKET;
    let mut reader = PacketReader::new(-1, Some(buf), options);
    if reader.read() != PacketReadStatus::Normal {
        die!("invalid server response; expected service, got flush packet");
    }
    let line = c_str(reader.line().unwrap_or_default()).to_vec();
    if line.strip_prefix(b"# service=") == Some(service) {
        // The header can include additional metadata lines, up
        // until a packet flush marker.  Ignore these now, but
        // in the future we might start to scan them.
        while reader.read() == PacketReadStatus::Normal && reader.line().is_some_and(|line| !line.is_empty()) {}

        // v0 smart http; callers expect us to soak up the
        // service and header packets
        Some(buf.len() - reader.src_buffer.map_or(0, <[u8]>::len))
    } else if line == b"version 2" {
        // v2 smart http; do not consume version packet, which will
        // be handled elsewhere.
        Some(0)
    } else {
        die!("invalid server response; got '{}'", b(&line));
    }
}

impl RemoteCurl {
    fn set_option(&mut self, name: &[u8], value: &[u8]) -> SetOption {
        let options = &mut self.options;
        // As strncmp() does, takes abbreviations.
        let is = |full: &str| full.as_bytes().starts_with(name);
        let family = |value: u32| set_git_curl_ipresolve(value as i32);

        let flag = if is("verbosity") {
            let (v, used) = strtol(value);
            if used == 0 || used != value.len() {
                return SetOption::Invalid;
            }
            options.verbosity = v as i32;
            return SetOption::Ok;
        } else if is("progress") {
            &mut options.progress
        } else if is("depth") {
            let (v, used) = strtoumax(value);
            if used == 0 || used != value.len() {
                return SetOption::Invalid;
            }
            options.depth = v;
            return SetOption::Ok;
        } else if is("deepen-since") {
            options.deepen_since = Some(value.to_vec());
            return SetOption::Ok;
        } else if is("deepen-not") {
            options.deepen_not.push(value.to_vec());
            return SetOption::Ok;
        } else if is("deepen-relative") {
            &mut options.deepen_relative
        } else if is("followtags") {
            &mut options.followtags
        } else if is("dry-run") {
            &mut options.dry_run
        } else if is("check-connectivity") {
            &mut options.check_self_contained_and_connected
        } else if is("cas") {
            let value = if value.first() == Some(&b'"') {
                match unquote_c_style(value) {
                    Some((value, _)) => value,
                    None => return SetOption::Invalid,
                }
            } else {
                value.to_vec()
            };
            self.cas_options.push([b"--force-with-lease=", &value[..]].concat());
            return SetOption::Ok;
        } else if is("force-if-includes") {
            &mut options.force_if_includes
        } else if is("cloning") {
            &mut options.cloning
        } else if is("update-shallow") {
            &mut options.update_shallow
        } else if is("pushcert") {
            options.push_cert = match value {
                b"true" => PushCert::Always,
                b"false" => PushCert::Never,
                b"if-asked" => PushCert::IfAsked,
                _ => return SetOption::Invalid,
            };
            return SetOption::Ok;
        } else if is("atomic") {
            &mut options.atomic
        } else if is("thin") {
            &mut options.thin
        } else if is("push-option") {
            let value = if value.first() == Some(&b'"') {
                match unquote_c_style(value) {
                    Some((value, _)) => value,
                    None => die!("invalid quoting in push-option value: '{}'", b(value)),
                }
            } else {
                value.to_vec()
            };
            options.push_options.push(value);
            return SetOption::Ok;
        } else if is("family") {
            match value {
                b"ipv4" => family(CURL_IPRESOLVE_V4 as u32),
                b"ipv6" => family(CURL_IPRESOLVE_V6 as u32),
                b"all" => family(CURL_IPRESOLVE_WHATEVER as u32),
                _ => return SetOption::Invalid,
            }
            return SetOption::Ok;
        } else if is("from-promisor") {
            options.from_promisor = true;
            return SetOption::Ok;
        } else if is("refetch") {
            options.refetch = true;
            return SetOption::Ok;
        } else if is("filter") {
            options.filter = Some(value.to_vec());
            return SetOption::Ok;
        } else if is("object-format") {
            options.object_format = true;
            if value != b"true" {
                die!("unknown value for object-format: {}", b(value));
            }
            return SetOption::Ok;
        } else {
            return SetOption::Unsupported;
        };
        *flag = match value {
            b"true" => true,
            b"false" => false,
            _ => return SetOption::Invalid,
        };
        SetOption::Ok
    }

    fn parse_git_refs(&mut self, buf: &[u8], for_push: bool) -> (ProtocolVersion, RefList) {
        let options = PACKET_READ_CHOMP_NEWLINE | PACKET_READ_GENTLE_ON_EOF | PACKET_READ_DIE_ON_ERR_PACKET;
        let mut reader = PacketReader::new(-1, Some(buf), options);
        let version = discover_version(&mut reader);
        let mut list = RefList::new();
        match version {
            // Do nothing.  This isn't a list of refs but rather a
            // capability advertisement.  Client would have run
            // 'stateless-connect' so we'll dump this capability listing
            // and let them request the refs themselves.
            ProtocolVersion::V2 => {}
            ProtocolVersion::V1 | ProtocolVersion::V0 => {
                let flags = if for_push { REF_NORMAL } else { 0 };
                // The shallow points are for the program that reads all of this again.
                list = get_remote_heads(&mut reader, flags, None, Some(&mut OidArray::default()));
                self.options.hash_algo = Some(reader.hash_algo);
            }
            ProtocolVersion::Unknown => BUG!("unknown protocol version"),
        }
        (version, list)
    }

    fn parse_info_refs(&mut self, buf: &[u8]) -> RefList {
        let Some(algo) = detect_hash_algo(buf) else {
            die!(
                "{}info/refs not valid: could not determine hash algorithm; is this a git repository?",
                b(&transport_anonymize_url(&self.url))
            );
        };
        self.options.hash_algo = Some(algo);

        // Set the repository's hash algo to whatever we have just detected.
        // This ensures that we can correctly parse the remote references.
        the_repository().set_hash_algo(algo);

        let mut refs = RefList::new();
        // What follows the last newline is not looked at.
        for line in buf.split_inclusive(|&c| c == b'\n').filter_map(|line| line.strip_suffix(b"\n")) {
            let mid = line.iter().rposition(|&c| c == b'\t').filter(|&mid| mid == algo.hexsz());
            let Some(mid) = mid else {
                die!("{}info/refs not valid: is this a git repository?", b(&transport_anonymize_url(&self.url)));
            };
            let ref_ = alloc_ref(c_str(&line[mid + 1..]));
            if let Some(oid) = get_oid_hex(&line[..mid], algo) {
                ref_.old_oid.set(oid);
            }
            refs.push(ref_);
        }

        let head = alloc_ref("HEAD");
        match http_fetch_ref(&self.url, b"HEAD") {
            Some(FetchedRef::Oid(oid)) => head.old_oid.set(oid),
            Some(FetchedRef::Symref(name)) => _ = head.symref.replace(Some(name)),
            None => return refs,
        }
        if resolve_remote_symref(&head, &refs) {
            refs.insert(0, head);
        }
        refs
    }

    fn discover_refs(&mut self, service: &str, for_push: bool) -> Rc<Discovery> {
        self.discover_service(service.as_bytes(), for_push)
    }

    fn discover_service(&mut self, service: &[u8], for_push: bool) -> Rc<Discovery> {
        let mut version = get_protocol_version_config();
        if let Some(last) = &self.last_discovery
            && last.service == service
        {
            return last.clone();
        }
        self.last_discovery = None;

        let mut refs_url = [&self.url[..], b"info/refs"].concat();
        let is_http = self.url.starts_with(b"http://") || self.url.starts_with(b"https://");
        let maybe_smart = is_http && git_env_bool("GIT_SMART_HTTP", true);
        if maybe_smart {
            refs_url.push(if self.url.contains(&b'?') { b'&' } else { b'?' });
            addf!(refs_url, "service={}", b(service));
        }

        // NEEDSWORK: If we are trying to use protocol v2 and we are planning
        // to perform any operation that doesn't involve upload-pack (i.e., a
        // fetch, ls-remote, etc), then fallback to v0 since we don't know how
        // to do anything else (like push or remote archive) via v2.
        if version == ProtocolVersion::V2 && service != b"git-upload-pack" {
            version = ProtocolVersion::V0;
        }

        // Add the extra Git-Protocol header
        let extra_headers: Vec<_> = get_protocol_http_header(version).into_iter().collect();
        let (mut kind, mut charset, mut effective_url, mut buffer) = Default::default();
        let mut http_options = HttpGetOptions {
            content_type: Some(&mut kind),
            charset: Some(&mut charset),
            effective_url: Some(&mut effective_url),
            base_url: Some(&mut self.url),
            extra_headers: &extra_headers,
            initial_request: true,
            no_cache: true,
            ..HttpGetOptions::default()
        };
        let http_ret = http_get_strbuf(&refs_url, Some(&mut buffer), &mut http_options);
        let retry_after = http_options.retry_after;
        if http_ret != HttpResult::Ok {
            show_http_message(&kind, &charset, &buffer);
        }
        let url = transport_anonymize_url(&self.url);
        match http_ret {
            HttpResult::Ok => {}
            HttpResult::MissingTarget => die!("repository '{}' not found", b(&url)),
            HttpResult::Noauth => die!("Authentication failed for '{}'", b(&url)),
            HttpResult::NoMatchPublicKey => {
                die!("unable to access '{}' with http.pinnedPubkey configuration: {}", b(&url), b(&curl_errorstr()))
            }
            HttpResult::RateLimited if retry_after > 0 => {
                die!("rate limited by '{}', please try again in {} seconds", b(&url), retry_after)
            }
            HttpResult::RateLimited => die!("rate limited by '{}', please try again later", b(&url)),
            _ => die!("unable to access '{}': {}", b(&url), b(&curl_errorstr())),
        }

        if self.options.verbosity != 0 && !refs_url.starts_with(&self.url) {
            warning!("redirecting to {}", b(&url));
        }

        let smart = if maybe_smart { check_smart_http(&buffer, service, &kind) } else { None };
        let (version, refs) = match smart {
            Some(start) => {
                buffer.drain(..start);
                self.parse_git_refs(&buffer, for_push)
            }
            None => (ProtocolVersion::V0, self.parse_info_refs(&buffer)),
        };
        let last =
            Rc::new(Discovery { service: service.to_vec(), buf: buffer, refs, version, proto_git: smart.is_some() });
        self.last_discovery = Some(last.clone());
        last
    }

    fn output_refs(&self, refs: &[RefPtr]) {
        if self.options.object_format
            && let Some(algo) = self.options.hash_algo
        {
            printf!(":object-format {}\n", algo.name());
            the_repository().set_hash_algo(algo);
        }
        for ref_ in refs {
            match &*ref_.symref.borrow() {
                Some(symref) => printf!("@{} {}\n", b(symref), b(&ref_.name)),
                None => printf!("{} {}\n", ref_.old_oid.get(), b(&ref_.name)),
            }
        }
        printf!("\n");
        flush_stdout();
    }
}

/// `struct rpc_state`
struct RpcState {
    service_name: Vec<u8>,
    service_url: Vec<u8>,
    hdr_content_type: Vec<u8>,
    hdr_accept: Vec<u8>,
    hdr_accept_language: Option<Vec<u8>>,
    protocol_header: Option<Vec<u8>>,
    buf: Vec<u8>,
    alloc: usize,
    pos: usize,
    out: i32,
    gzip_request: bool,
    initial_buffer: bool,

    /// Whenever a pkt-line is read into buf, append the 4 characters
    /// denoting its length before appending the payload.
    write_line_lengths: bool,

    /// Used by rpc_out. This is true if a flush has been
    /// read, but the corresponding line length (if write_line_lengths is
    /// true) and EOF have not been sent to libcurl. Since each flush marks
    /// the end of a request, each flush must be completely sent before any
    /// further reading occurs.
    flush_read_but_not_sent: bool,
}

impl RpcState {
    fn new(url: &[u8], service: &[u8], version: ProtocolVersion, out: i32) -> RpcState {
        RpcState {
            service_name: service.to_vec(),
            service_url: [url, service].concat(),
            hdr_content_type: xstrfmt!("Content-Type: application/x-{}-request", b(service)),
            hdr_accept: xstrfmt!("Accept: application/x-{}-result", b(service)),
            hdr_accept_language: http_get_accept_language_header(),
            protocol_header: get_protocol_http_header(version),
            buf: Vec::new(),
            alloc: http_post_buffer() as usize,
            pos: 0,
            out,
            gzip_request: false,
            initial_buffer: false,
            write_line_lengths: false,
            flush_read_but_not_sent: false,
        }
    }

    /// Appends the result of reading from `out` to `buf` if there is enough
    /// space, and tells how that went. If `write_line_lengths` is true, appends
    /// the line length as a 4-byte hexadecimal string before.
    fn read_from_out(&mut self, options: u32) -> Option<PacketReadStatus> {
        let header = if self.write_line_lengths { 4 } else { 0 };
        let left = self.alloc.saturating_sub(self.buf.len() + header);
        if left < LARGE_PACKET_MAX {
            return None;
        }
        let mut packet = Vec::new();
        let status = packet_read_with_status(self.out, &mut None, &mut packet, left, options);
        if self.write_line_lengths {
            match status {
                PacketReadStatus::Eof => {
                    if options & PACKET_READ_GENTLE_ON_EOF == 0 {
                        die!("shouldn't have EOF when not gentle on EOF");
                    }
                }
                PacketReadStatus::Normal => self.buf.extend_from_slice(&packet_header(packet.len() + 4)),
                PacketReadStatus::Delim => self.buf.extend_from_slice(b"0001"),
                PacketReadStatus::Flush => self.buf.extend_from_slice(b"0000"),
                PacketReadStatus::ResponseEnd => die!("remote server sent unexpected response end packet"),
                PacketReadStatus::Error => BUG!("read errors are fatal"),
            }
        }
        self.buf.extend_from_slice(&packet);
        Some(status)
    }

    fn can_retry(&self) -> bool {
        matches!(&self.service_name[..], b"git-upload-pack" | b"git-upload-archive")
    }
}

impl RequestBody for RpcState {
    /// `rpc_out()`
    fn read(&mut self, buf: &mut [u8]) -> usize {
        if self.pos == self.buf.len() {
            self.initial_buffer = false;
            self.buf.clear();
            self.pos = 0;
            // If flush_read_but_not_sent is true, we have already read one
            // full request but have not fully sent it + EOF, which is why
            // we need to refrain from reading.
            if !self.flush_read_but_not_sent {
                match self.read_from_out(0) {
                    None => BUG!("The entire rpc->buf should be larger than LARGE_PACKET_MAX"),
                    Some(PacketReadStatus::Flush) => self.flush_read_but_not_sent = true,
                    Some(_) => {}
                }
            }
        }
        let avail = self.buf.len() - self.pos;
        if self.flush_read_but_not_sent && avail == 0 {
            // The line length either does not need to be sent at
            // all or has already been completely sent. Now we can
            // return 0, indicating EOF, meaning that the flush has
            // been fully sent.
            self.flush_read_but_not_sent = false;
            return 0;
        }
        let avail = avail.min(buf.len());
        buf[..avail].copy_from_slice(&self.buf[self.pos..self.pos + avail]);
        self.pos += avail;
        avail
    }

    /// `rpc_seek()`
    fn seek(&mut self, offset: i64) -> i32 {
        if self.initial_buffer {
            return match usize::try_from(offset) {
                Ok(offset) if offset <= self.buf.len() => {
                    self.pos = offset;
                    CURL_SEEKFUNC_OK
                }
                _ => {
                    error!("curl seek would be outside of rpc buffer");
                    CURL_SEEKFUNC_FAIL
                }
            };
        }
        error!("unable to rewind rpc post data - try increasing http.postBuffer");
        CURL_SEEKFUNC_FAIL
    }
}

#[derive(Default)]
struct CheckPktlineState {
    len_buf: [u8; 4],
    len_filled: usize,
    remaining: usize,
}

impl CheckPktlineState {
    fn check(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            if self.remaining == 0 {
                let digits = data.len().min(4 - self.len_filled);
                self.len_buf[self.len_filled..self.len_filled + digits].copy_from_slice(&data[..digits]);
                self.len_filled += digits;
                data = &data[digits..];
                if self.len_filled == 4 {
                    self.remaining = match packet_length(&self.len_buf) {
                        None => die!("remote-curl: bad line length character: {}", b(c_str(&self.len_buf))),
                        Some(2) => die!("remote-curl: unexpected response end packet"),
                        Some(len) => len.saturating_sub(4),
                    };
                    self.len_filled = 0;
                }
            }
            let skipped = data.len().min(self.remaining);
            data = &data[skipped..];
            self.remaining -= skipped;
        }
    }
}

/// `struct rpc_in_data`, which the slot shares with post_rpc()
#[derive(Default)]
struct RpcInData {
    any_written: Cell<bool>,
    check_pktline: bool,
    pktline_state: RefCell<CheckPktlineState>,
}

/// A writer for the slot, which passes the response on to `fd`.
fn rpc_in(slot: &ActiveRequestSlot, data: &[u8], state: &RpcInData, fd: i32) -> usize {
    match slot.getinfo_long(CURLINFO_RESPONSE_CODE) {
        Ok(response_code) if response_code < 300 => {}
        _ => return data.len(),
    }
    if !data.is_empty() {
        state.any_written.set(true);
    }
    if state.check_pktline {
        state.pktline_state.borrow_mut().check(data);
    }
    write_or_die(fd, data);
    data.len()
}

fn report_rpc_error(results: &SlotResults) {
    let mut msg = Vec::new();
    if results.http_code != 0 && results.http_code != 200 {
        addf!(msg, "HTTP {}", results.http_code);
    }
    if results.curl_result != CURLE_OK {
        if !msg.is_empty() {
            msg.push(b' ');
        }
        addf!(msg, "curl {}", results.curl_result);
        let errorstr = curl_errorstr();
        if !errorstr.is_empty() {
            addf!(msg, " {}", b(&errorstr));
        }
    }
    error!("RPC failed; {}", b(&msg));
}

type Results = Rc<Cell<SlotResults>>;

fn probe_rpc(rpc: &RpcState, results: &Results) -> HttpResult {
    let slot = get_active_slot();
    let mut headers = http_copy_default_headers();
    headers.append(&rpc.hdr_content_type);
    headers.append(&rpc.hdr_accept);
    http_auth(|c| http_append_auth_header(c, &mut headers));

    slot.setopt_long(CURLOPT_NOBODY, 0);
    slot.setopt_long(CURLOPT_POST, 1);
    slot.setopt_str(CURLOPT_URL, Some(&rpc.service_url));
    slot.setopt_str(CURLOPT_ACCEPT_ENCODING, None);
    slot.set_postfields(b"0000".to_vec());
    slot.set_headers(headers);
    slot.set_writer(|_, data| data.len());

    results.take();
    run_one_slot(&slot, results)
}

/// Whether to try again after this result.
fn retry_after_wait(err: HttpResult, can_retry: bool, results: &Results, attempt: &mut usize) -> bool {
    if !can_retry || err != HttpResult::RateLimited {
        return false;
    }
    *attempt += 1;
    let results = results.get();
    http_retry_wait(results.http_code, results.retry_after, *attempt)
}

/// If `flush_received` is true, do not attempt to read any more; just use what's
/// in `buf`. The response goes to `fd`. Returns whether that worked.
fn post_rpc(
    rpc: &Rc<RefCell<RpcState>>,
    verbosity: i32,
    fd: i32,
    stateless_connect: bool,
    flush_received: bool,
) -> bool {
    let results = Results::default();
    let mut gzip_body: Option<Vec<u8>> = None;
    let mut large_request = false;
    let mut needs_100_continue = false;
    let mut attempt = 0;
    let can_retry = rpc.borrow().can_retry();

    // Try to load the entire request, if we can fit it into the
    // allocated buffer space we can use HTTP/1.0 and avoid the
    // chunked encoding mess.
    if !flush_received {
        loop {
            match rpc.borrow_mut().read_from_out(0) {
                None => {
                    large_request = true;
                    break;
                }
                Some(PacketReadStatus::Flush) => break,
                Some(_) => {}
            }
        }
    }

    if large_request {
        let err = loop {
            let err = probe_rpc(&rpc.borrow(), &results);
            if err == HttpResult::Reauth {
                http_reauth_prepare(false);
            } else if !retry_after_wait(err, can_retry, &results, &mut attempt) {
                break err;
            }
        };
        if err != HttpResult::Ok {
            report_rpc_error(&results.get());
            return false;
        }
        needs_100_continue =
            results.get().auth_avail as u64 & CURLAUTH_GSSNEGOTIATE != 0 || http_auth(|c| c.authtype.is_some());
    }

    let (err, state) = loop {
        let slot = {
            let rpc = rpc.borrow();
            let mut headers = http_copy_default_headers();
            headers.append(&rpc.hdr_content_type);
            headers.append(&rpc.hdr_accept);
            headers.append(if needs_100_continue { "Expect: 100-continue" } else { "Expect:" });
            http_auth(|c| http_append_auth_header(c, &mut headers));
            // Add Accept-Language header and the extra Git-Protocol header
            rpc.hdr_accept_language.iter().chain(&rpc.protocol_header).for_each(|h| headers.append(h));

            let slot = get_active_slot();
            slot.setopt_long(CURLOPT_NOBODY, 0);
            slot.setopt_long(CURLOPT_POST, 1);
            slot.setopt_str(CURLOPT_URL, Some(&rpc.service_url));
            slot.setopt_str(CURLOPT_ACCEPT_ENCODING, Some(b""));

            // A retry finds that the previous run has set up the gzip buffer already.
            let compress = gzip_body.is_none() && !large_request && rpc.gzip_request && rpc.buf.len() > 1024;
            if compress {
                // The client backend isn't giving us compressed data so
                // we can try to deflate it ourselves, this may save on
                // the transfer time.
                let body = gzip(&rpc.buf);
                if verbosity > 1 {
                    let (name, from, to) = (b(&rpc.service_name), rpc.buf.len(), body.len());
                    eprintf!("POST {} (gzip {} to {} bytes)\n", name, from, to);
                }
                gzip_body = Some(body);
            }
            if large_request {
                // The request body is large and the size cannot be predicted.
                // We must use chunked encoding to send it.
                if version_num() < 0x07_4200 {
                    headers.append("Transfer-Encoding: chunked");
                }
                if verbosity > 1 {
                    eprintf!("POST {} (chunked)\n", b(&rpc.service_name));
                }
            } else if let Some(body) = &gzip_body {
                headers.append("Content-Encoding: gzip");
                slot.set_postfields(body.clone());
            } else {
                // We know the complete request size in advance, use the
                // more normal Content-Length approach.
                slot.set_postfields(rpc.buf.clone());
                if verbosity > 1 {
                    eprintf!("POST {} ({} bytes)\n", b(&rpc.service_name), rpc.buf.len());
                }
            }
            slot.set_headers(headers);
            slot
        };
        if large_request {
            rpc.borrow_mut().initial_buffer = true;
            slot.set_body(rpc.clone());
        }
        let state = Rc::new(RpcInData { check_pktline: stateless_connect, ..RpcInData::default() });
        let shared = state.clone();
        slot.set_writer(move |slot, data| rpc_in(slot, data, &shared, fd));
        slot.setopt_long(CURLOPT_FAILONERROR, 0);

        results.take();
        let err = run_one_slot(&slot, &results);
        if !large_request && !state.any_written.get() {
            if err == HttpResult::Reauth {
                http_reauth_prepare(false);
                continue;
            }
            if retry_after_wait(err, can_retry, &results, &mut attempt) {
                continue;
            }
        }
        break (err, state);
    };
    let mut ok = state.any_written.get();
    if err != HttpResult::Ok {
        report_rpc_error(&results.get());
        ok = false;
    }
    let pktline_state = state.pktline_state.borrow();
    if pktline_state.len_filled != 0 {
        error!("{} bytes of length header were received", pktline_state.len_filled);
        ok = false;
    }
    if pktline_state.remaining != 0 {
        error!("{} bytes of body are still expected", pktline_state.remaining);
        ok = false;
    }
    if stateless_connect {
        packet_response_end(fd);
    }
    ok
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut stream = GitZstream::deflate_init_gzip(gitcore::git_zlib::Z_BEST_COMPRESSION);
    let mut body = vec![0; stream.deflate_bound(data.len())];
    let io = stream.deflate(data, &mut body, gitcore::git_zlib::Z_FINISH);
    if io.status != gitcore::git_zlib::Z_STREAM_END {
        die!("cannot deflate request; zlib deflate error {}", io.status);
    }
    let ret = stream.deflate_end_gently();
    if ret != gitcore::git_zlib::Z_OK {
        die!("cannot deflate request; zlib end error {}", ret);
    }
    body.truncate(stream.total_out());
    body
}

impl RemoteCurl {
    /// Runs the program that knows the protocol. Returns 0 if everything worked.
    fn rpc_service(
        &self,
        service: &str,
        gzip_request: bool,
        heads: &Discovery,
        client_argv: Vec<Vec<u8>>,
        preamble: &[u8],
    ) -> i32 {
        let mut client = ChildProcess::new();
        (client.in_, client.out) = (-1, -1);
        client.git_cmd = true;
        client.args = client_argv;
        if start_command(&mut client) != 0 {
            exit(1);
        }
        write_or_die(client.in_, preamble);
        write_or_die(client.in_, &heads.buf);

        let mut rpc = RpcState::new(&self.url, service.as_bytes(), heads.version, client.out);
        rpc.gzip_request = gzip_request;
        let rpc = Rc::new(RefCell::new(rpc));
        let mut ok = true;
        while ok {
            {
                let rpc = &mut *rpc.borrow_mut();
                rpc.pos = 0;
                if packet_read(rpc.out, &mut rpc.buf, rpc.alloc, 0) == Some(0) {
                    break;
                }
            }
            ok = post_rpc(&rpc, self.options.verbosity, client.in_, false, false);
        }

        close(client.in_);
        client.in_ = -1;
        let mut rpc_result = Vec::new();
        if ok {
            strbuf::read(&mut rpc_result, client.out, 0);
        } else {
            while xread(client.out, &mut [0; 4096]) > 0 {}
        }
        close(client.out);
        client.out = -1;

        let err = finish_command(&mut client) | if ok { 0 } else { -1 };
        if !rpc_result.is_empty() {
            write_or_die(1, &rpc_result);
        }
        err
    }

    fn fetch_dumb(&self, to_fetch: &[RefPtr]) -> i32 {
        if self.options.depth != 0 || self.options.deepen_since.is_some() {
            die!("dumb http transport does not support shallow capabilities");
        }
        let target = |ref_: &RefPtr| Target { name: ref_.old_oid.get().to_string().into_bytes(), write_ref: None };
        let targets: Vec<_> = to_fetch.iter().map(target).collect();
        let options = WalkerOptions {
            get_verbosely: self.options.verbosity >= 3,
            get_progress: self.options.progress,
            get_recover: false,
        };
        let walker = get_http_walker(&self.url, options);
        if walker_fetch(&walker, &targets, false, None) != 0 { error!("fetch failed.") } else { 0 }
    }

    fn fetch_git(&self, heads: &Discovery, to_fetch: &[RefPtr]) -> i32 {
        let options = &self.options;
        let mut args: Vec<Vec<u8>> =
            ["fetch-pack", "--stateless-rpc", "--stdin", "--lock-pack"].map(|arg| arg.as_bytes().to_vec()).to_vec();
        for (set, arg) in [
            (options.followtags, "--include-tag"),
            (options.thin, "--thin"),
            (options.verbosity >= 3, "-v"),
            (options.verbosity >= 3, "-v"),
            (options.check_self_contained_and_connected, "--check-self-contained-and-connected"),
            (options.cloning, "--cloning"),
            (options.update_shallow, "--update-shallow"),
            (!options.progress, "--no-progress"),
        ] {
            args.extend(set.then(|| arg.into()));
        }
        if options.depth != 0 {
            args.push(xstrfmt!("--depth={}", options.depth));
        }
        args.extend(options.deepen_since.iter().map(|since| xstrfmt!("--shallow-since={}", b(since))));
        args.extend(options.deepen_not.iter().map(|not| xstrfmt!("--shallow-exclude={}", b(not))));
        for (set, arg) in [
            (options.deepen_relative && options.depth != 0, "--deepen-relative"),
            (options.from_promisor, "--from-promisor"),
            (options.refetch, "--refetch"),
        ] {
            args.extend(set.then(|| arg.into()));
        }
        args.extend(options.filter.iter().map(|filter| xstrfmt!("--filter={}", b(filter))));
        args.push(self.url.clone());

        let mut preamble = Vec::new();
        for ref_ in to_fetch {
            if ref_.name.is_empty() {
                die!("cannot fetch by sha1 over smart http");
            }
            packet_buf_write(&mut preamble, format_args!("{} {}\n", ref_.old_oid.get(), b(&ref_.name)));
        }
        packet_buf_flush(&mut preamble);
        self.rpc_service("git-upload-pack", true, heads, args, &preamble)
    }

    fn fetch(&mut self, to_fetch: &[RefPtr]) -> i32 {
        let d = self.discover_refs("git-upload-pack", false);
        if d.proto_git { self.fetch_git(&d, to_fetch) } else { self.fetch_dumb(to_fetch) }
    }

    fn parse_fetch(&mut self, buf: &mut Vec<u8>) {
        let mut to_fetch = Vec::new();
        loop {
            let line = c_str(buf);
            let Some(p) = line.strip_prefix(b"fetch ") else {
                die!("http transport does not support {}", b(line));
            };
            let (oid, name) = match parse_oid_hex(p, the_repository().hash_algo()) {
                Some((oid, b"")) => (oid, &b""[..]),
                Some((oid, [b' ', name @ ..])) => (oid, name),
                _ => die!("protocol error: expected sha/ref, got '{}'", b(p)),
            };
            let ref_ = alloc_ref(name);
            ref_.old_oid.set(oid);
            to_fetch.push(ref_);

            if !read_line(buf) {
                return;
            }
            if c_str(buf).is_empty() {
                break;
            }
        }
        if self.fetch(&to_fetch) != 0 {
            exit(128); // error already reported
        }
        printf!("\n");
        flush_stdout();
    }

    fn push_dav(&self, specs: &[Vec<u8>]) -> i32 {
        let mut child = ChildProcess::new();
        child.git_cmd = true;
        child.arg("http-push").arg("--helper-status");
        if self.options.dry_run {
            child.arg("--dry-run");
        }
        if self.options.verbosity > 1 {
            child.arg("--verbose");
        }
        child.arg(&self.url);
        child.args.extend_from_slice(specs);
        if run_command(&mut child) != 0 {
            die!("git-http-push failed");
        }
        0
    }

    fn push_git(&self, heads: &Discovery, specs: &[Vec<u8>]) -> i32 {
        let options = &self.options;
        let mut args: Vec<Vec<u8>> =
            ["send-pack", "--stateless-rpc", "--helper-status"].map(|arg| arg.as_bytes().to_vec()).to_vec();
        for (set, arg) in [
            (options.thin, "--thin"),
            (options.dry_run, "--dry-run"),
            (options.push_cert == PushCert::Always, "--signed=yes"),
            (options.push_cert == PushCert::IfAsked, "--signed=if-asked"),
            (options.atomic, "--atomic"),
            (options.verbosity == 0, "--quiet"),
            (options.verbosity > 1, "--verbose"),
        ] {
            args.extend(set.then(|| arg.into()));
        }
        args.extend(options.push_options.iter().map(|option| xstrfmt!("--push-option={}", b(option))));
        args.push(if options.progress { "--progress" } else { "--no-progress" }.into());
        args.extend_from_slice(&self.cas_options);
        args.push(self.url.clone());
        args.extend(options.force_if_includes.then(|| "--force-if-includes".into()));
        args.push("--stdin".into());

        let mut preamble = Vec::new();
        specs.iter().for_each(|spec| packet_buf_write(&mut preamble, format_args!("{}\n", b(spec))));
        packet_buf_flush(&mut preamble);
        self.rpc_service("git-receive-pack", false, heads, args, &preamble)
    }

    fn push(&mut self, specs: &[Vec<u8>]) -> i32 {
        let heads = self.discover_refs("git-receive-pack", true);
        let ret = if heads.proto_git { self.push_git(&heads, specs) } else { self.push_dav(specs) };
        self.last_discovery = None;
        ret
    }

    fn parse_push(&mut self, buf: &mut Vec<u8>) {
        let mut specs = Vec::new();
        loop {
            let line = c_str(buf);
            let Some(arg) = line.strip_prefix(b"push ") else {
                die!("http transport does not support {}", b(line));
            };
            specs.push(arg.to_vec());
            if !read_line(buf) {
                return;
            }
            if c_str(buf).is_empty() {
                break;
            }
        }
        let ret = self.push(&specs);
        printf!("\n");
        flush_stdout();
        if ret != 0 {
            exit(128); // error already reported
        }
    }

    /// Returns whether a connection has been established, and is over now.
    fn stateless_connect(&mut self, service_name: &[u8]) -> bool {
        // Run the info/refs request and see if the server supports protocol
        // v2.  If and only if the server supports v2 can we successfully
        // establish a stateless connection, otherwise we need to tell the
        // client to fallback to using other transport helper functions to
        // complete their request.
        //
        // The "git-upload-archive" service is a read-only operation. Fallback
        // to use "git-upload-pack" service to discover protocol version.
        let is_archive = service_name == b"git-upload-archive";
        let discover = self.discover_service(if is_archive { b"git-upload-pack" } else { service_name }, false);
        if discover.version != ProtocolVersion::V2 {
            printf!("fallback\n");
            flush_stdout();
            return false;
        }
        // Stateless Connection established
        printf!("\n");
        flush_stdout();

        let mut rpc = RpcState::new(&self.url, service_name, discover.version, 0);
        rpc.gzip_request = true;
        rpc.write_line_lengths = true;
        let rpc = Rc::new(RefCell::new(rpc));

        // Dump the capability listing that we got from the server earlier
        // during the info/refs request. This does not work with the
        // "git-upload-archive" service.
        if !is_archive {
            write_or_die(1, &discover.buf);
        }

        // Until we see EOF keep sending POSTs
        loop {
            let status = rpc.borrow_mut().read_from_out(PACKET_READ_GENTLE_ON_EOF);
            let Some(status) = status else {
                BUG!("The entire rpc->buf should be larger than LARGE_PACKET_MAX");
            };
            if status == PacketReadStatus::Eof
                || !post_rpc(&rpc, self.options.verbosity, 1, true, status == PacketReadStatus::Flush)
            {
                return true;
            }
            // Reset the buffer for next request
            rpc.borrow_mut().buf.clear();
        }
    }
}

fn parse_get(arg: &[u8]) {
    let Some(space) = arg.iter().position(|&c| c == b' ') else {
        die!("protocol error: expected '<url> <path>', missing space");
    };
    let (url, path) = (&arg[..space], &arg[space + 1..]);
    if http_get_file(url, path, &mut HttpGetOptions::default()) != HttpResult::Ok {
        die!("failed to download file at URL '{}'", b(url));
    }
    printf!("\n");
    flush_stdout();
}

/// `strbuf_getline_lf()` for the standard input
fn read_line(buf: &mut Vec<u8>) -> bool {
    buf.clear();
    let found = stdin().read_until(b'\n', buf);
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    found
}

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    let r = the_repository();
    let mut nongit = 0;
    setup_git_directory_gently(r, Some(&mut nongit));
    if argv.len() < 2 {
        error!("remote-curl: usage: git remote-curl <remote> [<url>]");
        return 1;
    }

    // yuck, see 9e89dcb66a (builtin/ls-remote: fall back to SHA1 outside
    // of a repo, 2024-08-02)
    if nongit != 0 {
        r.set_hash_algo(HashAlgo::Sha1);
    }

    // Just report "remote-curl" here (folding all the various aliases
    // ("git-remote-http", "git-remote-https", and etc.) here since they
    // are all just copies of the same actual executable.
    trace2::cmd_name("remote-curl");

    let remote = remote_get(Some(&argv[1]));
    let mut url = Vec::new();
    match (argv.get(2), remote) {
        (Some(arg), _) => end_url_with_slash(&mut url, arg),
        (None, Some(remote)) => end_url_with_slash(&mut url, &remote.url.borrow()[0]),
        // Upstream crashes.
        (None, None) => die!("no URL for remote '{}'", b(&argv[1])),
    }
    let mut state = RemoteCurl {
        url,
        options: Options {
            verbosity: 1,
            depth: 0,
            deepen_since: None,
            deepen_not: Vec::new(),
            push_options: Vec::new(),
            filter: None,
            // SAFETY: takes no pointers.
            progress: unsafe { libc::isatty(2) } != 0,
            check_self_contained_and_connected: false,
            cloning: false,
            update_shallow: false,
            followtags: false,
            dry_run: false,
            thin: true,
            push_cert: PushCert::Never,
            deepen_relative: false,
            from_promisor: false,
            refetch: false,
            atomic: false,
            object_format: false,
            force_if_includes: false,
            hash_algo: None,
        },
        cas_options: Vec::new(),
        last_discovery: None,
    };

    let proxy = remote.map(|remote| (remote.http_proxy.borrow(), remote.http_proxy_authmethod.borrow()));
    let proxy = proxy
        .as_ref()
        .map(|(proxy, method)| RemoteProxy { http_proxy: proxy.as_deref(), http_proxy_authmethod: method.as_deref() });
    http_init(proxy.as_ref(), Some(&state.url), false);

    let mut buf = Vec::new();
    loop {
        if !read_line(&mut buf) {
            if stdin().error() {
                error!("remote-curl: error reading command stream from git");
            }
            return 1;
        }
        if buf.is_empty() {
            break;
        }
        let line = c_str(&buf).to_vec();
        if line.starts_with(b"fetch ") {
            if nongit != 0 {
                setup_git_directory_gently(r, Some(&mut nongit));
                if nongit != 0 {
                    die!("remote-curl: fetch attempted without a local repo");
                }
            }
            state.parse_fetch(&mut buf);
        } else if line == b"list" || line.starts_with(b"list ") {
            let for_push = line[4..].windows(8).any(|w| w == b"for-push");
            let service = if for_push { "git-receive-pack" } else { "git-upload-pack" };
            let heads = state.discover_refs(service, for_push);
            state.output_refs(&heads.refs);
        } else if line.starts_with(b"push ") {
            state.parse_push(&mut buf);
        } else if let Some(arg) = line.strip_prefix(b"option ") {
            let (name, value) = match arg.iter().position(|&c| c == b' ') {
                Some(space) => (&arg[..space], &arg[space + 1..]),
                None => (arg, &b"true"[..]),
            };
            printf!(
                "{}\n",
                match state.set_option(name, value) {
                    SetOption::Ok => "ok",
                    SetOption::Invalid => "error invalid value",
                    SetOption::Unsupported => "unsupported",
                }
            );
            flush_stdout();
        } else if let Some(arg) = line.strip_prefix(b"get ") {
            parse_get(arg);
        } else if line == b"capabilities" {
            printf!("stateless-connect\nfetch\nget\noption\npush\ncheck-connectivity\nobject-format\n\n");
            flush_stdout();
        } else if let Some(arg) = line.strip_prefix(b"stateless-connect ") {
            if state.stateless_connect(arg) {
                break;
            }
        } else {
            error!("remote-curl: unknown command '{}' from git", b(&line));
            return 1;
        }
    }
    http_cleanup();
    0
}
