//! Connections to other repositories, and the part of the protocol that lists
//! what the other side has. Ported from connect.c.

use crate::alias::split_cmdline;
use crate::bundle_uri::{BundleList, bundle_uri_parse_line};
use crate::config::{config_error_nonbool, repo_config};
use crate::cstdlib::{StrCase, c_str, strtol};
use crate::ctype::isspace;
use crate::environment::{LOCAL_REPO_ENV, git_default_config};
use crate::gettext::Translated;
use crate::hash::HashAlgo;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::oid_array::OidArray;
use crate::path::looks_like_command_line_option;
use crate::pkt_line::{
    PacketReadStatus, PacketReader, packet_buf_delim, packet_buf_write, packet_delim, packet_flush, packet_write,
    packet_write_fmt,
};
use crate::promisor_remote::promisor_remote_reply;
use crate::protocol::{
    DEFAULT_GIT_PORT, GIT_PROTOCOL_ENVIRONMENT, ProtocolVersion, determine_protocol_version_client,
    get_protocol_version_config,
};
use crate::quote::sq_quote_buf;
use crate::refs::{REFNAME_ALLOW_ONELEVEL, check_refname_format};
use crate::remote::{Ref, RefList, alloc_ref};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::string_list::StringList;
use crate::trace2;
use crate::transport::{TransportLsRefsOptions, transport_check_allowed};
use crate::url::{UrlScheme, is_url, url_decode, url_get_scheme, url_is_local_not_ssh};
use crate::usage::{b, errno, strerror};
use crate::version::git_user_agent_sanitized;
use crate::wrapper::{close, cstr, getenv};
use std::cell::RefCell;
use std::ffi::CStr;

pub const CONNECT_VERBOSE: u32 = 1 << 0;
pub const CONNECT_DIAG_URL: u32 = 1 << 1;
pub const CONNECT_IPV4: u32 = 1 << 2;
pub const CONNECT_IPV6: u32 = 1 << 3;

/// Which refs `check_ref_type()` and `get_remote_heads()` accept.
pub const REF_NORMAL: u32 = 1 << 0;
pub const REF_BRANCHES: u32 = 1 << 1;
pub const REF_TAGS: u32 = 1 << 2;

/// `enum git_connect_service`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GitConnectService {
    UploadPack,
    ReceivePack,
    UploadArchive,
}

thread_local! {
    static SERVER_CAPABILITIES_V1: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    static SERVER_CAPABILITIES_V2: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

fn check_ref(name: &[u8], flags: u32) -> bool {
    if flags == 0 {
        return true;
    }
    let Some(name) = name.strip_prefix(b"refs/") else { return false };
    // REF_NORMAL means that we don't want the magic fake tag refs
    if flags & REF_NORMAL != 0 && !check_refname_format(name, REFNAME_ALLOW_ONELEVEL) {
        return false;
    }
    // REF_BRANCHES means that we want regular branch heads, REF_TAGS means that
    // we want tags. All type bits clear means that we are ok with anything.
    flags & REF_BRANCHES != 0 && name.starts_with(b"heads/")
        || flags & REF_TAGS != 0 && name.starts_with(b"tags/")
        || flags & !REF_NORMAL == 0
}

pub fn check_ref_type(ref_: &Ref, flags: u32) -> bool {
    check_ref(&ref_.name, flags)
}

fn die_initial_contact(unexpected: bool) -> ! {
    // A hang-up after seeing some response from the other end means that it is
    // unexpected, as we know the other end is willing to talk to us. A hang-up
    // before seeing any response does not necessarily mean an ACL problem,
    // though.
    if unexpected {
        die!("the remote end hung up upon initial contact");
    }
    die!(
        "Could not read from remote repository.\n\n\
         Please make sure you have the correct access rights\n\
         and the repository exists."
    );
}

/// What follows the name of the first matching capability; `accept` decides by
/// that whether it matches.
fn find_capability_v2(c: &str, accept: fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    SERVER_CAPABILITIES_V2.with_borrow(|all| {
        let mut rests = all.iter().filter_map(|capability| capability.strip_prefix(c.as_bytes()));
        rests.find(|rest| accept(rest)).map(<[u8]>::to_vec)
    })
}

fn ends_or_has_value(rest: &[u8]) -> bool {
    matches!(rest.first(), None | Some(b'='))
}

/// Checks if the server supports the capability `c`.
pub fn server_supports_v2(c: &str) -> bool {
    find_capability_v2(c, ends_or_has_value).is_some()
}

pub fn ensure_server_supports_v2(c: &str) {
    if !server_supports_v2(c) {
        die!("server doesn't support '{}'", c);
    }
}

/// The value of the capability `c`, if it has one.
pub fn server_feature_v2(c: &str) -> Option<Vec<u8>> {
    find_capability_v2(c, |rest| rest.starts_with(b"=")).map(|rest| rest[1..].to_vec())
}

pub fn server_supports_feature(c: &str, feature: &str, die_on_error: bool) -> bool {
    let rest = find_capability_v2(c, ends_or_has_value);
    let supported = rest.is_some_and(|rest| parse_feature_request(rest.get(1..).unwrap_or_default(), feature));
    if !supported && die_on_error {
        die!("server doesn't support feature '{}'", feature);
    }
    supported
}

/// The last packet as text, which ends at a NUL.
pub(crate) fn text_line<'a>(reader: &'a PacketReader<'_>) -> &'a [u8] {
    c_str(reader.line().unwrap_or_default())
}

fn process_capabilities_v2(reader: &mut PacketReader<'_>) {
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader).to_vec();
        SERVER_CAPABILITIES_V2.with_borrow_mut(|all| all.push(line));
    }
    if reader.status != PacketReadStatus::Flush {
        die!("expected flush after capabilities");
    }
}

