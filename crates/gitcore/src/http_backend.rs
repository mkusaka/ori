//! `git http-backend`, the CGI program that serves repositories over HTTP.
//! Ported from http-backend.c.

use crate::credential::now;
use crate::date::{DateMode, DateModeType, show_date};
use crate::environment::{get_git_namespace, strip_namespace};
use crate::exec_cmd::setup_path;
use crate::git_zlib::{GitZstream, Z_NO_FLUSH, Z_OK, Z_STREAM_END};
use crate::object::ObjectType;
use crate::packfile::repo_packs;
use crate::parse::{git_env_ulong, git_parse_ssize_t};
use crate::path::{daemon_path_is_unaliased, repo_git_path};
use crate::pkt_line::{packet_flush, packet_write_fmt};
use crate::protocol::{ProtocolVersion, determine_protocol_version_server};
use crate::refs::{REF_ISSYMREF, RESOLVE_REF_READING, RefsForEachRefOptions, get_main_ref_store};
use crate::regex::Regex;
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::setup::enter_repo;
use crate::stdio;
use crate::tag::deref_tag;
use crate::url::{end_url_with_slash, url_decode_parameter_name, url_decode_parameter_value};
use crate::usage::{b, die_message_builtin, errno, set_die_is_recursing_routine, set_die_routine, strerror};
use crate::wrapper::*;
use crate::write_or_die::write_or_die;
use std::sync::atomic::{AtomicUsize, Ordering};

const CONTENT_TYPE: &str = "Content-Type";
const CONTENT_LENGTH: &str = "Content-Length";
const LAST_MODIFIED: &str = "Last-Modified";

#[derive(Clone, Copy)]
struct RpcService {
    name: &'static str,
    config_name: &'static str,
    buffer_input: bool,
    /// Unset: only for authenticated users.
    enabled: Option<bool>,
}

struct Config {
    getanyfile: bool,
    max_request_buffer: usize,
    rpc_service: [RpcService; 3],
}

/// The value of a parameter in the query; the last one counts.
fn get_parameter(name: &[u8]) -> Option<Vec<u8>> {
    let query = getenv("QUERY_STRING")?;
    let mut query = &query[..];
    let mut found = None;
    while !query.is_empty() {
        let this = url_decode_parameter_name(&mut query);
        let value = url_decode_parameter_value(&mut query);
        if this == name {
            found = Some(value);
        }
    }
    found
}

fn http_status(hdr: &mut Vec<u8>, code: u32, msg: &str) {
    addf!(*hdr, "Status: {code} {msg}\r\n");
}

fn hdr_str(hdr: &mut Vec<u8>, name: &str, value: impl AsRef<[u8]>) {
    addf!(*hdr, "{name}: {}\r\n", b(&value));
}

fn hdr_date(hdr: &mut Vec<u8>, name: &str, when: u64) {
    hdr_str(hdr, name, show_date(when, 0, &DateMode::from(DateModeType::Rfc2822)));
}

fn hdr_nocache(hdr: &mut Vec<u8>) {
    hdr_str(hdr, "Expires", "Fri, 01 Jan 1980 00:00:00 GMT");
    hdr_str(hdr, "Pragma", "no-cache");
    hdr_str(hdr, "Cache-Control", "no-cache, max-age=0, must-revalidate");
}

fn hdr_cache_forever(hdr: &mut Vec<u8>) {
    let now = now();
    hdr_date(hdr, "Date", now);
    hdr_date(hdr, "Expires", now + 31536000);
    hdr_str(hdr, "Cache-Control", "public, max-age=31536000");
}

fn end_headers(hdr: &mut Vec<u8>) {
    hdr.extend_from_slice(b"\r\n");
    write_or_die(1, hdr);
    hdr.clear();
}

/// Answers with an error, which is described on stderr.
fn refuse(hdr: &mut Vec<u8>, code: u32, msg: &str, err: &[u8]) -> ! {
    http_status(hdr, code, msg);
    hdr_nocache(hdr);
    end_headers(hdr);
    eprintf!("{}\n", b(err));
    stdio::exit(0)
}

fn not_found(hdr: &mut Vec<u8>, err: &[u8]) -> ! {
    refuse(hdr, 404, "Not Found", err)
}

fn forbidden(hdr: &mut Vec<u8>, err: &[u8]) -> ! {
    refuse(hdr, 403, "Forbidden", err)
}

fn select_getanyfile(cfg: &Config, hdr: &mut Vec<u8>) {
    if !cfg.getanyfile {
        forbidden(hdr, b"Unsupported service: getanyfile");
    }
}

fn send_strbuf(hdr: &mut Vec<u8>, type_: &str, buf: &[u8]) {
    hdr_str(hdr, CONTENT_LENGTH, buf.len().to_string());
    hdr_str(hdr, CONTENT_TYPE, type_);
    end_headers(hdr);
    write_or_die(1, buf);
}

fn send_local_file(hdr: &mut Vec<u8>, the_type: &str, name: &[u8]) {
    let p = repo_git_path(the_repository(), name);
    let fd = open(&p, libc::O_RDONLY, 0);
    if fd < 0 {
        not_found(hdr, &xstrfmt!("Cannot open '{}': {}", b(&p), strerror(errno())));
    }
    let Some(sb) = fstat(fd) else { die_errno!("Cannot stat '{}'", b(&p)) };
    hdr_str(hdr, CONTENT_LENGTH, sb.st_size.to_string());
    hdr_str(hdr, CONTENT_TYPE, the_type);
    hdr_date(hdr, LAST_MODIFIED, sb.st_mtime as u64);
    end_headers(hdr);
    let mut buf = [0; 8192];
    loop {
        match xread(fd, &mut buf) {
            0 => break,
            n if n < 0 => die_errno!("Cannot read '{}'", b(&p)),
            n => write_or_die(1, &buf[..n as usize]),
        }
    }
    close(fd);
}

fn get_text_file(cfg: &mut Config, hdr: &mut Vec<u8>, name: &[u8]) {
    select_getanyfile(cfg, hdr);
    hdr_nocache(hdr);
    send_local_file(hdr, "text/plain", name);
}

fn get_loose_object(cfg: &mut Config, hdr: &mut Vec<u8>, name: &[u8]) {
    select_getanyfile(cfg, hdr);
    hdr_cache_forever(hdr);
    send_local_file(hdr, "application/x-git-loose-object", name);
}

fn get_pack_file(cfg: &mut Config, hdr: &mut Vec<u8>, name: &[u8]) {
    select_getanyfile(cfg, hdr);
    hdr_cache_forever(hdr);
    send_local_file(hdr, "application/x-git-packed-objects", name);
}

fn get_idx_file(cfg: &mut Config, hdr: &mut Vec<u8>, name: &[u8]) {
    select_getanyfile(cfg, hdr);
    hdr_cache_forever(hdr);
    send_local_file(hdr, "application/x-git-packed-objects-toc", name);
}

fn http_config() -> Config {
    let service = |name, config_name, buffer_input, enabled| RpcService { name, config_name, buffer_input, enabled };
    let mut cfg = Config {
        getanyfile: true,
        max_request_buffer: 10 * 1024 * 1024,
        rpc_service: [
            service("upload-pack", "uploadpack", true, Some(true)),
            service("receive-pack", "receivepack", false, None),
            service("upload-archive", "uploadarchive", false, None),
        ],
    };
    let r = the_repository();
    if let Some(value) = r.config_get_bool("http.getanyfile") {
        cfg.getanyfile = value;
    }
    if let Some(value) = r.config_get_ulong("http.maxrequestbuffer") {
        cfg.max_request_buffer = value as usize;
    }
    for svc in &mut cfg.rpc_service {
        if let Some(value) = r.config_get_bool(&format!("http.{}", svc.config_name)) {
            svc.enabled = Some(value);
        }
    }
    cfg
}

fn select_service(cfg: &mut Config, hdr: &mut Vec<u8>, name: &[u8]) -> RpcService {
    let svc_name = name.strip_prefix(b"git-");
    let Some(svc) = cfg.rpc_service.iter().find(|s| Some(s.name.as_bytes()) == svc_name) else {
        forbidden(hdr, &xstrfmt!("Unsupported service: '{}'", b(name)));
    };
    if !svc.enabled.unwrap_or_else(|| getenv("REMOTE_USER").is_some_and(|user| !user.is_empty())) {
        forbidden(hdr, &xstrfmt!("Service not enabled: '{}'", svc.name));
    }
    *svc
}