pub fn discover_version(reader: &mut PacketReader<'_>) -> ProtocolVersion {
    // Peek the first line of the server's response to determine the protocol
    // version the server is speaking.
    let version = match reader.peek() {
        PacketReadStatus::Eof => die_initial_contact(false),
        PacketReadStatus::Flush | PacketReadStatus::Delim | PacketReadStatus::ResponseEnd => ProtocolVersion::V0,
        PacketReadStatus::Normal => determine_protocol_version_client(text_line(reader)),
        PacketReadStatus::Error => BUG!("unknown protocol version"),
    };
    match version {
        ProtocolVersion::V2 => process_capabilities_v2(reader),
        // Read the peeked version line
        ProtocolVersion::V1 => {
            reader.read();
        }
        ProtocolVersion::V0 => {}
        ProtocolVersion::Unknown => BUG!("unknown protocol version"),
    }
    trace2::data_intmax("transfer", None, "negotiated-version", version as i64);
    version
}

/// Parses e.g. "HEAD:refs/heads/master"
fn parse_one_symref_info(val: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let colon = val.iter().position(|c| *c == b':')?;
    let (sym, target) = (&val[..colon], &val[colon + 1..]);
    let valid = |name| check_refname_format(name, REFNAME_ALLOW_ONELEVEL);
    (valid(sym) && valid(target)).then(|| (sym.to_vec(), target.to_vec()))
}

fn annotate_refs_with_symref_info(refs: &RefList) {
    let mut offset = 0;
    let mut symrefs = Vec::new();
    while let Some(val) = next_server_feature_value("symref", &mut offset) {
        symrefs.extend(parse_one_symref_info(&val));
    }
    for ref_ in refs {
        if let Some((_, target)) = symrefs.iter().find(|(sym, _)| *sym == ref_.name) {
            *ref_.symref.borrow_mut() = Some(target.clone());
        }
    }
}

fn process_capabilities(reader: &mut PacketReader<'_>) {
    let line = reader.line().unwrap_or_default();
    let name_len = c_str(line).len();
    if name_len == line.len() {
        return;
    }
    let capabilities = c_str(&line[name_len + 1..]).to_vec();
    SERVER_CAPABILITIES_V1.set(Some(capabilities));
    match server_feature_value("object-format") {
        Some(name) => {
            if let Some(algo) = HashAlgo::by_name(&name) {
                reader.hash_algo = algo;
            }
        }
        None => reader.hash_algo = HashAlgo::Sha1,
    }
}

fn is_dummy_ref(reader: &PacketReader<'_>) -> bool {
    parse_oid_hex(text_line(reader), reader.hash_algo)
        .is_some_and(|(oid, rest)| oid.is_null() && rest == b" capabilities^{}")
}

fn check_no_capabilities(reader: &PacketReader<'_>, first: bool) {
    let line = reader.line().unwrap_or_default();
    let len = c_str(line).len();
    if !first && len != line.len() {
        // As in C, what is shown starts at the NUL, so it is always empty.
        warning!("ignoring capabilities after first line '{}'", "");
    }
}

fn process_ref(
    reader: &PacketReader<'_>,
    first: bool,
    list: &mut RefList,
    flags: u32,
    extra_have: Option<&mut OidArray>,
) -> bool {
    let Some((old_oid, rest)) = parse_oid_hex(text_line(reader), reader.hash_algo) else { return false };
    let Some(name) = rest.strip_prefix(b" ") else { return false };
    match extra_have {
        Some(extra_have) if name == b".have" => extra_have.append(old_oid),
        _ if name == b"capabilities^{}" => die!("protocol error: unexpected capabilities^{{}}"),
        _ => {
            if check_ref(name, flags) {
                let ref_ = alloc_ref(name);
                ref_.old_oid.set(old_oid);
                list.push(ref_);
            }
        }
    }
    check_no_capabilities(reader, first);
    true
}

fn process_shallow(reader: &PacketReader<'_>, first: bool, shallow_points: Option<&mut OidArray>) -> bool {
    let Some(arg) = text_line(reader).strip_prefix(b"shallow ") else { return false };
    let Some(old_oid) = get_oid_hex(arg, reader.hash_algo) else {
        die!("protocol error: expected shallow sha-1, got '{}'", b(arg));
    };
    let Some(shallow_points) = shallow_points else { die!("repository on the other end cannot be shallow") };
    shallow_points.append(old_oid);
    check_no_capabilities(reader, first);
    true
}

/// Reads all the refs from the other end.
pub fn get_remote_heads(
    reader: &mut PacketReader<'_>,
    flags: u32,
    mut extra_have: Option<&mut OidArray>,
    mut shallow_points: Option<&mut OidArray>,
) -> RefList {
    let mut list = RefList::new();
    let mut first = true;
    let mut expecting_shallow = false;
    loop {
        match reader.read() {
            PacketReadStatus::Eof => die_initial_contact(true),
            PacketReadStatus::Normal => {}
            PacketReadStatus::Flush => break,
            _ => die!("invalid packet"),
        }
        let is_first = std::mem::take(&mut first);
        if is_first {
            process_capabilities(reader);
            if is_dummy_ref(reader) {
                expecting_shallow = true;
                continue;
            }
        }
        if !expecting_shallow && process_ref(reader, is_first, &mut list, flags, extra_have.as_deref_mut()) {
            continue;
        }
        expecting_shallow = true;
        if !process_shallow(reader, is_first, shallow_points.as_deref_mut()) {
            die!("protocol error: unexpected '{}'", b(text_line(reader)));
        }
    }
    annotate_refs_with_symref_info(&list);
    list
}

/// The target of a symbolic ref in an attribute of a line.
fn symref_target(attribute: &[u8]) -> Option<Option<Vec<u8>>> {
    let target = attribute.strip_prefix(b"symref-target:")?;
    if check_refname_format(target, 0) {
        return Some(Some(target.to_vec()));
    }
    warning!("remote advertised invalid symref-target '{}', ignoring", b(target));
    Some(None)
}

/// Whether the line was valid; adds what it describes to `list`.
///
/// Ref lines have a number of fields which are space deliminated. The first
/// field is the OID of the ref. The second field is the ref name. Subsequent
/// fields (symref-target and peeled) are optional and don't have a particular
/// order.
fn process_ref_v2(
    line: &[u8],
    algo: HashAlgo,
    list: &mut RefList,
    unborn_head_target: Option<&mut Option<Vec<u8>>>,
) -> bool {
    let mut fields = line.split(|c| *c == b' ');
    let (Some(oid), Some(name)) = (fields.next(), fields.next()) else { return false };
    if oid == b"unborn" {
        if let Some(unborn_head_target) = unborn_head_target
            && name == b"HEAD"
            // Look for the symref target (if any). If found, return it to the
            // caller.
            && let Some(Some(target)) = fields.find_map(symref_target)
        {
            *unborn_head_target = Some(target);
        }
        return true;
    }
    let parse_oid = |hex: &[u8]| parse_oid_hex(hex, algo).filter(|(_, rest)| rest.is_empty()).map(|(oid, _)| oid);
    let Some(old_oid) = parse_oid(oid) else { return false };
    if !check_refname_format(name, REFNAME_ALLOW_ONELEVEL) {
        warning!("remote advertised invalid ref name '{}', ignoring", b(name));
        return true;
    }
    let ref_ = alloc_ref(name);
    ref_.old_oid.set(old_oid);
    list.push(ref_.clone());
    for field in fields {
        if let Some(Some(target)) = symref_target(field) {
            *ref_.symref.borrow_mut() = Some(target);
        }
        // As upstream, look for the second prefix after the first one.
        let field = field.strip_prefix(b"symref-target:").unwrap_or(field);
        if let Some(peeled) = field.strip_prefix(b"peeled:") {
            let Some(oid) = parse_oid(peeled) else { return false };
            let peeled = alloc_ref([name, b"^{}"].concat());
            peeled.old_oid.set(oid);
            list.push(peeled);
        }
    }
    true
}

pub fn check_stateless_delimiter(stateless_rpc: bool, reader: &mut PacketReader<'_>, error: Translated) {
    // When not in stateless mode, no delimiter is expected.
    if stateless_rpc && reader.read() != PacketReadStatus::ResponseEnd {
        die!("{}", error);
    }
}

fn send_capabilities(fd_out: i32, reader: &mut PacketReader<'_>) {
    if server_supports_v2("agent") {
        packet_write_fmt(fd_out, format_args!("agent={}", b(git_user_agent_sanitized())));
    }
    if let Some(name) = server_feature_v2("object-format") {
        let Some(algo) = HashAlgo::by_name(&name) else {
            die!("unknown object format '{}' specified by server", b(&name));
        };
        reader.hash_algo = algo;
        packet_write_fmt(fd_out, format_args!("object-format={}", algo.name()));
    } else {
        reader.hash_algo = HashAlgo::Sha1;
    }
    if let Some(reply) = server_feature_v2("promisor-remote").and_then(|info| promisor_remote_reply(&info)) {
        packet_write_fmt(fd_out, format_args!("promisor-remote={}", b(&reply)));
    }
}

/// Used for protocol v2 in order to retrieve the bundle list of a remote.
pub fn get_remote_bundle_uri(
    fd_out: i32,
    reader: &mut PacketReader<'_>,
    bundles: &mut BundleList,
    stateless_rpc: bool,
) -> i32 {
    // Assert bundle-uri support
    ensure_server_supports_v2("bundle-uri");
    // (Re-)send capabilities
    send_capabilities(fd_out, reader);
    // Send command
    packet_write_fmt(fd_out, format_args!("command=bundle-uri\n"));
    packet_delim(fd_out);
    packet_flush(fd_out);

    // Process response from server
    let (mut line_nr, mut err) = (1, 0);
    while reader.read() == PacketReadStatus::Normal {
        let line = text_line(reader);
        line_nr += 1;
        // Do not parse if an error was encountered, but continue draining the
        // response so no stale data is left in the reader for subsequent
        // protocol exchanges.
        if err == 0 && bundle_uri_parse_line(bundles, line) != 0 {
            err = error!("error on bundle-uri response line {}: {}", line_nr, b(line));
        }
    }
    if reader.status != PacketReadStatus::Flush {
        return error!("expected flush after bundle-uri listing");
    }
    // Might die(), but obscure enough that that's OK, e.g. in serve.c we'll call
    // BUG() on its equivalent (the PACKET_READ_RESPONSE_END check).
    check_stateless_delimiter(stateless_rpc, reader, tr!("expected response end packet after ref listing"));
    err
}