fn write_to_child(out: i32, buf: &[u8], prog_name: &str) {
    if !write_in_full(out, buf) {
        die!("unable to write to '{prog_name}'");
    }
}

/// Reads all, except that if we hit `max_request_buffer` we die (we'd rather
/// reject a maliciously large request than chew up infinite memory).
fn read_request_eof(cfg: &Config, fd: i32) -> Option<Vec<u8>> {
    let mut len = 0;
    let mut buf = vec![0; 8192];
    let max_request_buffer = cfg.max_request_buffer.max(buf.len());
    loop {
        let cnt = read_in_full(fd, &mut buf[len..]);
        if cnt < 0 {
            return None;
        }
        // partial read from read_in_full means we hit EOF
        len += cnt as usize;
        if len < buf.len() {
            buf.truncate(len);
            return Some(buf);
        }
        // otherwise, grow and try again (if we can)
        if buf.len() == max_request_buffer {
            die!(
                "request was larger than our maximum size ({max_request_buffer}); \
                 try setting GIT_HTTP_MAX_REQUEST_BUFFER"
            );
        }
        buf.resize(((buf.len() + 16) * 3 / 2).min(max_request_buffer), 0);
    }
}

fn read_request_fixed_len(cfg: &Config, fd: i32, req_len: usize) -> Option<Vec<u8>> {
    if cfg.max_request_buffer < req_len {
        die!(
            "request was larger than our maximum size ({}): {req_len}; try setting GIT_HTTP_MAX_REQUEST_BUFFER",
            cfg.max_request_buffer
        );
    }
    let mut buf = vec![0; req_len];
    let cnt = usize::try_from(read_in_full(fd, &mut buf)).ok()?;
    buf.truncate(cnt);
    Some(buf)
}

/// Negative values count as unknown.
fn get_content_length() -> Option<usize> {
    let str = getenv("CONTENT_LENGTH").filter(|str| !str.is_empty())?;
    match git_parse_ssize_t(&str) {
        Some(val) => usize::try_from(val).ok(),
        None => die!("failed to parse CONTENT_LENGTH: {}", b(&str)),
    }
}

fn read_request(cfg: &Config, fd: i32, req_len: Option<usize>) -> Option<Vec<u8>> {
    match req_len {
        None => read_request_eof(cfg, fd),
        Some(req_len) => read_request_fixed_len(cfg, fd, req_len),
    }
}

fn inflate_request(cfg: &Config, prog_name: &str, out: i32, buffer_input: bool, req_len: Option<usize>) {
    let mut stream = GitZstream::inflate_init_gzip_only();
    let mut out_buf = [0; 8192];
    let mut in_buf = vec![0; 8192];
    let mut req_remaining_len = req_len;
    // If the input is buffered, there is nothing left to read afterwards.
    let mut full_request = None;
    'done: loop {
        let input: &[u8] = if buffer_input {
            if full_request.is_some() {
                &[]
            } else {
                full_request.insert(read_request(cfg, 0, req_len).unwrap_or_default())
            }
        } else {
            let buffer_len = req_remaining_len.map_or(in_buf.len(), |len| len.min(in_buf.len()));
            let n = xread(0, &mut in_buf[..buffer_len]).max(0) as usize;
            req_remaining_len = req_remaining_len.map(|len| len - n);
            &in_buf[..n]
        };
        if input.is_empty() {
            die!("request ended in the middle of the gzip stream");
        }
        let mut pos = 0;
        while pos < input.len() {
            let io = stream.inflate(&input[pos..], &mut out_buf, Z_NO_FLUSH);
            if io.status != Z_OK && io.status != Z_STREAM_END {
                die!("zlib error inflating request, result {}", io.status);
            }
            pos += io.consumed;
            write_to_child(out, &out_buf[..io.produced], prog_name);
            if io.status == Z_STREAM_END {
                break 'done;
            }
        }
    }
    stream.inflate_end();
    close(out);
}