/// Used for protocol v2 in order to retrieve refs from a remote.
pub fn get_remote_refs(
    fd_out: i32,
    reader: &mut PacketReader<'_>,
    for_push: bool,
    mut transport_options: Option<&mut TransportLsRefsOptions>,
    server_options: Option<&StringList>,
    stateless_rpc: bool,
) -> RefList {
    let mut list = RefList::new();
    ensure_server_supports_v2("ls-refs");
    packet_write_fmt(fd_out, format_args!("command=ls-refs\n"));

    // Send capabilities
    send_capabilities(fd_out, reader);
    if let Some(server_options) = server_options.filter(|options| !options.is_empty()) {
        ensure_server_supports_v2("server-option");
        for option in server_options.strings() {
            packet_write_fmt(fd_out, format_args!("server-option={}", b(option)));
        }
    }

    packet_delim(fd_out);
    // When pushing we don't want to request the peeled tags
    if !for_push {
        packet_write_fmt(fd_out, format_args!("peel\n"));
    }
    packet_write_fmt(fd_out, format_args!("symrefs\n"));
    if server_supports_feature("ls-refs", "unborn", false) {
        packet_write_fmt(fd_out, format_args!("unborn\n"));
    }
    for prefix in transport_options.iter().flat_map(|options| &options.ref_prefixes) {
        packet_write_fmt(fd_out, format_args!("ref-prefix {}\n", b(prefix)));
    }
    packet_flush(fd_out);

    // Process response from server
    while reader.read() == PacketReadStatus::Normal {
        let unborn = transport_options.as_deref_mut().map(|options| &mut options.unborn_head_target);
        if !process_ref_v2(text_line(reader), reader.hash_algo, &mut list, unborn) {
            die!("invalid ls-refs response: {}", b(text_line(reader)));
        }
    }
    if reader.status != PacketReadStatus::Flush {
        die!("expected flush after ref listing");
    }
    check_stateless_delimiter(stateless_rpc, reader, tr!("expected response end packet after ref listing"));
    list
}

/// Finds `feature` in a list that is separated by blanks, starting at `offset`,
/// which is moved behind it. A feature without a value (e.g., "thin-pack") has an
/// empty one.
pub fn parse_feature_value<'a>(feature_list: &'a [u8], feature: &str, offset: &mut usize) -> Option<&'a [u8]> {
    let feature = feature.as_bytes();
    let mut at = *offset;
    loop {
        let start = at;
        at += feature_list.get(at..)?.windows(feature.len()).position(|w| w == feature)?;
        let rest = &feature_list[at + feature.len()..];
        if at == start || isspace(feature_list[at - 1]) {
            let len = match rest.first() {
                Some(b'=') => rest[1..].iter().take_while(|c| !b" \t\n".contains(c)).count() + 1,
                None => 0,
                Some(c) if isspace(*c) => 0,
                // we matched a substring of another feature; keep looking
                Some(_) => usize::MAX,
            };
            if len != usize::MAX {
                *offset = at + feature.len() + len;
                return Some(&rest[len.min(1)..len]);
            }
        }
        at += 1;
    }
}

/// Whether the server supports a hash algorithm, and whether it names any.
pub fn server_supports_hash(desired: &str) -> (bool, bool) {
    let mut offset = 0;
    let mut hash = next_server_feature_value("object-format", &mut offset);
    let feature_supported = hash.is_some();
    if hash.is_none() {
        hash = Some(HashAlgo::Sha1.name().into());
    }
    while let Some(name) = hash {
        if name == desired.as_bytes() {
            return (true, feature_supported);
        }
        hash = next_server_feature_value("object-format", &mut offset);
    }
    (false, feature_supported)
}

pub fn parse_feature_request(feature_list: &[u8], feature: &str) -> bool {
    parse_feature_value(feature_list, feature, &mut 0).is_some()
}

fn next_server_feature_value(feature: &str, offset: &mut usize) -> Option<Vec<u8>> {
    SERVER_CAPABILITIES_V1.with_borrow(|list| Some(parse_feature_value(list.as_deref()?, feature, offset)?.to_vec()))
}

pub fn server_feature_value(feature: &str) -> Option<Vec<u8>> {
    next_server_feature_value(feature, &mut 0)
}

pub fn server_supports(feature: &str) -> bool {
    server_feature_value(feature).is_some()
}

/// Writes a protocol v2 command request, along with the capability
/// advertisements, into `req_buf`.
pub fn write_command_and_capabilities(req_buf: &mut Vec<u8>, command: &str, server_options: Option<&StringList>) {
    let repo = the_repository();
    let advertise_sid = repo.config_get_bool("transfer.advertisesid").unwrap_or(false);

    ensure_server_supports_v2(command);
    packet_buf_write(req_buf, format_args!("command={}", command));
    if server_supports_v2("agent") {
        packet_buf_write(req_buf, format_args!("agent={}", b(git_user_agent_sanitized())));
    }
    if advertise_sid && server_supports_v2("session-id") {
        packet_buf_write(req_buf, format_args!("session-id={}", b(&trace2::session_id())));
    }
    if let Some(server_options) = server_options.filter(|options| !options.is_empty()) {
        ensure_server_supports_v2("server-option");
        for option in server_options.strings() {
            packet_buf_write(req_buf, format_args!("server-option={}", b(option)));
        }
    }

    let algo = repo.hash_algo();
    if let Some(name) = server_feature_v2("object-format") {
        if HashAlgo::by_name(&name) != Some(algo) {
            die!("mismatched algorithms: client {}; server {}", algo.name(), b(&name));
        }
        packet_buf_write(req_buf, format_args!("object-format={}", algo.name()));
    } else if algo != HashAlgo::Sha1 {
        die!("the server does not support algorithm '{}'", algo.name());
    }
    packet_buf_delim(req_buf);
}

fn url_scheme_name(scheme: UrlScheme) -> &'static str {
    match scheme {
        UrlScheme::Local | UrlScheme::File => "file",
        UrlScheme::Ssh => "ssh",
        UrlScheme::Git => "git",
        UrlScheme::Unknown => "unknown protocol",
    }
}

/// The positions of the brackets around an address, as in `user@[::1]:22`.
fn brackets(host: &[u8]) -> Option<(usize, usize)> {
    let start = host.windows(2).position(|w| w == b"@[").map_or(0, |at| at + 1);
    if host.get(start) != Some(&b'[') {
        return None;
    }
    Some((start, start + 1 + host[start + 1..].iter().position(|c| *c == b']')?))
}

fn is_port(s: &[u8]) -> bool {
    let (port, len) = strtol(s);
    len != 0 && len == s.len() && (0..65536).contains(&port)
}

/// Removes brackets around the address, and splits off the port.
fn get_host_and_port(host: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    let (name, rest) = match brackets(host) {
        // What follows the brackets does not belong to the name.
        Some((start, end)) => (Some([&host[..start], &host[start + 1..end]].concat()), &host[end + 1..]),
        None => (None, host),
    };
    let before_colon = |colon: usize| name.clone().unwrap_or_else(|| host[..colon].to_vec());
    match rest.iter().position(|c| *c == b':') {
        Some(colon) if is_port(&rest[colon + 1..]) => (before_colon(colon), Some(rest[colon + 1..].to_vec())),
        Some(colon) if colon + 1 == rest.len() => (before_colon(colon), None),
        _ => (name.unwrap_or_else(|| host.to_vec()), None),
    }
}

fn enable_keepalive(sockfd: i32) {
    let ka: libc::c_int = 1;
    // SAFETY: passes a valid pointer to an int and its size.
    let ret = unsafe {
        libc::setsockopt(sockfd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, (&raw const ka).cast(), size_of_val(&ka) as _)
    };
    if ret < 0 {
        error_errno!("unable to set SO_KEEPALIVE on socket");
    }
}