fn copy_request(cfg: &Config, prog_name: &str, out: i32, req_len: Option<usize>) {
    let Some(buf) = read_request(cfg, 0, req_len) else { die_errno!("error reading request body") };
    write_to_child(out, &buf, prog_name);
    close(out);
}

fn pipe_fixed_length(prog_name: &str, out: i32, req_len: usize) {
    let mut buf = [0; 8192];
    let mut remaining_len = req_len;
    while remaining_len > 0 {
        let chunk_length = remaining_len.min(buf.len());
        let n = xread(0, &mut buf[..chunk_length]);
        if n < 0 {
            die_errno!("Reading request failed");
        }
        // The service handles a premature end.
        if n == 0 {
            break;
        }
        write_to_child(out, &buf[..n as usize], prog_name);
        remaining_len -= n as usize;
    }
    close(out);
}

fn run_service(cfg: &Config, argv: &[&str], buffer_input: bool) {
    let gzipped_request = matches!(getenv("HTTP_CONTENT_ENCODING").as_deref(), Some(b"gzip" | b"x-gzip"));
    let var = |name, default: &str| getenv(name).filter(|v| !v.is_empty()).unwrap_or_else(|| default.into());
    let user = var("REMOTE_USER", "anonymous");
    let host = var("REMOTE_ADDR", "(none)");
    let req_len = get_content_length();

    let mut cld = ChildProcess::new();
    if getenv("GIT_COMMITTER_NAME").is_none() {
        cld.env(xstrfmt!("GIT_COMMITTER_NAME={}", b(&user)));
    }
    if getenv("GIT_COMMITTER_EMAIL").is_none() {
        cld.env(xstrfmt!("GIT_COMMITTER_EMAIL={}@http.{}", b(&user), b(&host)));
    }
    cld.args(argv);
    if buffer_input || gzipped_request || req_len.is_some() {
        cld.in_ = -1;
    }
    cld.git_cmd = true;
    cld.clean_on_exit = true;
    cld.wait_after_clean = true;
    if start_command(&mut cld) != 0 {
        stdio::exit(1);
    }

    close(1);
    match req_len {
        _ if gzipped_request => inflate_request(cfg, argv[0], cld.in_, buffer_input, req_len),
        _ if buffer_input => copy_request(cfg, argv[0], cld.in_, req_len),
        Some(req_len) => pipe_fixed_length(argv[0], cld.in_, req_len),
        None => _ = close(0),
    }
    if finish_command(&mut cld) != 0 {
        stdio::exit(1);
    }
}

/// `strip_namespace()` of a name from the namespace.
fn name_nons(name: &[u8]) -> &[u8] {
    strip_namespace(name).unwrap_or(b"(null)")
}

fn get_info_refs(cfg: &mut Config, hdr: &mut Vec<u8>, _arg: &[u8]) {
    let r = the_repository();
    hdr_nocache(hdr);
    if let Some(service_name) = get_parameter(b"service") {
        let svc = select_service(cfg, hdr, &service_name);
        hdr_str(hdr, CONTENT_TYPE, format!("application/x-git-{}-advertisement", svc.name));
        end_headers(hdr);
        if determine_protocol_version_server() != ProtocolVersion::V2 {
            packet_write_fmt(1, format_args!("# service=git-{}\n", svc.name));
            packet_flush(1);
        }
        run_service(cfg, &[svc.name, "--http-backend-info-refs", "."], false);
        return;
    }
    select_getanyfile(cfg, hdr);
    let mut buf = Vec::new();
    let opts = RefsForEachRefOptions { namespace: Some(get_git_namespace()), ..Default::default() };
    get_main_ref_store(r).for_each_ref_ext(&opts, &mut |ref_| {
        let name_nons = name_nons(ref_.name);
        let Some(o) = r.parse_object(&ref_.oid) else { return 0 };
        addf!(buf, "{}\t{}\n", ref_.oid, b(name_nons));
        if o.type_() == ObjectType::Tag {
            let Some(o) = deref_tag(r, Some(o), Some(ref_.name)) else { return 0 };
            addf!(buf, "{}\t{}^{{}}\n", o.oid, b(name_nons));
        }
        0
    });
    send_strbuf(hdr, "text/plain", &buf);
}

fn get_head(cfg: &mut Config, hdr: &mut Vec<u8>, _arg: &[u8]) {
    select_getanyfile(cfg, hdr);
    let refs = get_main_ref_store(the_repository());
    let mut buf = Vec::new();
    refs.head_ref_namespaced(&mut |ref_| {
        if ref_.flags & REF_ISSYMREF == 0 {
            addf!(buf, "{}\n", ref_.oid);
        } else if let Ok(target) = refs.resolve_ref_unsafe(ref_.name, RESOLVE_REF_READING) {
            addf!(buf, "ref: {}\n", b(name_nons(&target.name)));
        }
        0
    });
    send_strbuf(hdr, "text/plain", &buf);
}

fn get_info_packs(cfg: &mut Config, hdr: &mut Vec<u8>, _arg: &[u8]) {
    let r = the_repository();
    select_getanyfile(cfg, hdr);
    let mut buf = Vec::new();
    for p in repo_packs(r) {
        if p.pack_local.get() {
            let name = p.pack_name.rsplit(|&c| c == b'/').next().unwrap_or_default();
            addf!(buf, "P {}\n", b(name));
        }
    }
    buf.push(b'\n');
    hdr_nocache(hdr);
    send_strbuf(hdr, "text/plain; charset=utf-8", &buf);
}

fn check_content_type(hdr: &mut Vec<u8>, accepted_type: &str) {
    let actual_type = getenv("CONTENT_TYPE").unwrap_or_default();
    if actual_type != accepted_type.as_bytes() {
        http_status(hdr, 415, "Unsupported Media Type");
        hdr_nocache(hdr);
        end_headers(hdr);
        let msg = xstrfmt!(
            "Expected POST with Content-Type '{accepted_type}', but received '{}' instead.\n",
            b(&actual_type)
        );
        if msg.len() >= 1024 {
            die!(raw "protocol error: impossibly long line");
        }
        write_or_die(1, &msg);
        stdio::exit(0);
    }
}

fn service_rpc(cfg: &mut Config, hdr: &mut Vec<u8>, service_name: &[u8]) {
    let svc = select_service(cfg, hdr, service_name);
    let mut argv = vec![svc.name];
    if service_name != b"git-upload-archive" {
        argv.push("--stateless-rpc");
    }
    argv.push(".");

    check_content_type(hdr, &format!("application/x-git-{}-request", svc.name));
    hdr_nocache(hdr);
    hdr_str(hdr, CONTENT_TYPE, format!("application/x-git-{}-result", svc.name));
    end_headers(hdr);
    run_service(cfg, &argv, svc.buffer_input);
}

static DEAD: AtomicUsize = AtomicUsize::new(0);

fn die_webcgi(err: &[u8]) -> ! {
    if DEAD.load(Ordering::Relaxed) <= 1 {
        die_message_builtin(err);
        let mut hdr = Vec::new();
        http_status(&mut hdr, 500, "Internal Server Error");
        hdr_nocache(&mut hdr);
        end_headers(&mut hdr);
    }
    stdio::exit(0) // we successfully reported a failure ;-)
}

fn die_webcgi_recursing() -> bool {
    DEAD.fetch_add(1, Ordering::Relaxed) > 1
}

fn getdir() -> Vec<u8> {
    let var = |name| getenv(name).filter(|v| !v.is_empty());
    if let Some(root) = var("GIT_PROJECT_ROOT") {
        let Some(pathinfo) = var("PATH_INFO") else { die!("GIT_PROJECT_ROOT is set but PATH_INFO is not") };
        if !daemon_path_is_unaliased(&pathinfo) {
            die!("'{}': aliased", b(&pathinfo));
        }
        let mut buf = Vec::new();
        end_url_with_slash(&mut buf, &root);
        buf.extend_from_slice(pathinfo.strip_prefix(b"/").unwrap_or(&pathinfo));
        return buf;
    }
    var("PATH_TRANSLATED").unwrap_or_else(|| die!("No GIT_PROJECT_ROOT or PATH_TRANSLATED from server"))
}