fn ai_name(ai: &libc::addrinfo) -> String {
    let mut addr = [0 as libc::c_char; 1025]; // NI_MAXHOST
    // SAFETY: the address comes from getaddrinfo(), and the buffer has the given
    // size; it is NUL-terminated upon success.
    unsafe {
        let len = addr.len() as _;
        let flags = libc::NI_NUMERICHOST;
        if libc::getnameinfo(ai.ai_addr, ai.ai_addrlen, addr.as_mut_ptr(), len, std::ptr::null_mut(), 0, flags) != 0 {
            return "(unknown)".into();
        }
        CStr::from_ptr(addr.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Returns a connected socket() fd, or else dies.
fn git_tcp_connect_sock(host: &[u8], flags: u32) -> i32 {
    let (host, port) = get_host_and_port(host);
    let port = port.unwrap_or_else(|| DEFAULT_GIT_PORT.to_string().into_bytes());
    let verbose = flags & CONNECT_VERBOSE != 0;

    // SAFETY: all-zero is a valid value of this plain C struct.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    if flags & CONNECT_IPV4 != 0 {
        hints.ai_family = libc::AF_INET;
    } else if flags & CONNECT_IPV6 != 0 {
        hints.ai_family = libc::AF_INET6;
    }
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_protocol = libc::IPPROTO_TCP;

    if verbose {
        eprintf!(_("Looking up {} ... "), b(&host));
    }
    let mut first: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: the strings are NUL-terminated and outlive the call.
    let gai = unsafe { libc::getaddrinfo(cstr(&host).as_ptr(), cstr(&port).as_ptr(), &hints, &mut first) };
    if gai != 0 {
        // SAFETY: gai_strerror returns a static string.
        let reason = unsafe { CStr::from_ptr(libc::gai_strerror(gai)) };
        die!("unable to look up {} (port {}) ({})", b(&host), b(&port), reason.to_string_lossy());
    }
    if verbose {
        // TRANSLATORS: this is the end of "Looking up %s ... "
        eprintf!(_("done.\nConnecting to {} (port {}) ... "), b(&host), b(&port));
    }

    let mut error_message = Vec::new();
    let mut sockfd = -1;
    let (mut ai, mut cnt) = (first, 0);
    // SAFETY: walks the list from getaddrinfo(), which is freed afterwards.
    unsafe {
        while let Some(info) = ai.as_ref() {
            sockfd = libc::socket(info.ai_family, info.ai_socktype, info.ai_protocol);
            if sockfd >= 0 && libc::connect(sockfd, info.ai_addr, info.ai_addrlen) >= 0 {
                if verbose {
                    eprintf!("{} ", ai_name(info));
                }
                break;
            }
            let reason = strerror(errno());
            addf!(error_message, "{}[{}: {}]: errno={}\n", b(&host), cnt, ai_name(info), reason);
            if sockfd >= 0 {
                close(sockfd);
            }
            sockfd = -1;
            ai = info.ai_next;
            cnt += 1;
        }
        libc::freeaddrinfo(first);
    }
    if sockfd < 0 {
        die!("unable to connect to {}:\n{}", b(&host), b(&error_message));
    }
    enable_keepalive(sockfd);
    if verbose {
        // TRANSLATORS: this is the end of "Connecting to %s (port %s) ... "
        eprintf!("{}\n", tr!("done."));
    }
    sockfd
}

/// What to wait for at the end of a connection.
pub enum Connection {
    /// The transport protocol does not need a process.
    Socket,
    Process(Box<ChildProcess>),
}

impl Connection {
    /// `git_connection_is_socket()`
    pub fn is_socket(&self) -> bool {
        matches!(self, Connection::Socket)
    }
}

/// `core.gitproxy` and the environment: the command to connect to the host with.
fn git_proxy_command(rhost_name: &[u8]) -> Option<Vec<u8>> {
    let mut command = getenv("GIT_PROXY_COMMAND");
    repo_config(Some(the_repository()), &mut |var, value, kvi| {
        if var != b"core.gitproxy" {
            return git_default_config(var, value, kvi);
        }
        if command.is_some() {
            return 0;
        }
        let Some(value) = value else { return config_error_nonbool(var) };
        // [core]
        // ;# matches www.kernel.org as well
        // gitproxy = netcatter-1 for kernel.org
        // gitproxy = netcatter-2 for sample.xz
        // gitproxy = netcatter-default
        let matched = match value.windows(5).position(|w| w == b" for ") {
            None => Some(value), // matches everybody
            Some(at) => {
                let rest = rhost_name.strip_suffix(&value[at + 5..]);
                rest.filter(|rest| rest.is_empty() || rest.ends_with(b".")).map(|_| &value[..at])
            }
        };
        if let Some(matched) = matched {
            // core.gitproxy = none for kernel.org
            command = Some(if matched == b"none" { Vec::new() } else { matched.to_vec() });
        }
        0
    });
    command.filter(|command| !command.is_empty())
}

fn git_proxy_connect(command: &[u8], host: &[u8]) -> (ChildProcess, [i32; 2]) {
    let (host, port) = get_host_and_port(host);
    let port = port.unwrap_or_else(|| DEFAULT_GIT_PORT.to_string().into_bytes());
    if looks_like_command_line_option(&host) {
        die!("strange hostname '{}' blocked", b(&host));
    }
    if looks_like_command_line_option(&port) {
        die!("strange port '{}' blocked", b(&port));
    }
    let mut proxy = ChildProcess { args: vec![command.to_vec(), host, port], in_: -1, out: -1, ..Default::default() };
    if start_command(&mut proxy) != 0 {
        die!("cannot start proxy {}", b(command));
    }
    // read from proxy stdout, write to proxy stdin
    let fd = [proxy.out, proxy.in_];
    (proxy, fd)
}

/// Splits a port off a name without brackets.
fn get_port(host: &mut Vec<u8>) -> Option<Vec<u8>> {
    let colon = host.iter().position(|c| *c == b':')?;
    if !is_port(&host[colon + 1..]) {
        return None;
    }
    let port = host[colon + 1..].to_vec();
    host.truncate(colon);
    Some(port)
}

/// Extracts protocol and relevant parts from the specified connection URL.
fn parse_connect_url(url_orig: &[u8]) -> (UrlScheme, Vec<u8>, Vec<u8>) {
    let url = if is_url(url_orig) { url_decode(url_orig) } else { url_orig.to_vec() };
    let mut separator = b'/';
    let (scheme, host) = if let Some(at) = url.windows(3).position(|w| w == b"://") {
        let scheme = url_get_scheme(&url[..at]);
        if scheme == UrlScheme::Unknown {
            die!("protocol '{}' is not supported", b(&url[..at]));
        }
        (scheme, &url[at + 3..])
    } else if url_is_local_not_ssh(&url) {
        (UrlScheme::Local, &url[..])
    } else {
        separator = b':';
        (UrlScheme::Ssh, &url[..])
    };

    // Don't do destructive transforms as protocol code does '[]' unwrapping in
    // get_host_and_port()
    let end = brackets(host).map_or(0, |(_, end)| end);
    let path_at = if scheme == UrlScheme::Local {
        Some(end)
    } else {
        host[end..].iter().position(|c| *c == separator).map(|at| end + at)
    };
    let Some(path_at) = path_at.filter(|at| *at < host.len()) else {
        die!("no path specified; see 'git help pull' for valid url syntax");
    };

    // Point path to ~ for URL's like this:
    //    ssh://host.xz/~user/repo
    let mut path = &host[path_at..];
    if separator == b':' {
        path = &path[1..]; // path starts after ':'
    }
    if matches!(scheme, UrlScheme::Git | UrlScheme::Ssh) && path.get(1) == Some(&b'~') {
        path = &path[1..];
    }
    (scheme, host[..path_at].to_vec(), path.to_vec())
}

fn get_ssh_command() -> Option<Vec<u8>> {
    getenv("GIT_SSH_COMMAND").or_else(|| the_repository().config_get_string_tmp("core.sshcommand"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SshVariant {
    Simple,
    Ssh,
    Plink,
    Putty,
    TortoisePlink,
}

/// The configured variant; `None` asks for detection.
fn override_ssh_variant() -> Option<SshVariant> {
    let variant = getenv("GIT_SSH_VARIANT").or_else(|| the_repository().config_get_string_tmp("ssh.variant"))?;
    match variant.as_slice() {
        b"auto" => None,
        b"plink" => Some(SshVariant::Plink),
        b"putty" => Some(SshVariant::Putty),
        b"tortoiseplink" => Some(SshVariant::TortoisePlink),
        b"simple" => Some(SshVariant::Simple),
        _ => Some(SshVariant::Ssh),
    }
}

fn determine_ssh_variant(ssh_command: &[u8], is_cmdline: bool) -> Option<SshVariant> {
    if let Some(variant) = override_ssh_variant() {
        return Some(variant);
    }
    let program = if is_cmdline { split_cmdline(ssh_command).ok()?.into_iter().next()? } else { ssh_command.to_vec() };
    let name = program.rsplit(|c| *c == b'/').find(|name| !name.is_empty()).unwrap_or_default();
    match name {
        v if v.strcaseeq(b"ssh") || v.strcaseeq(b"ssh.exe") => Some(SshVariant::Ssh),
        v if v.strcaseeq(b"plink") || v.strcaseeq(b"plink.exe") => Some(SshVariant::Plink),
        v if v.strcaseeq(b"tortoiseplink") || v.strcaseeq(b"tortoiseplink.exe") => Some(SshVariant::TortoisePlink),
        _ => None,
    }
}

/// Opens a connection using Git's native protocol.
fn git_connect_git(
    hostandport: &[u8],
    path: &[u8],
    prog: &[u8],
    version: ProtocolVersion,
    flags: u32,
) -> (Connection, [i32; 2]) {
    // Set up virtual host information based on where we will connect, unless the
    // user has overridden us in the environment.
    let target_host = getenv("GIT_OVERRIDE_VIRTUAL_HOST").unwrap_or_else(|| hostandport.to_vec());

    transport_check_allowed(b"git");
    if target_host.contains(&b'\n') || path.contains(&b'\n') {
        die!("newline is forbidden in git:// hosts and repo paths");
    }

    // These underlying connection commands die() if they cannot connect.
    let (conn, fd) = if let Some(command) = git_proxy_command(hostandport) {
        let (mut proxy, fd) = git_proxy_connect(&command, hostandport);
        proxy.trace2_child_class = Some("transport/git");
        (Connection::Process(Box::new(proxy)), fd)
    } else {
        let sockfd = git_tcp_connect_sock(hostandport, flags);
        // SAFETY: duplicates a descriptor that we own.
        (Connection::Socket, [sockfd, unsafe { libc::dup(sockfd) }])
    };
    // Separate original protocol components prog and path from extended host
    // header with a NUL byte.
    //
    // Note: Do not add any other headers here! Doing so will cause older
    // git-daemon servers to crash.
    let mut request = [prog, b" ", path, b"\0host=", &target_host, b"\0"].concat();
    // If using a new version put that stuff here after a second null byte
    if version > ProtocolVersion::V0 {
        addf!(request, "\0version={}\0", version as i32);
    }
    packet_write(fd[1], &request);
    (conn, fd)
}

/// Appends the appropriate environment variables and options for running ssh in
/// Git's SSH-tunneled transport.
fn push_ssh_options(
    child: &mut ChildProcess,
    variant: SshVariant,
    port: Option<&[u8]>,
    version: ProtocolVersion,
    flags: u32,
) {
    let args = &mut child.args;
    if variant == SshVariant::Ssh && version > ProtocolVersion::V0 {
        args.push(b"-o".to_vec());
        args.push(xstrfmt!("SendEnv={}", GIT_PROTOCOL_ENVIRONMENT));
        child.env.push(xstrfmt!("{}=version={}", GIT_PROTOCOL_ENVIRONMENT, version as i32));
    }
    let simple = variant == SshVariant::Simple;
    if flags & CONNECT_IPV4 != 0 {
        if simple {
            die!("ssh variant 'simple' does not support -4");
        }
        args.push(b"-4".to_vec());
    } else if flags & CONNECT_IPV6 != 0 {
        if simple {
            die!("ssh variant 'simple' does not support -6");
        }
        args.push(b"-6".to_vec());
    }
    if variant == SshVariant::TortoisePlink {
        args.push(b"-batch".to_vec());
    }
    if let Some(port) = port {
        if simple {
            die!("ssh variant 'simple' does not support setting port");
        }
        args.push(if variant == SshVariant::Ssh { b"-p".to_vec() } else { b"-P".to_vec() });
        args.push(port.to_vec());
    }
}

/// Prepares a child process for use by Git's SSH-tunneled transport.
fn fill_ssh_args(conn: &mut ChildProcess, ssh_host: &[u8], port: Option<&[u8]>, version: ProtocolVersion, flags: u32) {
    if looks_like_command_line_option(ssh_host) {
        die!("strange hostname '{}' blocked", b(ssh_host));
    }
    let (ssh, variant) = if let Some(ssh) = get_ssh_command() {
        let variant = determine_ssh_variant(&ssh, true);
        (ssh, variant)
    } else {
        // GIT_SSH is the no-shell version of GIT_SSH_COMMAND (and must remain so
        // for historical compatibility).
        conn.use_shell = false;
        let ssh = getenv("GIT_SSH").unwrap_or_else(|| b"ssh".to_vec());
        let variant = determine_ssh_variant(&ssh, false);
        (ssh, variant)
    };
    let variant = variant.unwrap_or_else(|| {
        let mut detect = ChildProcess {
            args: vec![ssh.clone(), b"-G".to_vec()],
            use_shell: conn.use_shell,
            no_stdin: true,
            no_stdout: true,
            no_stderr: true,
            ..Default::default()
        };
        push_ssh_options(&mut detect, SshVariant::Ssh, port, version, flags);
        detect.args.push(ssh_host.to_vec());
        if run_command(&mut detect) != 0 { SshVariant::Simple } else { SshVariant::Ssh }
    });

    conn.args.push(ssh);
    push_ssh_options(conn, variant, port, version, flags);
    conn.args.push(ssh_host.to_vec());
}

/// Connects to the service of a repository. Once done, finish the connection
/// with `finish_connect()`. Also returns the descriptors to read from and to
/// write to.
///
/// If it returns, the connect is successful; it just dies on errors. With
/// `CONNECT_DIAG_URL` it only shows how it understands the URL.
pub fn git_connect(url: &[u8], service: GitConnectService, prog: &[u8], flags: u32) -> Option<(Connection, [i32; 2])> {
    let mut version = get_protocol_version_config();
    // NEEDSWORK: If we are trying to use protocol v2 and we are planning to
    // perform any operation that doesn't involve upload-pack (i.e., a fetch,
    // ls-remote, etc), then fallback to v0 since we don't know how to do anything
    // else (like push or remote archive) via v2.
    if version == ProtocolVersion::V2 && service != GitConnectService::UploadPack {
        version = ProtocolVersion::V0;
    }

    // Without this we cannot rely on waitpid() to tell what happened to our
    // children.
    // SAFETY: restores the default disposition.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };

    let diag = flags & CONNECT_DIAG_URL != 0;
    let (scheme, hostandport, path) = parse_connect_url(url);
    let show_url = || printf!("Diag: url={}\nDiag: protocol={}\n", b(url), url_scheme_name(scheme));
    if diag && scheme != UrlScheme::Ssh {
        show_url();
        printf!("Diag: hostandport={}\nDiag: path={}\n", b(&hostandport), b(&path));
        return None;
    }
    if scheme == UrlScheme::Git {
        return Some(git_connect_git(&hostandport, &path, prog, version, flags));
    }

    if looks_like_command_line_option(&path) {
        die!("strange pathname '{}' blocked", b(&path));
    }
    let mut cmd = [prog, b" "].concat();
    sq_quote_buf(&mut cmd, &path);

    let mut conn = ChildProcess {
        // remove repo-local variables from the environment
        env: LOCAL_REPO_ENV.iter().map(|var| var.as_bytes().to_vec()).collect(),
        use_shell: true,
        in_: -1,
        out: -1,
        ..Default::default()
    };
    if scheme == UrlScheme::Ssh {
        transport_check_allowed(b"ssh");
        let (mut ssh_host, port) = get_host_and_port(&hostandport);
        let port = port.or_else(|| get_port(&mut ssh_host));
        if diag {
            show_url();
            let port = port.as_deref().unwrap_or(b"NONE");
            printf!("Diag: userandhost={}\nDiag: port={}\nDiag: path={}\n", b(&ssh_host), b(port), b(&path));
            return None;
        }
        conn.trace2_child_class = Some("transport/ssh");
        fill_ssh_args(&mut conn, &ssh_host, port.as_deref(), version, flags);
    } else {
        transport_check_allowed(b"file");
        conn.trace2_child_class = Some("transport/file");
        if version > ProtocolVersion::V0 {
            conn.env.push(xstrfmt!("{}=version={}", GIT_PROTOCOL_ENVIRONMENT, version as i32));
        }
    }
    conn.args.push(cmd);
    if start_command(&mut conn) != 0 {
        die!("unable to fork");
    }
    // read from child's stdout, write to child's stdin
    let fd = [conn.out, conn.in_];
    Some((Connection::Process(Box::new(conn)), fd))
}

/// Returns the exit code of the process, if there was one.
pub fn finish_connect(conn: Option<Connection>) -> i32 {
    match conn {
        Some(Connection::Process(mut conn)) => finish_command(&mut conn),
        Some(Connection::Socket) | None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_lists() {
        let list = b"multi_ack thin-pack agent=git/1 symref=HEAD:refs/heads/a multi_ack_detailed symref=A:b x=";
        let value = |feature: &str| parse_feature_value(list, feature, &mut 0).map(<[u8]>::to_vec);
        assert_eq!(value("thin-pack").as_deref(), Some(&b""[..]));
        assert_eq!(value("agent").as_deref(), Some(&b"git/1"[..]));
        assert_eq!(value("x").as_deref(), Some(&b""[..]));
        assert_eq!(value("multi_ack_detailed").as_deref(), Some(&b""[..]));
        assert_eq!(value("ack"), None);
        assert_eq!(value("thin"), None);
        let mut offset = 0;
        assert_eq!(parse_feature_value(list, "symref", &mut offset), Some(&b"HEAD:refs/heads/a"[..]));
        assert_eq!(parse_feature_value(list, "symref", &mut offset), Some(&b"A:b"[..]));
        assert_eq!(parse_feature_value(list, "symref", &mut offset), None);
    }

    #[test]
    fn hosts_and_ports() {
        let split = |host: &str| {
            let (host, port) = get_host_and_port(host.as_bytes());
            (String::from_utf8(host).unwrap(), port.map(|port| String::from_utf8(port).unwrap()))
        };
        let expect = |host: &str, port: Option<&str>| (host.to_string(), port.map(str::to_string));
        assert_eq!(split("host"), expect("host", None));
        assert_eq!(split("host:22"), expect("host", Some("22")));
        assert_eq!(split("host:"), expect("host", None));
        assert_eq!(split("host:x"), expect("host:x", None));
        assert_eq!(split("host:65536"), expect("host:65536", None));
        assert_eq!(split("user@[::1]:22"), expect("user@::1", Some("22")));
        assert_eq!(split("[::1]"), expect("::1", None));
        assert_eq!(split("[::1]:x"), expect("::1", None));
        assert_eq!(split("::1"), expect("::1", None));
    }

    #[test]
    fn refs_of_protocol_v2() {
        let mut list = RefList::new();
        let mut unborn = None;
        let mut process = |line: String| process_ref_v2(line.as_bytes(), HashAlgo::Sha1, &mut list, Some(&mut unborn));
        let (one, two) = ("1".repeat(40), "2".repeat(40));
        assert!(process(format!("{one} HEAD symref-target:refs/heads/main")));
        assert!(process(format!("{one} refs/tags/v1 peeled:{two}")));
        assert!(process(format!("{one} refs/tags/v2 symref-target:peeled:{two}")));
        assert!(process(format!("{one} a..b")));
        assert!(process("unborn HEAD symref-target:refs/heads/x".into()));
        assert!(!process(one.clone()));
        assert!(!process(format!("{one}1 refs/heads/a")));
        assert!(!process(format!("{one} refs/heads/a peeled:x")));
        assert_eq!(unborn.as_deref(), Some(&b"refs/heads/x"[..]));
        let names: Vec<_> = list.iter().map(|r| String::from_utf8_lossy(&r.name).into_owned()).collect();
        assert_eq!(
            names,
            ["HEAD", "refs/tags/v1", "refs/tags/v1^{}", "refs/tags/v2", "refs/tags/v2^{}", "refs/heads/a"]
        );
        assert_eq!(list[0].symref.borrow().as_deref(), Some(&b"refs/heads/main"[..]));
    }
}