struct ServiceCmd {
    method: &'static str,
    pattern: &'static str,
    imp: fn(&mut Config, &mut Vec<u8>, &[u8]),
}

const fn service(method: &'static str, pattern: &'static str, imp: fn(&mut Config, &mut Vec<u8>, &[u8])) -> ServiceCmd {
    ServiceCmd { method, pattern, imp }
}

const SERVICES: [ServiceCmd; 14] = [
    service("GET", "/HEAD$", get_head),
    service("GET", "/info/refs$", get_info_refs),
    service("GET", "/objects/info/alternates$", get_text_file),
    service("GET", "/objects/info/http-alternates$", get_text_file),
    service("GET", "/objects/info/packs$", get_info_packs),
    service("GET", "/objects/[0-9a-f]{2}/[0-9a-f]{38}$", get_loose_object),
    service("GET", "/objects/[0-9a-f]{2}/[0-9a-f]{62}$", get_loose_object),
    service("GET", "/objects/pack/pack-[0-9a-f]{40}\\.pack$", get_pack_file),
    service("GET", "/objects/pack/pack-[0-9a-f]{64}\\.pack$", get_pack_file),
    service("GET", "/objects/pack/pack-[0-9a-f]{40}\\.idx$", get_idx_file),
    service("GET", "/objects/pack/pack-[0-9a-f]{64}\\.idx$", get_idx_file),
    service("POST", "/git-upload-pack$", service_rpc),
    service("POST", "/git-upload-archive$", service_rpc),
    service("POST", "/git-receive-pack$", service_rpc),
];

fn bad_request(hdr: &mut Vec<u8>, c: &ServiceCmd) -> i32 {
    if getenv("SERVER_PROTOCOL").as_deref() == Some(b"HTTP/1.1") {
        http_status(hdr, 405, "Method Not Allowed");
        hdr_str(hdr, "Allow", if c.method == "GET" { "GET, HEAD" } else { c.method });
    } else {
        http_status(hdr, 400, "Bad Request");
    }
    hdr_nocache(hdr);
    end_headers(hdr);
    0
}

pub fn cmd_main(_argv: Vec<Vec<u8>>) -> i32 {
    set_die_routine(Some(die_webcgi));
    set_die_is_recursing_routine(die_webcgi_recursing);
    let mut hdr = Vec::new();

    let Some(mut method) = getenv("REQUEST_METHOD") else { die!("No REQUEST_METHOD from server") };
    if method == b"HEAD" {
        method = b"GET".to_vec();
    }
    let mut dir = getdir();

    let found = SERVICES.iter().find_map(|c| {
        let Ok(re) = Regex::new(c.pattern.as_bytes(), libc::REG_EXTENDED) else {
            die!("Bogus regex in service table: {}", c.pattern);
        };
        let mut out = [None];
        re.exec_buf(&dir, &mut out, 0).then(|| out[0].map(|m| (c, m.start))).flatten()
    });
    let Some((cmd, start)) = found else {
        not_found(&mut hdr, &xstrfmt!("Request not supported: '{}'", b(&dir)));
    };
    if method != cmd.method.as_bytes() {
        return bad_request(&mut hdr, cmd);
    }
    let cmd_arg = dir[start + 1..].to_vec();
    dir.truncate(start);

    setup_path();
    if enter_repo(the_repository(), &dir, 0).is_none() {
        not_found(&mut hdr, &xstrfmt!("Not a git repository: '{}'", b(&dir)));
    }
    if getenv("GIT_HTTP_EXPORT_ALL").is_none() && access(b"git-daemon-export-ok", libc::F_OK) != 0 {
        not_found(&mut hdr, &xstrfmt!("Repository not exported: '{}'", b(&dir)));
    }

    let mut cfg = http_config();
    cfg.max_request_buffer = git_env_ulong("GIT_HTTP_MAX_REQUEST_BUFFER", cfg.max_request_buffer as u64) as usize;
    if let Some(proto_header) = getenv("HTTP_GIT_PROTOCOL")
        && getenv("GIT_PROTOCOL").is_none()
    {
        setenv("GIT_PROTOCOL", &proto_header);
    }
    (cmd.imp)(&mut cfg, &mut hdr, &cmd_arg);
    0
}
