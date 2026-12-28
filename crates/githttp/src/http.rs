//! Requests over HTTP, for the dumb and the smart protocol. Ported from http.c.
//!
//! This binds the system's libcurl, like upstream. Much of what `http.*`
//! promises is behavior of libcurl: which authentication methods there are and
//! in which order they are tried (including Negotiate with the tickets of the
//! system), .netrc files, the format of cookie files, proxies of all kinds and
//! their environment variables, what happens to the credentials upon a
//! redirection, TLS backends with their names for ciphers and certificate
//! types, and the texts of its messages. No HTTP crate comes close to that, and
//! any other library would also show different traces in `GIT_TRACE_CURL`.
//!
//! The static variables of http.c are fields of [`Http`], of which each thread
//! has its own; upstream uses them from one thread only. What libcurl keeps
//! pointers to belongs to the slot whose handle it is: functions that take the
//! data of a response, the body of a request, header lists and error buffers.

pub use crate::curl::SList;
use crate::curl::*;
pub use curl_sys;
use curl_sys::*;
use gitcore::config::*;
use gitcore::credential::Credential;
use gitcore::cstdlib::{StrCase, atoi, c_str, strtol};
use gitcore::ctype::{isalnum, isdigit, isspace};
use gitcore::environment::git_default_config;
use gitcore::gettext::get_preferred_languages;
use gitcore::git_zlib::{GitZstream, Z_OK, Z_STREAM_END, Z_SYNC_FLUSH};
use gitcore::hash::{HashCtx, ObjectId};
use gitcore::hex::{get_oid_hex, parse_oid_hex};
use gitcore::object_file::{finalize_object_file, loose_path};
use gitcore::packfile::{PackedGit, odb_pack_name, repo_packs};
use gitcore::packfile_list::PackfileList;
use gitcore::parse::git_env_bool;
use gitcore::pkt_line::LARGE_PACKET_MAX;
use gitcore::repository::the_repository;
use gitcore::run_command::{ChildProcess, run_command};
use gitcore::stdio::Stream;
use gitcore::strbuf;
use gitcore::trace::TraceKey;
use gitcore::trace2;
use gitcore::transport::is_transport_allowed;
use gitcore::url::end_url_with_slash;
use gitcore::urlmatch::{UrlmatchCallbacks, UrlmatchConfig, url_normalize, urlmatch_config_entry};
use gitcore::usage::{b, errno, set_errno};
use gitcore::version::git_user_agent;
use gitcore::wrapper::*;
use gitcore::{BUG, addf, die, die_errno, eprintf, error, error_errno, trace_printf_key, warning, warning_errno};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
use std::rc::Rc;

static TRACE_CURL: TraceKey = TraceKey::new("GIT_TRACE_CURL");

pub const DEFAULT_MAX_REQUESTS: i32 = 5;
const PREV_BUF_SIZE: usize = 4096;

/// `curl_errorstr` and other buffers of `CURL_ERROR_SIZE` bytes. libcurl writes
/// to it at any time while a request runs.
pub struct ErrorBuffer([Cell<u8>; CURL_ERROR_SIZE]);

impl Default for ErrorBuffer {
    fn default() -> ErrorBuffer {
        ErrorBuffer(std::array::from_fn(|_| Cell::new(0)))
    }
}

impl ErrorBuffer {
    pub fn get(&self) -> Vec<u8> {
        self.0.iter().map(Cell::get).take_while(|&c| c != 0).collect()
    }

    fn set(&self, msg: &[u8]) {
        for (i, c) in self.0.iter().enumerate() {
            c.set(if i + 1 < CURL_ERROR_SIZE { msg.get(i).copied().unwrap_or(0) } else { 0 });
        }
    }
}

const SSLVERSIONS: &[(&str, c_long)] = &[
    ("sslv2", CURL_SSLVERSION_SSLv2 as c_long),
    ("sslv3", CURL_SSLVERSION_SSLv3 as c_long),
    ("tlsv1", CURL_SSLVERSION_TLSv1 as c_long),
    ("tlsv1.0", CURL_SSLVERSION_TLSv1_0 as c_long),
    ("tlsv1.1", CURL_SSLVERSION_TLSv1_1 as c_long),
    ("tlsv1.2", CURL_SSLVERSION_TLSv1_2 as c_long),
    ("tlsv1.3", CURL_SSLVERSION_TLSv1_3 as c_long),
];

const PROXY_AUTHMETHODS: &[(&str, c_long)] = &[
    ("basic", CURLAUTH_BASIC as c_long),
    ("digest", CURLAUTH_DIGEST as c_long),
    ("negotiate", CURLAUTH_GSSNEGOTIATE as c_long),
    ("ntlm", CURLAUTH_NTLM as c_long),
    ("anyauth", AUTH_ANY as c_long),
    // CURLAUTH_DIGEST_IE has no corresponding command-line option in
    // curl(1) and is not included in CURLAUTH_ANY, so we leave it out
    // here, too
];

/// `CURLAUTH_ANY` as in curl.h; the one of curl-sys leaves out more methods.
const AUTH_ANY: c_ulong = !CURLAUTH_DIGEST_IE;

const CURL_DELEG_LEVELS: &[(&str, c_long)] = &[
    ("none", CURLGSSAPI_DELEGATION_NONE as c_long),
    ("policy", CURLGSSAPI_DELEGATION_POLICY_FLAG as c_long),
    ("always", CURLGSSAPI_DELEGATION_FLAG as c_long),
];

const SOCKS_PROXY_TYPES: &[(&str, c_long)] = &[
    ("socks", CURLPROXY_SOCKS4 as c_long),
    ("socks4", CURLPROXY_SOCKS4 as c_long),
    ("socks4a", CURLPROXY_SOCKS4A as c_long),
    ("socks5", CURLPROXY_SOCKS5 as c_long),
    ("socks5h", CURLPROXY_SOCKS5_HOSTNAME as c_long),
];

/// Modes for which empty_auth cannot actually help us.
const EMPTY_AUTH_USELESS: c_ulong = CURLAUTH_BASIC | CURLAUTH_DIGEST_IE | CURLAUTH_DIGEST;

fn find(table: &[(&str, c_long)], name: &[u8]) -> Option<c_long> {
    table.iter().find(|(n, _)| n.as_bytes() == name).map(|&(_, value)| value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProactiveAuth {
    None,
    IfCredentials,
    Auto,
    Basic,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HttpFollowConfig {
    None,
    Always,
    Initial,
}

type Str = Option<Vec<u8>>;

/// The variables that the configuration and the environment set.
struct Options {
    min_curl_sessions: i32,
    max_requests: i32,
    http_post_buffer: isize,
    curl_ssl_verify: i32,
    curl_ssl_try: bool,
    curl_http_version: Str,
    ssl_cert: Str,
    ssl_cert_type: Str,
    ssl_cipherlist: Str,
    ssl_version: Str,
    ssl_key: Str,
    ssl_key_type: Str,
    ssl_capath: Str,
    curl_no_proxy: Str,
    ssl_pinnedkey: Str,
    ssl_cainfo: Str,
    curl_low_speed_limit: c_long,
    curl_low_speed_time: c_long,
    curl_ftp_no_epsv: bool,
    curl_http_proxy: Str,
    http_proxy_authmethod: Str,
    http_proxy_ssl_cert: Str,
    http_proxy_ssl_key: Str,
    http_proxy_ssl_ca_info: Str,
    proxy_ssl_cert_password_required: bool,
    curl_deleg: Str,
    curl_tcp_keepidle: c_long,
    curl_tcp_keepintvl: c_long,
    curl_tcp_keepcnt: c_long,
    curl_cookie_file: Str,
    curl_save_cookies: bool,
    http_proactive_auth: ProactiveAuth,
    user_agent: Str,
    /// -1 is "auto".
    curl_empty_auth: i32,
    http_follow_config: HttpFollowConfig,
    ssl_cert_password_required: bool,
    extra_http_headers: Vec<Vec<u8>>,
    host_resolutions: Vec<Vec<u8>>,
    http_ssl_backend: Str,
    http_schannel_check_revoke: bool,
    http_retry_after: c_long,
    http_max_retries: c_long,
    http_max_retry_time: c_long,
    http_retry_status_codes: Str,
    /// With the backend being set to `schannel`, setting sslCAinfo would
    /// override the Certificate Store in cURL v7.60.0 and later, which is not
    /// what we want by default.
    http_schannel_use_ssl_cainfo: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            min_curl_sessions: 1,
            max_requests: -1,
            http_post_buffer: 16 * LARGE_PACKET_MAX as isize,
            curl_ssl_verify: -1,
            curl_ssl_try: false,
            curl_http_version: None,
            ssl_cert: None,
            ssl_cert_type: None,
            ssl_cipherlist: None,
            ssl_version: None,
            ssl_key: None,
            ssl_key_type: None,
            ssl_capath: None,
            curl_no_proxy: None,
            ssl_pinnedkey: None,
            ssl_cainfo: None,
            curl_low_speed_limit: -1,
            curl_low_speed_time: -1,
            curl_ftp_no_epsv: false,
            curl_http_proxy: None,
            http_proxy_authmethod: None,
            http_proxy_ssl_cert: None,
            http_proxy_ssl_key: None,
            http_proxy_ssl_ca_info: None,
            proxy_ssl_cert_password_required: false,
            curl_deleg: None,
            curl_tcp_keepidle: -1,
            curl_tcp_keepintvl: -1,
            curl_tcp_keepcnt: -1,
            curl_cookie_file: None,
            curl_save_cookies: false,
            http_proactive_auth: ProactiveAuth::None,
            user_agent: None,
            curl_empty_auth: -1,
            http_follow_config: HttpFollowConfig::Initial,
            ssl_cert_password_required: false,
            extra_http_headers: Vec::new(),
            host_resolutions: Vec::new(),
            http_ssl_backend: None,
            http_schannel_check_revoke: true,
            http_retry_after: 10,
            http_max_retries: 0,
            http_max_retry_time: 300,
            http_retry_status_codes: None,
            http_schannel_use_ssl_cainfo: false,
        }
    }
}

type FillFn = Rc<dyn Fn() -> bool>;

/// The static variables of http.c.
struct Http {
    options: RefCell<Options>,
    trace_curl_data: Cell<bool>,
    trace_curl_redact: Cell<bool>,
    git_curl_ipresolve: Cell<c_long>,
    active_requests: Cell<i32>,
    http_is_verbose: Cell<bool>,
    curl_session_count: Cell<i32>,
    curlm: Cell<Multi>,
    curl_default: Cell<Easy>,
    curl_errorstr: Rc<ErrorBuffer>,
    http_auth: RefCell<Credential>,
    proxy_auth: RefCell<Credential>,
    cert_auth: RefCell<Credential>,
    proxy_cert_auth: RefCell<Credential>,
    http_auth_methods: Cell<c_ulong>,
    http_auth_methods_restricted: Cell<bool>,
    empty_auth_try_negotiate: Cell<bool>,
    pragma_header: RefCell<SList>,
    host_resolutions: RefCell<SList>,
    /// Never released, as upstream.
    proxy_headers: RefCell<Vec<SList>>,
    active_queue: RefCell<Vec<Rc<ActiveRequestSlot>>>,
    fill_cfg: RefCell<Vec<FillFn>>,
    step: RefCell<Option<Rc<dyn Fn()>>>,
    cached_accept_language: RefCell<Str>,
}

fn http() -> &'static Http {
    thread_local! {
        static HTTP: &'static Http = Box::leak(Box::new(Http {
            options: RefCell::default(),
            trace_curl_data: Cell::new(true),
            trace_curl_redact: Cell::new(true),
            git_curl_ipresolve: Cell::new(CURL_IPRESOLVE_WHATEVER as c_long),
            active_requests: Cell::new(0),
            http_is_verbose: Cell::new(false),
            curl_session_count: Cell::new(0),
            curlm: Cell::new(Multi::NULL),
            curl_default: Cell::new(Easy::NULL),
            curl_errorstr: Rc::default(),
            http_auth: RefCell::default(),
            proxy_auth: RefCell::default(),
            cert_auth: RefCell::default(),
            proxy_cert_auth: RefCell::default(),
            http_auth_methods: Cell::new(AUTH_ANY),
            http_auth_methods_restricted: Cell::new(false),
            empty_auth_try_negotiate: Cell::new(false),
            pragma_header: RefCell::default(),
            host_resolutions: RefCell::default(),
            proxy_headers: RefCell::default(),
            active_queue: RefCell::default(),
            fill_cfg: RefCell::default(),
            step: RefCell::default(),
            cached_accept_language: RefCell::default(),
        }));
    }
    HTTP.with(|h| *h)
}

/// A copy of one of the [`Options`].
macro_rules! opt {
    ($field:ident) => {
        http().options.borrow().$field.clone()
    };
}

/// Runs helpers for a credential without keeping it borrowed.
fn with_credential(cell: &RefCell<Credential>, f: impl FnOnce(&mut Credential)) {
    let mut c = cell.take();
    f(&mut c);
    cell.replace(c);
}

/// Access to `http_auth`; `f` must not start requests.
pub fn http_auth<R>(f: impl FnOnce(&mut Credential) -> R) -> R {
    f(&mut http().http_auth.borrow_mut())
}

pub fn curl_errorstr() -> Vec<u8> {
    http().curl_errorstr.get()
}

pub fn curl_errorstr_buffer() -> Rc<ErrorBuffer> {
    http().curl_errorstr.clone()
}

pub fn active_requests() -> i32 {
    http().active_requests.get()
}

pub fn set_http_is_verbose(verbose: bool) {
    http().http_is_verbose.set(verbose);
}

pub fn http_is_verbose() -> bool {
    http().http_is_verbose.get()
}

/// `git_curl_ipresolve`: one of `CURL_IPRESOLVE_*`.
pub fn set_git_curl_ipresolve(value: c_int) {
    http().git_curl_ipresolve.set(value.into());
}

pub fn http_post_buffer() -> isize {
    opt!(http_post_buffer)
}

pub fn http_follow_config() -> HttpFollowConfig {
    opt!(http_follow_config)
}

fn always_auth_proactively() -> bool {
    matches!(opt!(http_proactive_auth), ProactiveAuth::Auto | ProactiveAuth::Basic)
}

/// `CURLOPT_READFUNCTION` and `CURLOPT_SEEKFUNCTION`: supplies the body of a
/// request. Must not use the slot it belongs to.
pub trait RequestBody {
    /// Fills at most `buf`; 0 at the end, or `CURL_READFUNC_ABORT`.
    fn read(&mut self, buf: &mut [u8]) -> usize;

    /// To send the body again, e.g. after a redirection. Returns one of
    /// `CURL_SEEKFUNC_*`.
    fn seek(&mut self, offset: i64) -> c_int;
}

/// `struct buffer`, for `fread_buffer()` and `seek_buffer()`.
#[derive(Default)]
pub struct Buffer {
    pub buf: Vec<u8>,
    pub posn: usize,
}

impl RequestBody for Buffer {
    fn read(&mut self, buf: &mut [u8]) -> usize {
        let size = buf.len().min(self.buf.len() - self.posn);
        buf[..size].copy_from_slice(&self.buf[self.posn..self.posn + size]);
        self.posn += size;
        size
    }

    fn seek(&mut self, offset: i64) -> c_int {
        match usize::try_from(offset) {
            Ok(offset) if offset < self.buf.len() => {
                self.posn = offset;
                CURL_SEEKFUNC_OK
            }
            _ => {
                error!("curl seek would be outside of buffer");
                CURL_SEEKFUNC_FAIL
            }
        }
    }
}

/// `CURLOPT_WRITEFUNCTION`: takes a part of the response and returns how much of
/// it was handled. Anything but all of it makes the request fail.
pub type WriteFn = dyn FnMut(&ActiveRequestSlot, &[u8]) -> usize;

/// `struct slot_results`
#[derive(Clone, Copy, Debug)]
pub struct SlotResults {
    pub curl_result: CURLcode,
    pub http_code: c_long,
    pub auth_avail: c_long,
    pub http_connectcode: c_long,
    pub retry_after: c_long,
}

impl Default for SlotResults {
    fn default() -> SlotResults {
        SlotResults { curl_result: CURLE_OK, http_code: 0, auth_avail: 0, http_connectcode: 0, retry_after: -1 }
    }
}

/// `struct active_request_slot`. A slot serves one request after the other;
/// keep it only until its request has finished.
pub struct ActiveRequestSlot {
    curl: Cell<Easy>,
    in_use: Cell<bool>,
    curl_result: Cell<CURLcode>,
    http_code: Cell<c_long>,
    finished: RefCell<Option<Rc<Cell<bool>>>>,
    results: RefCell<Option<Rc<Cell<SlotResults>>>>,
    callback: RefCell<Option<Box<dyn FnOnce()>>>,

    // What the handle points to.
    writer: RefCell<Option<Box<WriteFn>>>,
    body: RefCell<Option<Rc<RefCell<dyn RequestBody>>>>,
    postfields: RefCell<Vec<u8>>,
    headers: RefCell<SList>,
    errorstr: RefCell<Rc<ErrorBuffer>>,
}

impl ActiveRequestSlot {
    fn new() -> ActiveRequestSlot {
        ActiveRequestSlot {
            curl: Cell::new(Easy::NULL),
            in_use: Cell::new(false),
            curl_result: Cell::new(CURLE_OK),
            http_code: Cell::new(0),
            finished: RefCell::default(),
            results: RefCell::default(),
            callback: RefCell::default(),
            writer: RefCell::default(),
            body: RefCell::default(),
            postfields: RefCell::default(),
            headers: RefCell::default(),
            errorstr: RefCell::new(http().curl_errorstr.clone()),
        }
    }

    pub fn in_use(&self) -> bool {
        self.in_use.get()
    }

    pub fn curl_result(&self) -> CURLcode {
        self.curl_result.get()
    }

    pub fn http_code(&self) -> c_long {
        self.http_code.get()
    }

    /// `slot->results`
    pub fn set_results(&self, results: Option<Rc<Cell<SlotResults>>>) {
        self.results.replace(results);
    }

    /// `slot->callback_func`: runs once the request has finished.
    pub fn set_callback(&self, f: impl FnOnce() + 'static) {
        self.callback.replace(Some(Box::new(f)));
    }

    /// Any option that takes a number.
    pub fn setopt_long(&self, option: CURLoption, value: c_long) {
        self.curl.get().long(option, value);
    }

    /// Any option that takes a `curl_off_t`.
    pub fn setopt_off_t(&self, option: CURLoption, value: i64) {
        self.curl.get().off_t(option, value);
    }

    /// The usual options that take a string; it is copied.
    pub fn setopt_str(&self, option: CURLoption, value: Option<&[u8]>) {
        self.curl.get().string(option, value);
    }

    /// `CURLOPT_HTTPHEADER`
    pub fn set_headers(&self, headers: SList) {
        // SAFETY: the option takes a list, which the slot keeps until the next
        // one is set or the handle is gone.
        unsafe { self.curl.get().slist(CURLOPT_HTTPHEADER, &headers) };
        self.headers.replace(headers);
    }

    /// `CURLOPT_WRITEFUNCTION`
    pub fn set_writer(&self, writer: impl FnMut(&ActiveRequestSlot, &[u8]) -> usize + 'static) {
        self.writer.replace(Some(Box::new(writer)));
    }

    /// `CURLOPT_READFUNCTION` and `CURLOPT_SEEKFUNCTION`
    pub fn set_body(&self, body: Rc<RefCell<dyn RequestBody>>) {
        self.body.replace(Some(body));
    }

    /// `CURLOPT_POSTFIELDS` with its size
    pub fn set_postfields(&self, data: Vec<u8>) {
        // SAFETY: the option takes the data, which the slot keeps until it is
        // reused or the handle is gone. Moving the vector does not move it.
        unsafe { self.curl.get().pointer(CURLOPT_POSTFIELDS, data.as_ptr().cast()) };
        self.setopt_off_t(CURLOPT_POSTFIELDSIZE_LARGE, data.len() as i64);
        self.postfields.replace(data);
    }

    /// Hands the headers of the response to `fwrite_wwwauth()`.
    pub fn collect_wwwauth(&self) {
        // SAFETY: the option takes a function of this type.
        unsafe { self.curl.get().pointer(CURLOPT_HEADERFUNCTION, fwrite_wwwauth as *const c_void) };
    }

    /// `CURLOPT_ERRORBUFFER`
    fn set_errorbuffer(&self, errorstr: &Rc<ErrorBuffer>) {
        // SAFETY: the option takes a buffer of this size, which the slot keeps
        // until another one is set or the handle is gone.
        unsafe { self.curl.get().pointer(CURLOPT_ERRORBUFFER, Rc::as_ptr(errorstr).cast()) };
        self.errorstr.replace(errorstr.clone());
    }

    /// `curlinfo_strbuf()`
    pub fn getinfo_string(&self, info: CURLINFO) -> Vec<u8> {
        self.curl.get().getinfo_string(info).unwrap_or_default()
    }

    pub fn getinfo_long(&self, info: CURLINFO) -> Result<c_long, CURLcode> {
        self.curl.get().getinfo_long(info)
    }

    /// Hands the parts of a request to the slot. This is done once for each
    /// handle, as the functions look up what is to be done.
    fn connect_handle(&self) {
        let this: *const c_void = std::ptr::from_ref(self).cast();
        // SAFETY: the options take functions of these types and a pointer for
        // them. The slot is part of an Rc that stays in the queue until the
        // handle has been cleaned up.
        unsafe {
            let curl = self.curl.get();
            curl.pointer(CURLOPT_WRITEFUNCTION, write_function as *const c_void);
            curl.pointer(CURLOPT_WRITEDATA, this);
            curl.pointer(CURLOPT_READFUNCTION, read_function as *const c_void);
            curl.pointer(CURLOPT_READDATA, this);
            curl.pointer(CURLOPT_SEEKFUNCTION, seek_function as *const c_void);
            curl.pointer(CURLOPT_SEEKDATA, this);
        }
    }
}

/// The bytes that libcurl passes to a callback.
///
/// # Safety
/// `ptr` must be valid for `size` bytes while the result is in use.
unsafe fn bytes<'a>(ptr: *const c_char, size: usize) -> &'a [u8] {
    if size == 0 {
        return &[];
    }
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts(ptr.cast(), size) }
}

extern "C" fn write_function(ptr: *const c_char, eltsize: usize, nmemb: usize, slot: *const c_void) -> usize {
    // SAFETY: see connect_handle().
    let slot = unsafe { &*slot.cast::<ActiveRequestSlot>() };
    // SAFETY: libcurl passes that much data; `eltsize` is always 1.
    let data = unsafe { bytes(ptr, eltsize * nmemb) };
    let Some(mut writer) = slot.writer.take() else {
        // The default of libcurl.
        gitcore::stdio::stdout().write(data);
        return data.len();
    };
    let ret = writer(slot, data);
    if slot.writer.borrow().is_none() {
        slot.writer.replace(Some(writer));
    }
    ret
}

extern "C" fn read_function(ptr: *mut c_char, eltsize: usize, nmemb: usize, slot: *const c_void) -> usize {
    // SAFETY: see connect_handle().
    let slot = unsafe { &*slot.cast::<ActiveRequestSlot>() };
    let Some(body) = slot.body.borrow().clone() else { return 0 };
    if eltsize * nmemb == 0 {
        return 0;
    }
    // SAFETY: libcurl lends eltsize * nmemb writable bytes, not necessarily initialized.
    // Initialize them before lending them to a safe Read implementation.
    let buf = unsafe {
        ptr.write_bytes(0, eltsize * nmemb);
        std::slice::from_raw_parts_mut(ptr.cast(), eltsize * nmemb)
    };
    body.borrow_mut().read(buf)
}

extern "C" fn seek_function(slot: *const c_void, offset: i64, origin: c_int) -> c_int {
    // SAFETY: see connect_handle().
    let slot = unsafe { &*slot.cast::<ActiveRequestSlot>() };
    let Some(body) = slot.body.borrow().clone() else { return CURL_SEEKFUNC_CANTSEEK };
    if origin != libc::SEEK_SET {
        BUG!("seek_buffer only handles SEEK_SET");
    }
    body.borrow_mut().seek(offset)
}

fn skip_iprefix<'a>(s: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    strbuf::istarts_with(s, prefix).then(|| &s[prefix.len()..])
}

fn trimmed(s: &[u8]) -> Vec<u8> {
    let mut s = s.to_vec();
    strbuf::trim(&mut s);
    s
}

/// Collects the values of WWW-Authenticate headers. Header values can be split
/// over multiple lines as per RFC 7230. 'Line folding' has been deprecated but
/// older servers may still emit them. A continuation header field value is
/// identified as starting with a space or horizontal tab.
extern "C" fn fwrite_wwwauth(ptr: *const c_char, eltsize: usize, nmemb: usize, _: *const c_void) -> usize {
    let size = eltsize * nmemb;
    // SAFETY: libcurl passes that much data.
    let line = unsafe { bytes(ptr, size) };
    let mut http_auth = http().http_auth.borrow_mut();

    // Start of a new WWW-Authenticate header
    if let Some(val) = skip_iprefix(line, b"www-authenticate:") {
        // Strip the CRLF that should be present at the end of each
        // field as well as any trailing or leading whitespace from the
        // value.
        http_auth.wwwauth_headers.push(c_str(&trimmed(val)).to_vec());
        http_auth.header_is_last_match = true;
        return size;
    }

    // This line could be a continuation of the previously matched header
    // field. If this is the case then we should append this value to the
    // end of the previously consumed value.
    if http_auth.header_is_last_match && matches!(line.first(), Some(b' ' | b'\t')) {
        let buf = trimmed(line);
        // At this point we should always have at least one existing
        // value, even if it is empty. Do not bother appending the new
        // value if this continuation header is itself empty.
        let Some(prev) = http_auth.wwwauth_headers.last_mut() else {
            BUG!("should have at least one existing header value");
        };
        if !buf.is_empty() {
            // Join two non-empty values with a single space.
            if !prev.is_empty() {
                prev.push(b' ');
            }
            prev.extend_from_slice(c_str(&buf));
        }
        return size;
    }

    // Not a continuation of a previously matched auth header line.
    http_auth.header_is_last_match = false;

    // If this is a HTTP status line and not a header field, this signals
    // a different HTTP response. libcurl writes all the output of all
    // response headers of all responses, including redirects.
    // We only care about the last HTTP request response's headers so clear
    // the existing array.
    if skip_iprefix(line, b"http/").is_some() {
        http_auth.wwwauth_headers.clear();
    }
    size
}

fn object_request_headers() -> SList {
    let mut headers = http_copy_default_headers();
    headers.append("Pragma:");
    headers
}

fn closedown_active_slot(slot: &ActiveRequestSlot) {
    http().active_requests.set(http().active_requests.get() - 1);
    slot.in_use.set(false);
}

fn skip_while(s: &[u8], f: impl Fn(u8) -> bool) -> &[u8] {
    &s[s.iter().take_while(|&&c| f(c)).count()..]
}

fn has_zero_or_past_retry_after(curl: Easy) -> bool {
    let Some(value) = curl.last_header(c"Retry-After") else { return false };
    let p = skip_while(&value, isspace);
    if p.is_empty() {
        return false;
    }
    is_date(p) || p[0] == b'0' && skip_while(skip_while(p, |c| c == b'0'), isspace).is_empty()
}

fn finish_active_slot(slot: &ActiveRequestSlot) {
    closedown_active_slot(slot);
    let curl = slot.curl.get();
    if let Ok(code) = curl.getinfo_long(CURLINFO_RESPONSE_CODE) {
        slot.http_code.set(code);
    }
    if let Some(finished) = &*slot.finished.borrow() {
        finished.set(true);
    }

    // Store slot results so they can be read after the slot is reused
    if let Some(cell) = &*slot.results.borrow() {
        let mut results = cell.get();
        results.curl_result = slot.curl_result.get();
        results.http_code = slot.http_code.get();
        results.retry_after = -1;
        if let Ok(avail) = curl.getinfo_long(CURLINFO_HTTPAUTH_AVAIL) {
            results.auth_avail = avail;
        }
        if let Ok(code) = curl.getinfo_long(CURLINFO_HTTP_CONNECTCODE) {
            results.http_connectcode = code;
        }
        match curl.getinfo_retry_after() {
            Some(retry_after) if retry_after > 0 => results.retry_after = retry_after as c_long,
            Some(retry_after) if retry_after < 0 => results.retry_after = 0,
            Some(_) if slot.http_code.get() >= 400 && has_zero_or_past_retry_after(curl) => results.retry_after = 0,
            _ => (),
        }
        cell.set(results);
    }

    // Run callback if appropriate
    let callback = slot.callback.take();
    if let Some(callback) = callback {
        callback();
    }
}

fn xmulti_remove_handle(slot: &ActiveRequestSlot) {
    http().curlm.get().remove(slot.curl.get());
}

fn process_curl_messages() {
    while let Some(message) = http().curlm.get().info_read() {
        match message {
            Message::Done(curl, curl_result) => {
                let slot = http().active_queue.borrow().iter().find(|slot| slot.curl.get() == curl).cloned();
                if let Some(slot) = slot {
                    xmulti_remove_handle(&slot);
                    slot.curl_result.set(curl_result);
                    finish_active_slot(&slot);
                } else {
                    eprintf!("Received DONE message for unknown request!\n");
                }
            }
            Message::Unknown(msg) => eprintf!("Unknown CURL message received: {}\n", msg),
        }
    }
}

/// `http_options()`
impl UrlmatchCallbacks<KeyValueInfo> for Options {
    fn collect(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        let Some(key) = var.strip_prefix(b"http.") else { return git_default_config(var, value, kvi) };
        let boolean = || git_config_bool(var, value);
        let int = || git_config_int(var, value, kvi);
        let long = || c_long::from(git_config_int(var, value, kvi));
        match key {
            b"version" => return git_config_string(&mut self.curl_http_version, var, value),
            b"sslverify" => self.curl_ssl_verify = boolean().into(),
            b"sslcipherlist" => return git_config_string(&mut self.ssl_cipherlist, var, value),
            b"sslversion" => return git_config_string(&mut self.ssl_version, var, value),
            b"sslcert" => return git_config_pathname(&mut self.ssl_cert, var, value),
            b"sslcerttype" => return git_config_string(&mut self.ssl_cert_type, var, value),
            b"sslkey" => return git_config_pathname(&mut self.ssl_key, var, value),
            b"sslkeytype" => return git_config_string(&mut self.ssl_key_type, var, value),
            b"sslcapath" => return git_config_pathname(&mut self.ssl_capath, var, value),
            b"sslcainfo" => return git_config_pathname(&mut self.ssl_cainfo, var, value),
            b"sslcertpasswordprotected" => self.ssl_cert_password_required = boolean(),
            b"ssltry" => self.curl_ssl_try = boolean(),
            b"sslbackend" => self.http_ssl_backend = value.map(<[u8]>::to_vec),
            b"schannelcheckrevoke" => self.http_schannel_check_revoke = boolean(),
            b"schannelusesslcainfo" => self.http_schannel_use_ssl_cainfo = boolean(),
            b"minsessions" => self.min_curl_sessions = int().min(1),
            b"maxrequests" => self.max_requests = int(),
            b"lowspeedlimit" => self.curl_low_speed_limit = long(),
            b"lowspeedtime" => self.curl_low_speed_time = long(),
            b"noepsv" => self.curl_ftp_no_epsv = boolean(),
            b"proxy" => return git_config_string(&mut self.curl_http_proxy, var, value),
            b"proxyauthmethod" => return git_config_string(&mut self.http_proxy_authmethod, var, value),
            b"proxysslcert" => return git_config_string(&mut self.http_proxy_ssl_cert, var, value),
            b"proxysslkey" => return git_config_string(&mut self.http_proxy_ssl_key, var, value),
            b"proxysslcainfo" => return git_config_string(&mut self.http_proxy_ssl_ca_info, var, value),
            b"proxysslcertpasswordprotected" => self.proxy_ssl_cert_password_required = boolean(),
            b"cookiefile" => return git_config_pathname(&mut self.curl_cookie_file, var, value),
            b"savecookies" => self.curl_save_cookies = boolean(),
            b"postbuffer" => {
                self.http_post_buffer = git_config_ssize_t(var, value, kvi);
                if self.http_post_buffer < 0 {
                    warning!("negative value for http.postBuffer; defaulting to {}", LARGE_PACKET_MAX);
                }
                self.http_post_buffer = self.http_post_buffer.max(LARGE_PACKET_MAX as isize);
            }
            b"useragent" => return git_config_string(&mut self.user_agent, var, value),
            b"emptyauth" if value == Some(b"auto") => self.curl_empty_auth = -1,
            b"emptyauth" => self.curl_empty_auth = boolean().into(),
            b"delegation" => return git_config_string(&mut self.curl_deleg, var, value),
            b"pinnedpubkey" => return git_config_pathname(&mut self.ssl_pinnedkey, var, value),
            b"extraheader" | b"curloptresolve" => {
                let list =
                    if key == b"extraheader" { &mut self.extra_http_headers } else { &mut self.host_resolutions };
                match value {
                    None => return config_error_nonbool(var),
                    Some(b"") => list.clear(),
                    Some(value) => list.push(value.to_vec()),
                }
            }
            b"followredirects" => {
                self.http_follow_config = if value == Some(b"initial") {
                    HttpFollowConfig::Initial
                } else if boolean() {
                    HttpFollowConfig::Always
                } else {
                    HttpFollowConfig::None
                }
            }
            b"proactiveauth" => match value {
                None => return config_error_nonbool(var),
                Some(b"auto") => self.http_proactive_auth = ProactiveAuth::Auto,
                Some(b"basic") => self.http_proactive_auth = ProactiveAuth::Basic,
                Some(b"none") => self.http_proactive_auth = ProactiveAuth::None,
                Some(_) => warning!("Unknown value for http.proactiveauth"),
            },
            b"keepaliveidle" => self.curl_tcp_keepidle = long(),
            b"keepaliveinterval" => self.curl_tcp_keepintvl = long(),
            b"keepalivecount" => self.curl_tcp_keepcnt = long(),
            b"retryafter" => self.http_retry_after = long(),
            b"maxretries" => self.http_max_retries = long(),
            b"maxretrytime" => self.http_max_retry_time = long(),
            b"retrystatuscodes" => {
                self.http_retry_status_codes = None;
                return git_config_string(&mut self.http_retry_status_codes, var, value);
            }
            // Fall back on the default ones
            _ => return git_default_config(var, value, kvi),
        }
        0
    }

    fn cascade(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        git_default_config(var, value, kvi)
    }
}

fn curl_empty_auth_enabled() -> bool {
    match opt!(curl_empty_auth) {
        // In the automatic case, kick in the empty-auth
        // hack as long as we would potentially try some
        // method more exotic than "Basic" or "Digest".
        //
        // But only do this when this is our second or
        // subsequent request, as by then we know what
        // methods are available.
        -1 => http().http_auth_methods_restricted.get() && http().http_auth_methods.get() & !EMPTY_AUTH_USELESS != 0,
        enabled => enabled != 0,
    }
}

pub fn http_append_auth_header(c: &Credential, headers: &mut SList) {
    if let (Some(authtype), Some(credential)) = (&c.authtype, &c.credential) {
        headers.append([b"Authorization: ", &authtype[..], b" ", credential].concat());
    }
}

fn init_curl_http_auth(result: Easy) {
    let missing = |s: &Str| s.as_ref().is_none_or(Vec::is_empty);
    if http_auth(|c| missing(&c.username) && missing(&c.credential)) {
        if !always_auth_proactively() && curl_empty_auth_enabled() {
            result.string(CURLOPT_USERPWD, Some(b":"));
            return;
        } else if !always_auth_proactively() {
            return;
        } else if opt!(http_proactive_auth) == ProactiveAuth::Basic {
            http_auth(|c| c.wwwauth_headers.push(b"Basic".to_vec()));
        }
    }

    with_credential(&http().http_auth, |c| c.fill(the_repository(), true));

    let (username, password) = http_auth(|c| (c.username.clone(), c.password.clone()));
    if password.is_some() {
        if always_auth_proactively() {
            // We got a credential without an authtype and we don't
            // know what's available.  Since our only two options at
            // the moment are auto (which defaults to basic) and
            // basic, use basic for now.
            result.long(CURLOPT_HTTPAUTH, CURLAUTH_BASIC as c_long);
        }
        result.string(CURLOPT_USERNAME, username.as_deref());
        result.string(CURLOPT_PASSWORD, password.as_deref());
    }
}

/// Prepares for an HTTP re-authentication retry. This fills credentials so that
/// the next request can include them.
pub fn http_reauth_prepare(all_capabilities: bool) {
    // If we deferred stripping Negotiate to give empty auth a
    // chance (auto mode), skip credential_fill on this retry so
    // that init_curl_http_auth() sends empty credentials and
    // libcurl can attempt Negotiate with the system ticket cache.
    if http().empty_auth_try_negotiate.get()
        && http_auth(|c| c.password.is_none() && c.credential.is_none())
        && http().http_auth_methods.get() & CURLAUTH_GSSNEGOTIATE != 0
    {
        return;
    }
    with_credential(&http().http_auth, |c| c.fill(the_repository(), all_capabilities));
}

/// Also `set_from_env()`
fn var_override(var: &mut Str, value: Str) {
    if value.is_some() {
        *var = value;
    }
}

fn set_proxyauth_name_password(result: Easy) {
    let proxy_auth = http().proxy_auth.borrow();
    if proxy_auth.password.is_some() {
        result.string(CURLOPT_PROXYUSERNAME, proxy_auth.username.as_deref());
        result.string(CURLOPT_PROXYPASSWORD, proxy_auth.password.as_deref());
    } else if proxy_auth.authtype.is_some() && proxy_auth.credential.is_some() {
        let mut headers = SList::default();
        http_append_auth_header(&proxy_auth, &mut headers);
        // SAFETY: the option takes a list, which is never released.
        unsafe { result.slist(CURLOPT_PROXYHEADER, &headers) };
        http().proxy_headers.borrow_mut().push(headers);
    }
}

fn init_curl_proxy_auth(result: Easy) {
    if http().proxy_auth.borrow().username.is_some() {
        with_credential(&http().proxy_auth, |c| {
            if c.password.is_none() && c.credential.is_none() {
                c.fill(the_repository(), true);
            }
        });
        set_proxyauth_name_password(result);
    }

    var_override(&mut http().options.borrow_mut().http_proxy_authmethod, getenv("GIT_HTTP_PROXY_AUTHMETHOD"));
    let method = opt!(http_proxy_authmethod).map(|name| {
        find(PROXY_AUTHMETHODS, &name).unwrap_or_else(|| {
            warning!("unsupported proxy authentication method {}: using anyauth", b(&name));
            AUTH_ANY as c_long
        })
    });
    result.long(CURLOPT_PROXYAUTH, method.unwrap_or(AUTH_ANY as c_long));
}

/// `has_cert_password()` and `has_proxy_cert_password()`
fn cert_password(auth: &RefCell<Credential>, cert: Str, required: bool) -> Str {
    let cert = cert.filter(|_| required)?;
    if auth.borrow().password.is_none() {
        with_credential(auth, |c| {
            c.protocol = Some(b"cert".to_vec());
            c.host = Some(Vec::new());
            c.username = Some(Vec::new());
            c.path = Some(cert);
            c.fill(the_repository(), false);
        });
    }
    auth.borrow().password.clone()
}

/// False if the scheme is not supported.
fn set_curl_proxy_type(result: Easy, protocol: Option<&[u8]>) -> bool {
    let Some(protocol) = protocol.filter(|p| p != b"http") else { return true };
    if let Some(curlsym) = find(SOCKS_PROXY_TYPES, protocol) {
        result.long(CURLOPT_PROXYTYPE, curlsym);
        return true;
    }
    if protocol != b"https" {
        return false;
    }
    result.long(CURLOPT_PROXYTYPE, CURLPROXY_HTTPS);
    if let Some(cert) = opt!(http_proxy_ssl_cert) {
        result.string(CURLOPT_PROXY_SSLCERT, Some(&cert));
    }
    if let Some(key) = opt!(http_proxy_ssl_key) {
        result.string(CURLOPT_PROXY_SSLKEY, Some(&key));
    }
    let required = opt!(proxy_ssl_cert_password_required);
    if let Some(password) = cert_password(&http().proxy_cert_auth, opt!(http_proxy_ssl_cert), required) {
        result.string(CURLOPT_PROXY_KEYPASSWD, Some(&password));
    }
    true
}

/// Redacts what follows `offset`. Returns whether redactions have been made.
fn redact_sensitive_header(header: &mut Vec<u8>, offset: usize) -> bool {
    if !http().trace_curl_redact.get() {
        return false;
    }
    let text = c_str(&header[offset..]);
    let position = |rest: &[u8]| offset + text.len() - rest.len();
    if let Some(rest) = skip_iprefix(text, b"Authorization:").or_else(|| skip_iprefix(text, b"Proxy-Authorization:")) {
        // The first token is the type, which is OK to log
        let rest = skip_while(skip_while(rest, isspace), |c| !isspace(c));
        // Everything else is opaque and possibly sensitive
        let len = position(rest);
        header.truncate(len);
        header.extend_from_slice(b" <redacted>");
        return true;
    }
    if let Some(rest) = skip_iprefix(text, b"Cookie:") {
        let rest = skip_while(rest, isspace);
        let len = position(rest);
        let mut redacted_header = Vec::new();
        let mut cookie = Some(rest);
        while let Some(this) = cookie {
            let semicolon = this.windows(2).position(|w| w == b"; ");
            let pair = &this[..semicolon.unwrap_or(this.len())];
            redacted_header.extend(pair.iter().take_while(|&&c| c != b'='));
            redacted_header.extend_from_slice(b"=<redacted>");
            // There are more cookies. (Or, for some
            // reason, the input string ends in "; ".)
            if semicolon.is_some() {
                redacted_header.extend_from_slice(b"; ");
            }
            cookie = semicolon.map(|i| &this[i + 2..]);
        }
        header.truncate(len);
        header.extend_from_slice(&redacted_header);
        return true;
    }
    false
}

/// Where the header starts in a trace of the HTTP/2 code.
fn match_curl_h2_trace(line: &[u8]) -> Option<usize> {
    // curl prior to 8.1.0 gives us:
    //
    //     h2h3 [<header-name>: <header-val>]
    //
    // Starting in 8.1.0, the first token became just "h2".
    let rest = skip_iprefix(line, b"h2h3 [").or_else(|| skip_iprefix(line, b"h2 [")).or_else(|| {
        // curl 8.3.0 uses:
        //   [HTTP/2] [<stream-id>] [<header-name>: <header-val>]
        // where <stream-id> is numeric.
        skip_while(skip_iprefix(line, b"[HTTP/2] [")?, isdigit).strip_prefix(b"] [")
    })?;
    Some(line.len() - rest.len())
}

/// Redact headers in info
fn redact_sensitive_info_header(header: &mut Vec<u8>) {
    if http().trace_curl_redact.get()
        && let Some(offset) = match_curl_h2_trace(header)
        && redact_sensitive_header(header, offset)
    {
        // redaction ate our closing bracket
        header.push(b']');
    }
}

fn trace_size(text: &str, size: usize) {
    TRACE_CURL.verbatim(format!("{text}, {size:010} bytes (0x{size:08x})\n").as_bytes());
}

fn curl_dump_header(text: &str, data: &[u8], hide_sensitive_header: bool) {
    trace_size(text, data.len());
    for mut header in strbuf::split(data, b'\n', 0) {
        if hide_sensitive_header {
            redact_sensitive_header(&mut header, 0);
        }
        let mut line = [text.as_bytes(), b": ", &header].concat();
        strbuf::rtrim(&mut line);
        line.push(b'\n');
        TRACE_CURL.verbatim(&line);
    }
}

fn curl_dump_data(text: &str, data: &[u8]) {
    trace_size(text, data.len());
    for part in data.chunks(60) {
        let mut out = format!("{text}: ").into_bytes();
        out.extend(part.iter().map(|&ch| if (0x20..0x80).contains(&ch) { ch } else { b'.' }));
        out.push(b'\n');
        TRACE_CURL.verbatim(&out);
    }
}

extern "C" fn curl_trace(_: *mut CURL, kind: curl_infotype, data: *mut c_char, size: usize, _: *mut c_void) -> c_int {
    // SAFETY: libcurl passes that much data.
    let data = unsafe { bytes(data, size) };
    let dump_data = |text| {
        if http().trace_curl_data.get() {
            curl_dump_data(text, data);
        }
    };
    match kind {
        CURLINFO_TEXT => {
            let mut buf = data.to_vec();
            redact_sensitive_info_header(&mut buf);
            trace_printf_key!(&TRACE_CURL, "== Info: {}", b(c_str(&buf)));
        }
        CURLINFO_HEADER_OUT => curl_dump_header("=> Send header", data, true),
        CURLINFO_DATA_OUT => dump_data("=> Send data"),
        CURLINFO_SSL_DATA_OUT => dump_data("=> Send SSL data"),
        CURLINFO_HEADER_IN => curl_dump_header("<= Recv header", data, false),
        CURLINFO_DATA_IN => dump_data("<= Recv data"),
        CURLINFO_SSL_DATA_IN => dump_data("<= Recv SSL data"),
        // we ignore unknown types by default
        _ => (),
    }
    0
}

pub fn http_trace_curl_no_data() {
    TRACE_CURL.override_envvar(b"1");
    http().trace_curl_data.set(false);
}

pub(crate) fn setup_curl_trace(handle: Easy) {
    if !TRACE_CURL.want() {
        return;
    }
    handle.long(CURLOPT_VERBOSE, 1);
    // SAFETY: the options take a function of this type and any pointer.
    unsafe {
        handle.pointer(CURLOPT_DEBUGFUNCTION, curl_trace as *const c_void);
        handle.pointer(CURLOPT_DEBUGDATA, std::ptr::null());
    }
}

fn get_curl_allowed_protocols(from_user: Option<bool>) -> (c_long, String) {
    let protocols = [
        ("http", c_long::from(CURLPROTO_HTTP)),
        ("https", c_long::from(CURLPROTO_HTTPS)),
        ("ftp", CURLPROTO_FTP),
        ("ftps", CURLPROTO_FTPS),
    ];
    let allowed: Vec<_> =
        protocols.into_iter().filter(|(name, _)| is_transport_allowed(name.as_bytes(), from_user)).collect();
    let names: Vec<&str> = allowed.iter().map(|&(name, _)| name).collect();
    (allowed.iter().fold(0, |bits, (_, bit)| bits | bit), names.join(","))
}

fn get_curl_http_version_opt(version_string: &[u8]) -> Option<c_long> {
    let choice = [("HTTP/1.1", c_long::from(CURL_HTTP_VERSION_1_1)), ("HTTP/2", c_long::from(CURL_HTTP_VERSION_2_0))];
    let opt = find(&choice, version_string);
    if opt.is_none() {
        warning!("unknown value given to http.version: '{}'", b(version_string));
    }
    opt
}

/// Finds the proxy in the environment, unless it is configured.
fn set_proxy(result: Easy) {
    // CURL also examines these variables as a fallback; but we need to query
    // them here in order to decide whether to prompt for missing password (cf.
    // init_curl_proxy_auth()).
    //
    // Unlike many other common environment variables, these are historically
    // lowercase only. It appears that CURL did not know this and implemented
    // only uppercase variants, which was later corrected to take both - with
    // the exception of http_proxy, which is lowercase only also in CURL. As
    // the lowercase versions are the historical quasi-standard, they take
    // precedence here, as in CURL.
    let mut curl_http_proxy = opt!(curl_http_proxy);
    if curl_http_proxy.is_none() {
        if http_auth(|c| c.protocol.as_deref() == Some(b"https")) {
            var_override(&mut curl_http_proxy, getenv("HTTPS_PROXY"));
            var_override(&mut curl_http_proxy, getenv("https_proxy"));
        } else {
            var_override(&mut curl_http_proxy, getenv("http_proxy"));
        }
        if curl_http_proxy.is_none() {
            var_override(&mut curl_http_proxy, getenv("ALL_PROXY"));
            var_override(&mut curl_http_proxy, getenv("all_proxy"));
        }
        http().options.borrow_mut().curl_http_proxy = curl_http_proxy.clone();
    }

    let Some(curl_http_proxy) = curl_http_proxy else { return };
    if curl_http_proxy.is_empty() {
        // Handle case with the empty http.proxy value here to keep
        // common code clean.
        // NB: empty option disables proxying at all.
        result.string(CURLOPT_PROXY, Some(b""));
        return;
    }

    let has_scheme = curl_http_proxy.windows(3).any(|w| w == b"://");
    let url = if has_scheme { curl_http_proxy.clone() } else { [b"http://", &curl_http_proxy[..]].concat() };
    with_credential(&http().proxy_auth, |c| c.set_from_url(&url));
    let (protocol, host, path) = {
        let c = http().proxy_auth.borrow();
        (c.protocol.clone(), c.host.clone(), c.path.clone())
    };
    let shown = b(&curl_http_proxy);

    if !set_curl_proxy_type(result, protocol.as_deref()) {
        die!("Invalid proxy URL '{}': unsupported proxy scheme '{}'", shown, b(&protocol.unwrap_or_default()));
    }
    let Some(host) = host else { die!("Invalid proxy URL '{}'", shown) };
    let mut proxy = host.clone();
    if let Some(path) = path {
        if version_num() < 0x075400 {
            die!("libcurl 7.84 or later is required to support paths in proxy URLs");
        }
        if protocol.is_none_or(|p| find(SOCKS_PROXY_TYPES, &p).is_none()) {
            die!("Invalid proxy URL '{}': only SOCKS proxies support paths", shown);
        }
        if !host.strcaseeq(b"localhost") {
            die!("Invalid proxy URL '{}': host must be localhost if a path is present", shown);
        }
        proxy.push(b'/');
        strbuf::add_percentencode(&mut proxy, &path, 0);
    }
    result.string(CURLOPT_PROXY, Some(&proxy));

    let mut options = http().options.borrow_mut();
    var_override(&mut options.curl_no_proxy, getenv("NO_PROXY"));
    var_override(&mut options.curl_no_proxy, getenv("no_proxy"));
    result.string(CURLOPT_NOPROXY, options.curl_no_proxy.as_deref());
}

fn get_curl_handle() -> Easy {
    let result = Easy::init();
    if result.is_null() {
        die!("curl_easy_init failed");
    }

    // Verify authenticity of the peer's certificate, and that the name in the
    // cert matches whom we tried to connect
    let verify = opt!(curl_ssl_verify) != 0;
    result.long(CURLOPT_SSL_VERIFYPEER, verify.into());
    result.long(CURLOPT_SSL_VERIFYHOST, if verify { 2 } else { 0 });

    // Set request use http version
    if let Some(opt) = opt!(curl_http_version).and_then(|v| get_curl_http_version_opt(&v)) {
        result.long(CURLOPT_HTTP_VERSION, opt);
    }

    result.long(CURLOPT_NETRC, CURL_NETRC_OPTIONAL as c_long);
    result.long(CURLOPT_HTTPAUTH, AUTH_ANY as c_long);

    if let Some(curl_deleg) = opt!(curl_deleg) {
        match find(CURL_DELEG_LEVELS, &curl_deleg) {
            Some(level) => result.long(CURLOPT_GSSAPI_DELEGATION, level),
            None => {
                warning!("Unknown delegation method '{}': using default", b(&curl_deleg));
            }
        }
    }

    let schannel = opt!(http_ssl_backend).as_deref() == Some(b"schannel");
    if schannel && !opt!(http_schannel_check_revoke) {
        result.long(CURLOPT_SSL_OPTIONS, CURLSSLOPT_NO_REVOKE);
    }

    if opt!(http_proactive_auth) != ProactiveAuth::None {
        init_curl_http_auth(result);
    }

    let not_empty = |v: &Vec<u8>| !v.is_empty();
    var_override(&mut http().options.borrow_mut().ssl_version, getenv("GIT_SSL_VERSION"));
    if let Some(ssl_version) = opt!(ssl_version).filter(not_empty) {
        match find(SSLVERSIONS, &ssl_version) {
            Some(version) => result.long(CURLOPT_SSLVERSION, version),
            None => {
                warning!("unsupported ssl version {}: using default", b(&ssl_version));
            }
        }
    }

    var_override(&mut http().options.borrow_mut().ssl_cipherlist, getenv("GIT_SSL_CIPHER_LIST"));
    if let Some(ssl_cipherlist) = opt!(ssl_cipherlist).filter(not_empty) {
        result.string(CURLOPT_SSL_CIPHER_LIST, Some(&ssl_cipherlist));
    }

    let set = |option, value: Str| {
        if value.is_some() {
            result.string(option, value.as_deref());
        }
    };
    set(CURLOPT_SSLCERT, opt!(ssl_cert));
    set(CURLOPT_SSLCERTTYPE, opt!(ssl_cert_type));
    let required = opt!(ssl_cert_password_required);
    set(CURLOPT_KEYPASSWD, cert_password(&http().cert_auth, opt!(ssl_cert), required));
    set(CURLOPT_SSLKEY, opt!(ssl_key));
    set(CURLOPT_SSLKEYTYPE, opt!(ssl_key_type));
    set(CURLOPT_CAPATH, opt!(ssl_capath));
    set(CURLOPT_PINNEDPUBLICKEY, opt!(ssl_pinnedkey));
    if schannel && !opt!(http_schannel_use_ssl_cainfo) {
        result.string(CURLOPT_CAINFO, None);
        result.string(CURLOPT_PROXY_CAINFO, None);
    } else {
        set(CURLOPT_CAINFO, opt!(ssl_cainfo));
        set(CURLOPT_PROXY_CAINFO, opt!(http_proxy_ssl_ca_info));
    }

    let (limit, time) = (opt!(curl_low_speed_limit), opt!(curl_low_speed_time));
    if limit > 0 && time > 0 {
        result.long(CURLOPT_LOW_SPEED_LIMIT, limit);
        result.long(CURLOPT_LOW_SPEED_TIME, time);
    }

    result.long(CURLOPT_MAXREDIRS, 20);
    result.long(CURLOPT_POSTREDIR, CURL_REDIR_POST_ALL as c_long);

    let (redirected, direct) = (get_curl_allowed_protocols(Some(false)), get_curl_allowed_protocols(None));
    if version_num() >= 0x075500 {
        result.string(CURLOPT_REDIR_PROTOCOLS_STR, Some(redirected.1.as_bytes()));
        result.string(CURLOPT_PROTOCOLS_STR, Some(direct.1.as_bytes()));
    } else {
        result.long(CURLOPT_REDIR_PROTOCOLS, redirected.0);
        result.long(CURLOPT_PROTOCOLS, direct.0);
    }

    if getenv("GIT_CURL_VERBOSE").is_some() {
        http_trace_curl_no_data();
    }
    setup_curl_trace(result);
    if getenv("GIT_TRACE_CURL_NO_DATA").is_some() {
        http().trace_curl_data.set(false);
    }
    if !git_env_bool("GIT_TRACE_REDACT", true) {
        http().trace_curl_redact.set(false);
    }

    let user_agent = opt!(user_agent);
    result.string(CURLOPT_USERAGENT, Some(user_agent.as_deref().unwrap_or_else(|| git_user_agent())));

    if opt!(curl_ftp_no_epsv) {
        result.long(CURLOPT_FTP_USE_EPSV, 0);
    }
    if opt!(curl_ssl_try) {
        result.long(CURLOPT_USE_SSL, CURLUSESSL_TRY as c_long);
    }

    set_proxy(result);
    init_curl_proxy_auth(result);

    result.long(CURLOPT_TCP_KEEPALIVE, 1);
    let (idle, interval, count) = (opt!(curl_tcp_keepidle), opt!(curl_tcp_keepintvl), opt!(curl_tcp_keepcnt));
    if idle > -1 {
        result.long(CURLOPT_TCP_KEEPIDLE, idle);
    }
    if interval > -1 {
        result.long(CURLOPT_TCP_KEEPINTVL, interval);
    }
    if count > -1 && version_num() >= 0x080900 {
        result.long(CURLOPT_TCP_KEEPCNT, count);
    }
    result
}

fn set_long_from_env(var: &mut c_long, envname: &str) {
    let Some(val) = getenv(envname) else { return };
    let val = cstr(&val);
    let mut endp = std::ptr::null_mut();
    let saved_errno = errno();
    set_errno(0);
    // SAFETY: `val` is NUL-terminated, and `endp` ends up inside of it. This
    // needs the errno of the real function, which differs between systems.
    let (tmp, used, len) = unsafe {
        let tmp = libc::strtol(val.as_ptr(), &mut endp, 10);
        (tmp, endp.offset_from(val.as_ptr()) as usize, val.count_bytes())
    };
    if errno() != 0 {
        warning_errno!("failed to parse {}", envname);
    } else if used == 0 || used < len {
        warning!("failed to parse {}", envname);
    } else {
        *var = tmp;
    }
    set_errno(saved_errno);
}

/// `struct remote` as far as requests depend on it.
#[derive(Default, Clone, Copy)]
pub struct RemoteProxy<'a> {
    pub http_proxy: Option<&'a [u8]>,
    pub http_proxy_authmethod: Option<&'a [u8]>,
}

pub fn http_init(remote: Option<&RemoteProxy<'_>>, url: Option<&[u8]>, proactive_auth: bool) {
    let h = http();
    h.http_is_verbose.set(false);
    let mut config = UrlmatchConfig {
        section: b"http".to_vec(),
        url: url.and_then(|url| url_normalize(url).ok()),
        ..UrlmatchConfig::default()
    };
    // The configuration is read without holding the options.
    let mut options = h.options.take();
    repo_config(Some(the_repository()), &mut |var, value, kvi| {
        urlmatch_config_entry(var, value, kvi, &mut config, &mut options)
    });

    if let Some(backend) = &options.http_ssl_backend {
        let name = b(backend);
        match global_sslset(backend) {
            SslSet::Ok => (),
            SslSet::UnknownBackend(names) => {
                let mut buf = Vec::new();
                addf!(buf, _("Unsupported SSL backend '{}'. Supported SSL backends:"), name);
                for n in names {
                    addf!(buf, "\n\t{}", b(&n));
                }
                die!("{}", b(&buf));
            }
            SslSet::NoBackends => {
                die!("Could not set SSL backend to '{}': cURL was built without SSL backends", name)
            }
            SslSet::TooLate => die!("Could not set SSL backend to '{}': already set", name),
        }
    }

    if !global_init() {
        die!("curl_global_init failed");
    }
    if let Some(comp) = getenv("GIT_TRACE_CURL_COMPONENTS") {
        global_trace(&comp);
    }

    let o = &mut options;
    if proactive_auth && o.http_proactive_auth == ProactiveAuth::None {
        o.http_proactive_auth = ProactiveAuth::IfCredentials;
    }
    if let Some(remote) = remote {
        var_override(&mut o.curl_http_proxy, remote.http_proxy.map(<[u8]>::to_vec));
        var_override(&mut o.http_proxy_authmethod, remote.http_proxy_authmethod.map(<[u8]>::to_vec));
    }

    let mut pragma_header = SList::default();
    o.extra_http_headers.iter().for_each(|h| pragma_header.append(h));
    pragma_header.append("Pragma: no-cache");
    h.pragma_header.replace(pragma_header);
    let mut host_resolutions = SList::default();
    o.host_resolutions.iter().for_each(|r| host_resolutions.append(r));
    h.host_resolutions.replace(host_resolutions);

    if let Some(max) = getenv("GIT_HTTP_MAX_REQUESTS") {
        o.max_requests = atoi(&max);
    }

    h.curlm.set(Multi::init().unwrap_or_else(|| die!("curl_multi_init failed")));

    if getenv("GIT_SSL_NO_VERIFY").is_some() {
        o.curl_ssl_verify = 0;
    }
    var_override(&mut o.ssl_cert, getenv("GIT_SSL_CERT"));
    var_override(&mut o.ssl_cert_type, getenv("GIT_SSL_CERT_TYPE"));
    var_override(&mut o.ssl_key, getenv("GIT_SSL_KEY"));
    var_override(&mut o.ssl_key_type, getenv("GIT_SSL_KEY_TYPE"));
    var_override(&mut o.ssl_capath, getenv("GIT_SSL_CAPATH"));
    var_override(&mut o.ssl_cainfo, getenv("GIT_SSL_CAINFO"));
    var_override(&mut o.user_agent, getenv("GIT_HTTP_USER_AGENT"));
    set_long_from_env(&mut o.curl_low_speed_limit, "GIT_HTTP_LOW_SPEED_LIMIT");
    set_long_from_env(&mut o.curl_low_speed_time, "GIT_HTTP_LOW_SPEED_TIME");
    if o.curl_ssl_verify == -1 {
        o.curl_ssl_verify = 1;
    }

    h.curl_session_count.set(0);
    if o.max_requests < 1 {
        o.max_requests = DEFAULT_MAX_REQUESTS;
    }

    var_override(&mut o.http_proxy_ssl_cert, getenv("GIT_PROXY_SSL_CERT"));
    var_override(&mut o.http_proxy_ssl_key, getenv("GIT_PROXY_SSL_KEY"));
    var_override(&mut o.http_proxy_ssl_ca_info, getenv("GIT_PROXY_SSL_CAINFO"));
    o.proxy_ssl_cert_password_required |= getenv("GIT_PROXY_SSL_CERT_PASSWORD_PROTECTED").is_some();
    o.curl_ftp_no_epsv |= getenv("GIT_CURL_FTP_NO_EPSV").is_some();

    if let Some(url) = url {
        with_credential(&h.http_auth, |c| c.set_from_url(url));
        o.ssl_cert_password_required |=
            getenv("GIT_SSL_CERT_PASSWORD_PROTECTED").is_some() && url.starts_with(b"https://");
    }

    set_long_from_env(&mut o.curl_tcp_keepidle, "GIT_TCP_KEEPIDLE");
    set_long_from_env(&mut o.curl_tcp_keepintvl, "GIT_TCP_KEEPINTVL");
    set_long_from_env(&mut o.curl_tcp_keepcnt, "GIT_TCP_KEEPCNT");
    set_long_from_env(&mut o.http_retry_after, "GIT_HTTP_RETRY_AFTER");
    set_long_from_env(&mut o.http_max_retries, "GIT_HTTP_MAX_RETRIES");
    set_long_from_env(&mut o.http_max_retry_time, "GIT_HTTP_MAX_RETRY_TIME");
    var_override(&mut o.http_retry_status_codes, getenv("GIT_HTTP_RETRY_STATUS_CODES"));

    h.options.replace(options);
    h.curl_default.set(get_curl_handle());
}

/// Overwrites a secret before its memory is released.
fn wipe_password(auth: &RefCell<Credential>) {
    if let Some(mut password) = auth.borrow_mut().password.take() {
        for c in &mut password {
            // SAFETY: a plain write that the compiler may not leave out.
            unsafe { std::ptr::write_volatile(c, 0) };
        }
    }
}

pub fn http_cleanup() {
    let h = http();
    // The slots have to stay until their handles are gone.
    let queue = h.active_queue.take();
    for slot in &queue {
        if !slot.curl.get().is_null() {
            xmulti_remove_handle(slot);
            slot.curl.replace(Easy::NULL).cleanup();
        }
    }
    drop(queue);

    let curl_default = h.curl_default.replace(Easy::NULL);
    if !curl_default.is_null() {
        curl_default.cleanup();
    }
    h.curlm.replace(Multi::NULL).cleanup();
    global_cleanup();

    h.pragma_header.take();
    h.host_resolutions.take();
    let mut o = h.options.borrow_mut();
    o.extra_http_headers.clear();
    o.host_resolutions.clear();
    o.curl_http_proxy = None;
    wipe_password(&h.proxy_auth);
    o.http_proxy_authmethod = None;
    wipe_password(&h.cert_auth);
    o.ssl_cert_password_required = false;
    wipe_password(&h.proxy_cert_auth);
    o.proxy_ssl_cert_password_required = false;
    h.cached_accept_language.take();
    o.http_retry_status_codes = None;
}

pub fn get_active_slot() -> Rc<ActiveRequestSlot> {
    let h = http();

    // Wait for a slot to open up if the queue is full
    while h.active_requests.get() >= opt!(max_requests) {
        let (_, num_transfers) = h.curlm.get().perform();
        if num_transfers < h.active_requests.get() {
            process_curl_messages();
        }
    }

    let unused = h.active_queue.borrow().iter().find(|slot| !slot.in_use.get()).cloned();
    let slot = unused.unwrap_or_else(|| {
        let slot = Rc::new(ActiveRequestSlot::new());
        h.active_queue.borrow_mut().push(slot.clone());
        slot
    });

    if slot.curl.get().is_null() {
        let curl = h.curl_default.get().dup();
        if curl.is_null() {
            die!("curl_easy_duphandle failed");
        }
        slot.curl.set(curl);
        slot.connect_handle();
        h.curl_session_count.set(h.curl_session_count.get() + 1);
    }

    h.active_requests.set(h.active_requests.get() + 1);
    slot.in_use.set(true);
    slot.results.take();
    slot.finished.take();
    slot.callback.take();

    let curl = slot.curl.get();
    {
        let mut o = h.options.borrow_mut();
        if o.curl_cookie_file.as_deref() == Some(b"-") {
            warning!("refusing to read cookies from http.cookiefile '-'");
            o.curl_cookie_file = None;
        }
        curl.string(CURLOPT_COOKIEFILE, o.curl_cookie_file.as_deref());
        if o.curl_save_cookies && o.curl_cookie_file.as_ref().is_none_or(Vec::is_empty) {
            o.curl_save_cookies = false;
            warning!("ignoring http.savecookies for empty http.cookiefile");
        }
        if o.curl_save_cookies {
            curl.string(CURLOPT_COOKIEJAR, o.curl_cookie_file.as_deref());
        }
    }
    // SAFETY: the options take lists, which live until http_cleanup() has
    // cleaned up the handle.
    unsafe {
        curl.slist(CURLOPT_HTTPHEADER, &h.pragma_header.borrow());
        curl.slist(CURLOPT_RESOLVE, &h.host_resolutions.borrow());
    }
    slot.set_errorbuffer(&h.curl_errorstr);
    curl.string(CURLOPT_CUSTOMREQUEST, None);
    slot.body.take();
    slot.writer.take();
    // SAFETY: the option takes a pointer, which may be NULL.
    unsafe { curl.pointer(CURLOPT_POSTFIELDS, std::ptr::null()) };
    curl.long(CURLOPT_POSTFIELDSIZE, -1);
    curl.long(CURLOPT_UPLOAD, 0);
    curl.long(CURLOPT_HTTPGET, 1);
    curl.long(CURLOPT_FAILONERROR, 1);
    curl.string(CURLOPT_RANGE, None);

    // Default following to off unless "ALWAYS" is configured; this gives
    // callers a sane starting point, and they can tweak for individual
    // HTTP_FOLLOW_* cases themselves.
    curl.long(CURLOPT_FOLLOWLOCATION, (http_follow_config() == HttpFollowConfig::Always).into());

    curl.long(CURLOPT_IPRESOLVE, h.git_curl_ipresolve.get());
    curl.long(CURLOPT_HTTPAUTH, h.http_auth_methods.get() as c_long);
    if http_auth(|c| c.password.is_some() || c.credential.is_some()) || curl_empty_auth_enabled() {
        init_curl_http_auth(curl);
    }
    slot
}

pub fn start_active_slot(slot: &ActiveRequestSlot) -> bool {
    let curlm = http().curlm.get();
    let curlm_result = curlm.add(slot.curl.get());
    if curlm_result != CURLM_OK && curlm_result != CURLM_CALL_MULTI_PERFORM {
        warning!("curl_multi_add_handle failed: {}", multi_strerror(curlm_result));
        closedown_active_slot(slot);
        return false;
    }

    // We know there must be something to do, since we just added
    // something.
    curlm.perform();
    true
}

/// Lets the callback of a slot use it for another request. The one who waits
/// for the slot in `run_active_slot()` then waits for that request as well.
pub fn restart_active_slot(slot: &ActiveRequestSlot) -> bool {
    let h = http();
    let set_finished = |value| {
        if let Some(finished) = &*slot.finished.borrow() {
            finished.set(value);
        }
    };
    h.active_requests.set(h.active_requests.get() + 1);
    slot.in_use.set(true);
    set_finished(false);
    let started = start_active_slot(slot);
    if !started {
        slot.in_use.set(false);
        set_finished(true);
    }
    started
}

/// `fill` starts a request if there is one to be made, and tells whether it did.
pub fn add_fill_function(fill: impl Fn() -> bool + 'static) {
    http().fill_cfg.borrow_mut().push(Rc::new(fill));
}

pub fn fill_active_slots() {
    let h = http();
    while h.active_requests.get() < opt!(max_requests) {
        let fill_cfg = h.fill_cfg.borrow().clone();
        if !fill_cfg.iter().any(|fill| fill()) {
            break;
        }
    }

    for slot in h.active_queue.borrow().iter() {
        if !slot.in_use.get() && !slot.curl.get().is_null() {
            close_session(slot);
        }
    }
}

/// Cleans up a handle that is not in use unless it is worth keeping.
fn close_session(slot: &ActiveRequestSlot) {
    let count = &http().curl_session_count;
    if count.get() > opt!(min_curl_sessions) {
        slot.curl.replace(Easy::NULL).cleanup();
        count.set(count.get() - 1);
    }
}

/// `step` is called before each step of the transfers; signals interrupt the
/// wait for the next one. It may make requests itself.
pub fn set_step_function(step: impl Fn() + 'static) {
    http().step.replace(Some(Rc::new(step)));
}

pub fn step_active_slots() {
    let step = http().step.borrow().clone();
    if let Some(step) = step {
        step();
    }
    let num_transfers = loop {
        let (curlm_result, num_transfers) = http().curlm.get().perform();
        if curlm_result != CURLM_CALL_MULTI_PERFORM {
            break num_transfers;
        }
    };
    if num_transfers < active_requests() {
        process_curl_messages();
        fill_active_slots();
    }
}

pub fn run_active_slot(slot: &ActiveRequestSlot) {
    let finished = Rc::new(Cell::new(false));
    slot.finished.replace(Some(finished.clone()));
    while !finished.get() {
        step_active_slots();
        if slot.in_use.get() {
            let curlm = http().curlm.get();
            let select_timeout = match curlm.timeout() {
                0 => continue,
                -1 => 50_000,
                ms => ms * 1000,
            };
            // It can happen that curl_multi_timeout returns a pathologically
            // long timeout when curl_multi_fdset returns no file descriptors
            // to read.
            curlm.select(|has_fds| if has_fds { select_timeout } else { select_timeout.min(50_000) });
        }
    }
    // The slot may already be in use to serve another request, whose own
    // run_active_slot() call has finished then.
    slot.finished.take();
}

fn release_active_slot(slot: &ActiveRequestSlot) {
    closedown_active_slot(slot);
    if !slot.curl.get().is_null() {
        xmulti_remove_handle(slot);
        close_session(slot);
    }
    fill_active_slots();
}

pub fn finish_all_active_slots() {
    loop {
        let slot = http().active_queue.borrow().iter().find(|slot| slot.in_use.get()).cloned();
        let Some(slot) = slot else { break };
        run_active_slot(&slot);
    }
}

// Helpers for modifying and creating URLs

fn quote_ref_url(base: &[u8], name: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    end_url_with_slash(&mut buf, base);
    for &ch in name {
        if ch.is_ascii_alphanumeric() || matches!(ch, b'/' | b'-' | b'.') {
            buf.push(ch);
        } else {
            addf!(buf, "%{:02x}", ch);
        }
    }
    buf
}

pub fn append_remote_object_url(buf: &mut Vec<u8>, url: &[u8], hex: &str, only_two_digit_prefix: bool) {
    end_url_with_slash(buf, url);
    buf.extend_from_slice(format!("objects/{}/", &hex[..2]).as_bytes());
    if !only_two_digit_prefix {
        buf.extend_from_slice(&hex.as_bytes()[2..]);
    }
}

pub fn get_remote_object_url(url: &[u8], hex: &str, only_two_digit_prefix: bool) -> Vec<u8> {
    let mut buf = Vec::new();
    append_remote_object_url(&mut buf, url, hex, only_two_digit_prefix);
    buf
}

/// `missing_target()`
pub fn missing_target(http_code: c_long, curl_result: CURLcode) -> bool {
    // file:// URL -- do we ever use one???
    curl_result == CURLE_FILE_COULDNT_READ_FILE
        // http:// and https:// URL
        || http_code == 404 && curl_result == CURLE_HTTP_RETURNED_ERROR
        // ftp:// URL
        || http_code == 550 && curl_result == CURLE_FTP_COULDNT_RETR_FILE
}

/// Normalizes results to handle CURLOPT_FAILONERROR (or lack thereof). Failing
/// http codes have their "result" converted to CURLE_HTTP_RETURNED_ERROR, and an
/// appropriate string placed in the buffer.
pub fn normalize_curl_result(result: &mut CURLcode, http_code: c_long, errorstr: &ErrorBuffer) {
    // If we see a failing http code with CURLE_OK, we have turned off
    // FAILONERROR (to keep the server's custom error response), and should
    // translate the code into failure here.
    //
    // Likewise, if we see a redirect (30x code), that means we turned off
    // redirect-following, and we should treat the result as an error.
    if *result == CURLE_OK && http_code >= 300 {
        *result = CURLE_HTTP_RETURNED_ERROR;
        // Normally curl will already have put the "reason phrase"
        // from the server into curl_errorstr; unfortunately without
        // FAILONERROR it is lost, so we can give only the numeric
        // status code.
        errorstr.set(format!("The requested URL returned error: {http_code}").as_bytes());
    }
}

fn is_retryable_http_code(code: c_long) -> bool {
    if !(400..600).contains(&code) {
        return false;
    }
    let codes = opt!(http_retry_status_codes).unwrap_or_else(|| b"429".to_vec());
    let is_separator = |c: u8| c == b',' || isspace(c);
    let mut p = c_str(&codes);
    while !p.is_empty() {
        p = skip_while(p, is_separator);
        let (value, used) = strtol(p);
        let end = &p[used..];
        if value == code && used > 0 && end.first().is_none_or(|&c| is_separator(c)) {
            return true;
        }
        p = skip_while(end, |c| !is_separator(c));
    }
    false
}

/// `HTTP_*`: the return values of `http_get_*()`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HttpResult {
    Ok = 0,
    MissingTarget = 1,
    Error = 2,
    StartFailed = 3,
    Reauth = 4,
    Noauth = 5,
    NoMatchPublicKey = 6,
    RateLimited = 7,
}

fn handle_curl_result(cell: &Cell<SlotResults>) -> HttpResult {
    let h = http();
    let mut results = cell.get();
    normalize_curl_result(&mut results.curl_result, results.http_code, &h.curl_errorstr);
    cell.set(results);
    let r = the_repository();

    if results.curl_result == CURLE_OK {
        for auth in [&h.http_auth, &h.proxy_auth, &h.cert_auth] {
            with_credential(auth, |c| c.approve(r));
        }
        return HttpResult::Ok;
    } else if results.curl_result == CURLE_SSL_CERTPROBLEM {
        // We can't tell from here whether it's a bad path, bad
        // certificate, bad password, or something else wrong
        // with the certificate.  So we reject the credential to
        // avoid caching or saving a bad password.
        with_credential(&h.cert_auth, |c| c.reject(r));
        return HttpResult::Noauth;
    } else if results.curl_result == CURLE_SSL_PINNEDPUBKEYNOTMATCH {
        return HttpResult::NoMatchPublicKey;
    } else if missing_target(results.http_code, results.curl_result) {
        return HttpResult::MissingTarget;
    } else if results.http_code == 401 {
        if http_auth(|c| c.username.is_some() && c.password.is_some() || c.authtype.is_some() && c.credential.is_some())
        {
            if http_auth(|c| c.multistage) {
                http_auth(Credential::clear_secrets);
                return HttpResult::Reauth;
            }
            with_credential(&h.http_auth, |c| c.reject(r));
            if always_auth_proactively() {
                h.options.borrow_mut().http_proactive_auth = ProactiveAuth::None;
            }
            return HttpResult::Noauth;
        }
        let auth_avail = results.auth_avail as c_ulong;
        let methods = &h.http_auth_methods;
        if opt!(curl_empty_auth) == -1 && !h.empty_auth_try_negotiate.get() && auth_avail & CURLAUTH_GSSNEGOTIATE != 0 {
            // In auto mode, give Negotiate a chance via
            // empty auth before stripping it. If it fails,
            // we will strip it on the next 401.
            h.empty_auth_try_negotiate.set(true);
        } else {
            methods.set(methods.get() & !CURLAUTH_GSSNEGOTIATE);
        }
        if auth_avail != 0 {
            methods.set(methods.get() & auth_avail);
            h.http_auth_methods_restricted.set(true);
        }
        return HttpResult::Reauth;
    } else if is_retryable_http_code(results.http_code) {
        trace2::data_intmax("http", Some(r), "http/429-retry-after", results.retry_after);
        return HttpResult::RateLimited;
    }
    if results.http_connectcode == 407 {
        with_credential(&h.proxy_auth, |c| c.reject(r));
    }
    if h.curl_errorstr.get().is_empty() {
        h.curl_errorstr.set(&easy_strerror(results.curl_result));
    }
    HttpResult::Error
}

/// Runs one slot to completion in a blocking manner, similar to how
/// `curl_easy_perform()` would work (but we don't want to use that, because we
/// do not want to intermingle calls to curl_multi and curl_easy).
pub fn run_one_slot(slot: &ActiveRequestSlot, results: &Rc<Cell<SlotResults>>) -> HttpResult {
    slot.set_results(Some(results.clone()));
    if !start_active_slot(slot) {
        http().curl_errorstr.set(b"failed to start HTTP request");
        return HttpResult::StartFailed;
    }
    run_active_slot(slot);
    handle_curl_result(results)
}

pub fn http_copy_default_headers() -> SList {
    let mut headers = SList::default();
    http().options.borrow().extra_http_headers.iter().for_each(|h| headers.append(h));
    headers
}

/// Checks for and extracts a content-type parameter. "raw" should be positioned
/// at the start of the potential parameter, with any whitespace already removed.
fn extract_param<'a>(raw: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let value =
        raw.get(..name.len()).filter(|raw| raw.strcaseeq(name.as_bytes())).and(raw[name.len()..].strip_prefix(b"="))?;
    let len = value.iter().take_while(|&&c| !isspace(c) && c != b';').count();
    Some(&value[..len])
}

/// Extracts a normalized version of the content type, with any spaces
/// suppressed, all letters lowercased, and no trailing ";" or parameters, and
/// the value of any charset parameter.
///
/// Note that we will silently remove even invalid whitespace. For example,
/// "text / plain" is specifically forbidden by RFC 2616, but "text/plain" is the
/// only reasonable output, and this keeps our code simple.
///
/// Example:
///   "TEXT/PLAIN; charset=utf-8" -> "text/plain", "utf-8"
///   "text / plain" -> "text/plain", "ISO-8859-1"
fn extract_content_type(raw: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (name, params) = match raw.iter().position(|&c| c == b';') {
        Some(i) => (&raw[..i], &raw[i + 1..]),
        None => (raw, &[][..]),
    };
    let content_type: Vec<u8> = name.iter().filter(|&&c| !isspace(c)).map(u8::to_ascii_lowercase).collect();
    let mut p = params;
    while !p.is_empty() {
        p = skip_while(p, |c| isspace(c) || c == b';');
        if let Some(charset) = extract_param(p, "charset") {
            return (content_type, charset.to_vec());
        }
        p = skip_while(p, |c| !isspace(c));
    }
    let charset = if content_type.starts_with(b"text/") { b"ISO-8859-1".to_vec() } else { Vec::new() };
    (content_type, charset)
}

fn write_accept_language(languages: &[u8]) -> Vec<u8> {
    // MAX_DECIMAL_PLACES must not be larger than 3. If it is larger than
    // that, q-value will be smaller than 0.001, the minimum q-value the
    // HTTP specification allows. See
    // https://datatracker.ietf.org/doc/html/rfc7231#section-5.3.1 for q-value.
    const MAX_DECIMAL_PLACES: usize = 3;
    const MAX_LANGUAGE_TAGS: usize = 1000;
    const MAX_ACCEPT_LANGUAGE_HEADER_SIZE: usize = 4000;

    // Split the colon-separated string of preferred languages, without
    // .codeset, @modifier and any other unnecessary parts
    let mut language_tags: Vec<Vec<u8>> = languages
        .split(|&c| c == b':')
        .map(|s| {
            let tag = s.iter().take_while(|&&c| isalnum(c) || c == b'_');
            tag.map(|&c| if c == b'_' { b'-' } else { c }).collect()
        })
        .filter(|tag: &Vec<u8>| !tag.is_empty())
        .take(MAX_LANGUAGE_TAGS - 1) // -1 for '*'
        .collect();
    let mut buf = Vec::new();
    if language_tags.is_empty() {
        return buf;
    }
    language_tags.push(b"*".to_vec());

    // compute decimal_places
    let (mut max_q, mut decimal_places) = (1, 0);
    while max_q < language_tags.len() && decimal_places <= MAX_DECIMAL_PLACES {
        decimal_places += 1;
        max_q *= 10;
    }

    let mut last_buf_len = 0;
    buf.extend_from_slice(b"Accept-Language: ");
    for (i, tag) in language_tags.iter().enumerate() {
        if i > 0 {
            buf.extend_from_slice(b", ");
        }
        buf.extend_from_slice(tag);
        if i > 0 {
            addf!(buf, ";q=0.{:0width$}", max_q - i, width = decimal_places);
        }
        if buf.len() > MAX_ACCEPT_LANGUAGE_HEADER_SIZE {
            buf.truncate(last_buf_len);
            break;
        }
        last_buf_len = buf.len();
    }
    buf
}

/// An Accept-Language header which indicates user's preferred languages.
///
/// Examples:
///   LANGUAGE= -> ""
///   LANGUAGE=ko:en -> "Accept-Language: ko, en; q=0.9, *; q=0.1"
///   LANGUAGE=ko_KR.UTF-8:sr@latin -> "Accept-Language: ko-KR, sr; q=0.9, *; q=0.1"
///   LANGUAGE=ko LANG=en_US.UTF-8 -> "Accept-Language: ko, *; q=0.1"
///   LANGUAGE= LANG=en_US.UTF-8 -> "Accept-Language: en-US, *; q=0.1"
///   LANGUAGE= LANG=C -> ""
pub fn http_get_accept_language_header() -> Option<Vec<u8>> {
    let mut cached = http().cached_accept_language.borrow_mut();
    if cached.is_none() {
        *cached = get_preferred_languages().map(|l| write_accept_language(&l)).filter(|buf| !buf.is_empty());
    }
    cached.clone()
}

fn http_opt_request_remainder(slot: &ActiveRequestSlot, pos: i64) {
    slot.setopt_str(CURLOPT_RANGE, Some(format!("{pos}-").as_bytes()));
}

/// Options for `http_get_*()`. Results are stored where asked for.
#[derive(Default)]
pub struct HttpGetOptions<'a> {
    pub no_cache: bool,
    pub initial_request: bool,
    /// Returns the content-type of the response.
    pub content_type: Option<&'a mut Vec<u8>>,
    /// If content_type above is set, returns the charset parameter from the
    /// content-type. If none is present, returns an empty string.
    pub charset: Option<&'a mut Vec<u8>>,
    /// Returns the URL we ended up at, including any redirects we followed.
    pub effective_url: Option<&'a mut Vec<u8>>,
    /// If both base_url and effective_url are set, the base URL will be munged
    /// to reflect any redirections going from the requested url to
    /// effective_url. See the definition of update_url_from_redirect for
    /// details.
    pub base_url: Option<&'a mut Vec<u8>>,
    /// Additional HTTP headers to be sent with the request.
    pub extra_headers: &'a [Vec<u8>],
    /// After a request completes, contains the Retry-After delay in seconds if
    /// the server returned a retryable status code with a Retry-After header, or
    /// -1 if no such header was present.
    pub retry_after: c_long,
    pub http_code: c_long,
}

/// `http_request()` targets
#[derive(Clone)]
enum Target {
    /// Makes a HEAD request.
    None,
    Strbuf(Rc<RefCell<Vec<u8>>>),
    File(Rc<RefCell<Stream>>),
}

/// `fwrite()` as a write function.
fn fwrite(stream: &mut Stream, data: &[u8]) -> usize {
    stream.write(data);
    if stream.error() { 0 } else { data.len() }
}

fn http_request(url: &[u8], target: &Target, options: &mut HttpGetOptions<'_>) -> HttpResult {
    let mut headers = http_copy_default_headers();
    let slot = get_active_slot();
    slot.setopt_long(CURLOPT_HTTPGET, 1);

    slot.setopt_long(CURLOPT_NOBODY, matches!(target, Target::None).into());
    match target {
        Target::None => (),
        Target::Strbuf(buffer) => {
            let buffer = buffer.clone();
            slot.set_writer(move |_, data| {
                buffer.borrow_mut().extend_from_slice(data);
                data.len()
            });
        }
        Target::File(file) => {
            // SAFETY: only asks for the position.
            let posn = unsafe { libc::lseek(file.borrow().fd(), 0, libc::SEEK_CUR) };
            let file = file.clone();
            slot.set_writer(move |_, data| fwrite(&mut file.borrow_mut(), data));
            if posn > 0 {
                http_opt_request_remainder(&slot, posn);
            }
        }
    }

    slot.collect_wwwauth();

    if let Some(accept_language) = http_get_accept_language_header() {
        headers.append(accept_language);
    }
    if options.initial_request && http_follow_config() == HttpFollowConfig::Initial {
        slot.setopt_long(CURLOPT_FOLLOWLOCATION, 1);
    }
    headers.append(if options.no_cache { "Pragma: no-cache" } else { "Pragma:" });

    // Add additional headers here
    options.extra_headers.iter().for_each(|h| headers.append(h));

    http_auth(|c| http_append_auth_header(c, &mut headers));

    slot.setopt_str(CURLOPT_URL, Some(url));
    slot.set_headers(headers);
    slot.setopt_str(CURLOPT_ACCEPT_ENCODING, Some(b""));
    slot.setopt_long(CURLOPT_FAILONERROR, 0);

    let results = Rc::new(Cell::new(SlotResults::default()));
    let ret = run_one_slot(&slot, &results);
    // A fill function may have started another request with this slot.
    if !slot.in_use() {
        slot.writer.take();
    }

    options.retry_after = results.get().retry_after;
    options.http_code = results.get().http_code;

    if let Some(content_type) = &mut options.content_type {
        let (kind, charset) = extract_content_type(&slot.getinfo_string(CURLINFO_CONTENT_TYPE));
        **content_type = kind;
        if let Some(c) = &mut options.charset {
            **c = charset;
        }
    }
    if let Some(effective_url) = &mut options.effective_url {
        **effective_url = slot.getinfo_string(CURLINFO_EFFECTIVE_URL);
    }
    ret
}

/// Updates the "base" url to a more appropriate value, as deduced by redirects
/// seen when requesting a URL starting with "url".
///
/// The "asked" parameter is a URL that we asked curl to access, and must begin
/// with "base".
///
/// The "got" parameter is the URL that curl reported to us as where we ended up.
///
/// Returns whether we updated the base url.
///
/// Our basic strategy is to compare "base" and "asked" to find the bits specific
/// to our request. We then strip those bits off of "got" to yield the new base.
/// So for example, if our base is "http://example.com/foo.git", and we ask for
/// "http://example.com/foo.git/info/refs", we might end up with
/// "https://other.example.com/foo.git/info/refs". We would want the new URL to
/// become "https://other.example.com/foo.git".
///
/// Note that this assumes a sane redirect scheme. It's entirely possible in the
/// example above to end up at a URL that does not even end in "info/refs".  In
/// such a case we die. There's not much we can do, such a scheme is unlikely to
/// represent a real git repository, and failing to rewrite the base opens
/// options for malicious redirects to do funny things.
fn update_url_from_redirect(base: &mut Vec<u8>, asked: &[u8], got: &[u8]) -> bool {
    // match_effective_url()
    if asked == got || strip_url_credential(asked).as_deref() == Some(got) {
        return false;
    }
    let Some(tail) = asked.strip_prefix(&base[..]) else {
        BUG!("update_url_from_redirect: {} is not a superset of {}", b(asked), b(base));
    };
    let Some(new_base) = got.strip_suffix(tail) else {
        die!("unable to update url base from redirection:\n  asked for: {}\n   redirect: {}", b(asked), b(got));
    };
    *base = new_base.to_vec();
    true
}

/// Computes the retry delay for a retryable HTTP response in seconds. Returns
/// `None` if configuration is invalid (delay exceeds http.maxRetryTime).
fn handle_rate_limit_retry(slot_retry_after: c_long, attempt: usize) -> Option<c_long> {
    let r = Some(the_repository());
    let (http_retry_after, http_max_retry_time) = (opt!(http_retry_after), opt!(http_max_retry_time));
    // Use the slot-specific retry_after value or configured default
    if slot_retry_after >= 0 {
        // Check if retry delay exceeds maximum allowed
        if slot_retry_after > http_max_retry_time {
            error!(
                "response requested a delay greater than http.maxRetryTime ({} > {} seconds)",
                slot_retry_after, http_max_retry_time
            );
            trace2::data_string("http", r, "http/429-error", "exceeds-max-retry-time");
            trace2::data_intmax("http", r, "http/429-requested-delay", slot_retry_after);
            return None;
        }
        return Some(slot_retry_after);
    }

    // No Retry-After header provided, use configured default
    let mut delay = http_retry_after;
    if http_retry_after > http_max_retry_time {
        error!("http.retryAfter exceeds http.maxRetryTime ({} > {} seconds)", http_retry_after, http_max_retry_time);
        trace2::data_string("http", r, "http/429-error", "config-exceeds-max-retry-time");
        return None;
    }
    trace2::data_string("http", r, "http/429-retry-source", "config-default");
    for _ in 1..attempt {
        if delay <= 0 {
            break;
        }
        if delay >= http_max_retry_time - delay {
            delay = http_max_retry_time;
            break;
        }
        delay *= 2;
    }
    Some(delay)
}

/// Waits before retrying a transient HTTP error (1-based attempt count).
/// Returns whether the caller should retry.
pub fn http_retry_wait(http_code: c_long, slot_retry_after: c_long, attempt: usize) -> bool {
    let r = Some(the_repository());
    let http_max_retries = opt!(http_max_retries);
    if http_max_retries <= 0 {
        return false;
    }
    if attempt > http_max_retries as usize {
        trace2::data_string("http", r, "http/429-error", "retries-exhausted");
        return false;
    }
    let Some(retry_delay) = handle_rate_limit_retry(slot_retry_after, attempt).filter(|&delay| delay >= 0) else {
        return false;
    };
    if retry_delay > 0 {
        if http_code == 429 {
            warning!("rate limited, waiting {} seconds before retry", retry_delay);
        } else {
            warning!("HTTP {}, waiting {} seconds before retry", http_code, retry_delay);
        }
        trace2::data_intmax("http", r, "http/retry-sleep-seconds", retry_delay);
        std::thread::sleep(std::time::Duration::from_secs(retry_delay as u64));
    }
    true
}

fn http_request_recoverable(url: &[u8], target: &Target, options: &mut HttpGetOptions<'_>) -> HttpResult {
    let mut i = 3;
    let mut attempt = 0;

    if always_auth_proactively() {
        with_credential(&http().http_auth, |c| c.fill(the_repository(), true));
    }

    let mut ret = http_request(url, target, options);
    if !matches!(ret, HttpResult::Ok | HttpResult::Reauth | HttpResult::RateLimited) {
        return ret;
    }

    let mut url = url.to_vec();
    if let (Some(effective_url), Some(base_url)) = (&options.effective_url, &mut options.base_url)
        && update_url_from_redirect(base_url, &url, effective_url)
    {
        with_credential(&http().http_auth, |c| c.set_from_url(base_url));
        url = effective_url.to_vec();
    }

    loop {
        match ret {
            HttpResult::Reauth => {
                i -= 1;
                if i == 0 {
                    break;
                }
            }
            HttpResult::RateLimited => {
                attempt += 1;
                if !http_retry_wait(options.http_code, options.retry_after, attempt) {
                    break;
                }
            }
            _ => break,
        }
        // The previous request may have put cruft into our output stream; we
        // should clear it out before making our next request.
        match target {
            Target::None => (),
            Target::Strbuf(buffer) => buffer.borrow_mut().clear(),
            Target::File(file) => {
                let mut f = file.borrow_mut();
                if !f.flush() {
                    error_errno!("unable to flush a file");
                    return HttpResult::StartFailed;
                }
                // SAFETY: plain system calls on a descriptor that we own.
                let truncated = unsafe {
                    libc::lseek(f.fd(), 0, libc::SEEK_SET);
                    libc::ftruncate(f.fd(), 0)
                };
                if truncated < 0 {
                    error_errno!("unable to truncate a file");
                    return HttpResult::StartFailed;
                }
            }
        }
        if ret == HttpResult::Reauth {
            http_reauth_prepare(true);
        }
        ret = http_request(&url, target, options);
    }

    let max_retries = opt!(http_max_retries);
    if ret == HttpResult::RateLimited
        && (max_retries <= 0 || attempt <= max_retries as usize || options.http_code != 429)
    {
        return HttpResult::Error;
    }
    ret
}

/// Requests a URL and appends the result to a buffer. If there is none, a HTTP
/// HEAD request is made instead of GET.
pub fn http_get_strbuf(url: &[u8], result: Option<&mut Vec<u8>>, options: &mut HttpGetOptions<'_>) -> HttpResult {
    let Some(result) = result else { return http_request_recoverable(url, &Target::None, options) };
    let buffer = Rc::new(RefCell::new(std::mem::take(result)));
    let ret = http_request_recoverable(url, &Target::Strbuf(buffer.clone()), options);
    *result = buffer.take();
    ret
}

/// Downloads a URL and stores the result in the given file.
///
/// If a previous interrupted download is detected (i.e. a previous temporary
/// file is still around) the download is resumed.
pub fn http_get_file(url: &[u8], filename: &[u8], options: &mut HttpGetOptions<'_>) -> HttpResult {
    let tmpfile = [filename, b".temp"].concat();
    let fd = open_once(&tmpfile, libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND, 0o666);
    if fd < 0 {
        error!("Unable to open local file {}", b(&tmpfile));
        return HttpResult::Error;
    }
    // SAFETY: a plain system call. fopen() with "a" does this as well.
    unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    let result = Rc::new(RefCell::new(Stream::from_fd(fd)));
    let ret = http_request_recoverable(url, &Target::File(result.clone()), options);
    // Nobody else has it any more: the slot has dropped its writer. This is
    // fclose(), whose result upstream ignores.
    drop(result);
    if ret == HttpResult::Ok && finalize_object_file(the_repository(), &tmpfile, filename, 0) != 0 {
        return HttpResult::Error;
    }
    ret
}

/// What [`http_fetch_ref`] found, which upstream stores in a `struct ref`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FetchedRef {
    Oid(ObjectId),
    Symref(Vec<u8>),
}

pub fn http_fetch_ref(base: &[u8], name: &[u8]) -> Option<FetchedRef> {
    let mut options = HttpGetOptions { no_cache: true, ..HttpGetOptions::default() };
    let mut buffer = Vec::new();
    if http_get_strbuf(&quote_ref_url(base, name), Some(&mut buffer), &mut options) != HttpResult::Ok {
        return None;
    }
    strbuf::rtrim(&mut buffer);
    let algo = the_repository().hash_algo();
    if buffer.len() == algo.hexsz() {
        get_oid_hex(&buffer, algo).map(FetchedRef::Oid)
    } else {
        buffer.strip_prefix(b"ref: ").map(|target| FetchedRef::Symref(c_str(target).to_vec()))
    }
}

// Helpers for fetching packs

fn fetch_pack_index(hash: &ObjectId, base_url: &[u8]) -> Option<Vec<u8>> {
    if http_is_verbose() {
        eprintf!("Getting index for pack {}\n", hash);
    }

    let mut url = Vec::new();
    end_url_with_slash(&mut url, base_url);
    addf!(url, "objects/pack/pack-{}.idx", hash);

    // Don't put this into packs/, since it's just temporary and we don't
    // want to confuse it with our local .idx files.  We'll generate our
    // own index if we choose to download the matching packfile.
    //
    // It's tempting to use xmks_tempfile() here, but it's important that
    // the file not exist, otherwise http_get_file() complains. So we
    // create a filename that should be unique, and then just register it
    // as a tempfile so that it will get cleaned up on exit.
    //
    // In theory we could hold on to the tempfile and delete these as soon
    // as we download the matching pack, but it would take a bit of
    // refactoring. Leaving them until the process ends is probably OK.
    let mut tmp = the_repository().objects().source_path().to_vec();
    addf!(tmp, "/tmp_pack_{}.idx", hash);
    drop(gitcore::tempfile::register_tempfile(&tmp));

    if http_get_file(&url, &tmp, &mut HttpGetOptions::default()) != HttpResult::Ok {
        error!("Unable to get pack index {}", b(&url));
        return None;
    }
    Some(tmp)
}

fn fetch_and_setup_pack_index(packs: &mut PackfileList, hash: &ObjectId, base_url: &[u8]) -> i32 {
    // If we already have the pack locally, no need to fetch its index or
    // even add it to list; we already have all of its objects.
    let r = the_repository();
    if repo_packs(r).iter().any(|p| p.hash.get() == *hash) {
        return 0;
    }
    let Some(tmp_idx) = fetch_pack_index(hash, base_url) else { return -1 };
    // parse_pack_index() already issued error message
    let Some(new_pack) = PackedGit::parse_pack_index(r, hash, &tmp_idx) else { return -1 };
    let ret = new_pack.verify_pack_index();
    new_pack.close_pack_index();
    if ret != 0 {
        return -1;
    }
    packs.prepend(new_pack);
    0
}

pub fn http_get_info_packs(base_url: &[u8], packs: &mut PackfileList) -> HttpResult {
    let mut url = Vec::new();
    end_url_with_slash(&mut url, base_url);
    url.extend_from_slice(b"objects/info/packs");

    let mut options = HttpGetOptions { no_cache: true, ..HttpGetOptions::default() };
    let mut buf = Vec::new();
    let ret = http_get_strbuf(&url, Some(&mut buf), &mut options);
    if ret != HttpResult::Ok {
        return ret;
    }
    for line in c_str(&buf).split(|&c| c == b'\n') {
        if let Some(name) = line.strip_prefix(b"P pack-")
            && let Some((oid, b".pack")) = parse_oid_hex(name, the_repository().hash_algo())
        {
            fetch_and_setup_pack_index(packs, &oid, base_url);
        }
    }
    ret
}

/// `struct http_pack_request`
pub struct HttpPackRequest {
    pub url: Vec<u8>,
    /// index-pack command to run; by default `index-pack --stdin`.
    pub index_pack_args: Option<Vec<Vec<u8>>>,
    pub preserve_index_pack_stdout: bool,
    packfile: Rc<RefCell<Option<Stream>>>,
    pub tmpfile: Vec<u8>,
    pub slot: Option<Rc<ActiveRequestSlot>>,
}

/// `release_http_pack_request()` is dropping it.
impl Drop for HttpPackRequest {
    fn drop(&mut self) {
        self.packfile.take();
    }
}

impl HttpPackRequest {
    /// `new_http_pack_request()`
    pub fn new(packed_git_hash: &ObjectId, base_url: &[u8]) -> Option<HttpPackRequest> {
        let mut url = Vec::new();
        end_url_with_slash(&mut url, base_url);
        addf!(url, "objects/pack/pack-{}.pack", packed_git_hash);
        HttpPackRequest::new_direct(packed_git_hash, url)
    }

    /// `new_direct_http_pack_request()`
    pub fn new_direct(packed_git_hash: &ObjectId, url: Vec<u8>) -> Option<HttpPackRequest> {
        let mut tmpfile = odb_pack_name(the_repository(), packed_git_hash, "pack");
        tmpfile.extend_from_slice(b".temp");
        // Upstream closes and reopens a file that it has created, for the sake
        // of Windows. The loop also handles others that remove the file.
        let fd = loop {
            let fd = open(&tmpfile, libc::O_RDWR, 0);
            if fd >= 0 || errno() != libc::ENOENT {
                break fd;
            }
            let fd = open(&tmpfile, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o666);
            if fd >= 0 {
                close(fd);
                continue;
            }
            if errno() != libc::EEXIST {
                break fd;
            }
        };
        if fd < 0 {
            error_errno!("unable to open local file {} for pack", b(&tmpfile));
            return None;
        }
        // SAFETY: a plain system call on a descriptor that we own.
        let prev_posn = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        if prev_posn < 0 {
            error_errno!("unable to seek local file {} for pack", b(&tmpfile));
            close(fd);
            return None;
        }
        let packfile = Rc::new(RefCell::new(Some(Stream::from_fd(fd))));

        let slot = get_active_slot();
        let file = packfile.clone();
        slot.set_writer(move |_, data| file.borrow_mut().as_mut().map_or(0, |f| fwrite(f, data)));
        slot.setopt_str(CURLOPT_URL, Some(&url));
        slot.set_headers(object_request_headers());

        if prev_posn > 0 {
            if http_is_verbose() {
                eprintf!("Resuming fetch of pack {} at byte {}\n", packed_git_hash, prev_posn);
            }
            http_opt_request_remainder(&slot, prev_posn);
        }
        Some(HttpPackRequest {
            url,
            index_pack_args: None,
            preserve_index_pack_stdout: false,
            packfile,
            tmpfile,
            slot: Some(slot),
        })
    }

    /// `finish_http_pack_request()`
    pub fn finish(&mut self) -> i32 {
        let Some(packfile) = self.packfile.take() else { BUG!("pack request finished twice") };
        // Another downloader may unlink the staging path while we index it.
        // SAFETY: a plain system call on a descriptor that we own.
        let tmpfile_fd = unsafe { libc::dup(packfile.fd()) };
        if tmpfile_fd < 0 {
            die_errno!("dup failed");
        }
        packfile.close();
        // SAFETY: as above.
        if unsafe { libc::lseek(tmpfile_fd, 0, libc::SEEK_SET) } < 0 {
            die_errno!("unable to seek local file {} for pack", b(&self.tmpfile));
        }

        let mut ip = ChildProcess::new();
        ip.git_cmd = true;
        ip.in_ = tmpfile_fd;
        match &self.index_pack_args {
            Some(args) => ip.args(args),
            None => ip.args(["index-pack", "--stdin"]),
        };
        if self.preserve_index_pack_stdout {
            ip.out = 0;
        } else {
            ip.no_stdout = true;
        }
        let ret = if run_command(&mut ip) != 0 { -1 } else { 0 };
        unlink(&self.tmpfile);
        ret
    }
}

/// Removes the pack from the given list, and makes it part of the object
/// database.
///
/// This is a convenience function for users that have obtained a list of packs
/// from http_get_info_packs() and have chosen a specific pack to fetch.
pub fn http_install_packfile(p: &'static PackedGit, list_to_remove_from: &mut PackfileList) {
    list_to_remove_from.remove(p);
    the_repository().objects().source().files().dirs()[0].packed.add_pack(p);
}

// Helpers for fetching objects (loose)

/// The part of `struct http_object_request` that receives the data.
struct ObjectSink {
    localfile: i32,
    c: Option<HashCtx>,
    stream: GitZstream,
    zret: i32,
}

impl ObjectSink {
    /// `fwrite_sha1_file()`. The slot is not known while an earlier download is
    /// read.
    fn write(&mut self, slot: Option<&ActiveRequestSlot>, data: &[u8]) -> usize {
        if let Some(slot) = slot {
            match slot.getinfo_long(CURLINFO_RESPONSE_CODE) {
                Ok(code) => slot.http_code.set(code),
                Err(c) => BUG!("curl_easy_getinfo for HTTP code failed: {}", b(&easy_strerror(c))),
            }
            if slot.http_code.get() >= 300 {
                return data.len();
            }
        }

        let mut posn = 0;
        while posn < data.len() {
            let retval = xwrite(self.localfile, &data[posn..]);
            if retval < 0 {
                return posn;
            }
            posn += retval as usize;
        }

        let mut expn = [0; 4096];
        let mut input = data;
        loop {
            let io = self.stream.inflate(input, &mut expn, Z_SYNC_FLUSH);
            input = &input[io.consumed..];
            self.zret = io.status;
            if let Some(c) = &mut self.c {
                c.update(&expn[..io.produced]);
            }
            if input.is_empty() || self.zret != Z_OK {
                return data.len();
            }
        }
    }
}

/// `struct http_object_request`
pub struct HttpObjectRequest {
    pub url: Vec<u8>,
    pub tmpfile: Vec<u8>,
    pub curl_result: CURLcode,
    pub errorstr: Rc<ErrorBuffer>,
    pub http_code: c_long,
    pub oid: ObjectId,
    pub real_oid: ObjectId,
    pub rename: i32,
    pub slot: Option<Rc<ActiveRequestSlot>>,
    sink: Rc<RefCell<ObjectSink>>,
}

impl HttpObjectRequest {
    /// `new_http_object_request()`
    pub fn new(base_url: &[u8], oid: &ObjectId) -> Option<HttpObjectRequest> {
        let r = the_repository();
        let filename = loose_path(r.objects().source_path(), oid);
        let tmpfile = [&filename[..], b".temp"].concat();
        let prevfile = [&filename[..], b".prev"].concat();
        unlink_or_warn(&prevfile);
        rename(&tmpfile, &prevfile);
        unlink_or_warn(&tmpfile);

        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        let mut localfile = open(&tmpfile, flags, 0o666);
        // This could have failed due to the "lazy directory creation";
        // try to mkdir the last path component.
        if localfile < 0 && errno() == libc::ENOENT {
            if let Some(slash) = tmpfile.iter().rposition(|&c| c == b'/') {
                mkdir(&tmpfile[..slash], 0o777);
            }
            localfile = open(&tmpfile, flags, 0o666);
        }
        if localfile < 0 {
            error_errno!("Couldn't create temporary file {}", b(&tmpfile));
            return None;
        }

        let new_hash = || Some(HashCtx::new(r.hash_algo()));
        let mut sink = ObjectSink { localfile, c: new_hash(), stream: GitZstream::inflate_init(), zret: 0 };
        let url = get_remote_object_url(base_url, &oid.to_string(), false);

        // If a previous temp file is present, process what was already
        // fetched.
        let mut prev_read = 0;
        let mut prev_posn: i64 = 0;
        let prevlocal = open(&prevfile, libc::O_RDONLY, 0);
        if prevlocal != -1 {
            let mut prev_buf = [0; PREV_BUF_SIZE];
            loop {
                prev_read = xread(prevlocal, &mut prev_buf);
                if prev_read > 0 {
                    if sink.write(None, &prev_buf[..prev_read as usize]) == prev_read as usize {
                        prev_posn += prev_read as i64;
                    } else {
                        prev_read = -1;
                    }
                }
                if prev_read <= 0 {
                    break;
                }
            }
            close(prevlocal);
        }
        unlink_or_warn(&prevfile);

        // Reset inflate/SHA1 if there was an error reading the previous temp
        // file; also rewind to the beginning of the local file.
        if prev_read == -1 {
            sink.stream.inflate_end();
            sink.stream = GitZstream::inflate_init();
            sink.c = new_hash();
            if prev_posn > 0 {
                prev_posn = 0;
                // SAFETY: plain system calls on a descriptor that we own.
                let truncated = unsafe {
                    libc::lseek(localfile, 0, libc::SEEK_SET);
                    libc::ftruncate(localfile, 0)
                };
                if truncated < 0 {
                    error_errno!("Couldn't truncate temporary file {}", b(&tmpfile));
                    // Upstream loses the descriptor here.
                    close(localfile);
                    return None;
                }
            }
        }

        let sink = Rc::new(RefCell::new(sink));
        let errorstr = Rc::new(ErrorBuffer::default());
        let slot = get_active_slot();
        slot.setopt_long(CURLOPT_FAILONERROR, 0);
        let writer = sink.clone();
        slot.set_writer(move |slot, data| writer.borrow_mut().write(Some(slot), data));
        slot.set_errorbuffer(&errorstr);
        slot.setopt_str(CURLOPT_URL, Some(&url));
        slot.set_headers(object_request_headers());

        // If we have successfully processed data from a previous fetch
        // attempt, only fetch the data we don't already have.
        if prev_posn > 0 {
            if http_is_verbose() {
                eprintf!("Resuming fetch of object {} at byte {}\n", oid, prev_posn);
            }
            http_opt_request_remainder(&slot, prev_posn);
        }

        Some(HttpObjectRequest {
            url,
            tmpfile,
            curl_result: CURLE_OK,
            errorstr,
            http_code: 0,
            oid: *oid,
            real_oid: r.hash_algo().null_oid(),
            rename: 0,
            slot: Some(slot),
            sink,
        })
    }

    /// The last result of zlib.
    pub fn zret(&self) -> i32 {
        self.sink.borrow().zret
    }

    /// `freq->localfile`: -1 once it is closed.
    pub fn localfile(&self) -> i32 {
        self.sink.borrow().localfile
    }

    fn close_localfile(&self) {
        let localfile = std::mem::replace(&mut self.sink.borrow_mut().localfile, -1);
        if localfile != -1 {
            close(localfile);
        }
    }

    /// `process_http_object_request()`
    pub fn process(&mut self) {
        if let Some(slot) = self.slot.take() {
            self.curl_result = slot.curl_result.get();
            self.http_code = slot.http_code.get();
        }
    }

    /// `finish_http_object_request()`
    pub fn finish(&mut self) -> i32 {
        self.close_localfile();
        self.process();

        if self.http_code == 416 {
            warning!("requested range invalid; we may already have all the data.");
        } else if self.curl_result != CURLE_OK {
            if stat(&self.tmpfile).is_some_and(|st| st.st_size == 0) {
                unlink_or_warn(&self.tmpfile);
            }
            return -1;
        }

        if let Some(c) = self.sink.borrow_mut().c.take() {
            self.real_oid = c.finish();
        }
        if self.zret() != Z_STREAM_END || self.oid != self.real_oid {
            unlink_or_warn(&self.tmpfile);
            return -1;
        }
        let r = the_repository();
        let filename = loose_path(r.objects().source_path(), &self.oid);
        self.rename = finalize_object_file(r, &self.tmpfile, &filename, 0);
        self.rename
    }

    /// `abort_http_object_request()`
    pub fn abort(self) {
        unlink_or_warn(&self.tmpfile);
        self.release();
    }

    /// `release_http_object_request()`
    pub fn release(mut self) {
        self.close_localfile();
        if let Some(slot) = self.slot.take() {
            slot.callback.take();
            release_active_slot(&slot);
        }
        self.sink.borrow_mut().stream.inflate_end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets() {
        let header = |s: &str| {
            let mut buf = s.as_bytes().to_vec();
            redact_sensitive_header(&mut buf, 0);
            String::from_utf8(buf).unwrap()
        };
        assert_eq!(header("Authorization: Basic abc def\r\n"), "Authorization: Basic <redacted>");
        assert_eq!(header("proxy-authorization:Bearer"), "proxy-authorization:Bearer <redacted>");
        assert_eq!(header("Cookie: a=b; c; d=e=f; "), "Cookie: a=<redacted>; c=<redacted>; d=<redacted>; =<redacted>");
        assert_eq!(header("Accept: x\r\n"), "Accept: x\r\n");

        // HTTP/2, in the forms of different versions of libcurl
        let info = |s: &str| {
            let mut buf = s.as_bytes().to_vec();
            redact_sensitive_info_header(&mut buf);
            String::from_utf8(buf).unwrap()
        };
        for prefix in ["h2h3 [", "h2 [", "[HTTP/2] [12] ["] {
            let redacted = format!("{prefix}authorization: Basic <redacted>]");
            assert_eq!(info(&format!("{prefix}authorization: Basic abc]\n")), redacted);
            assert_eq!(info(&format!("{prefix}accept: abc]\n")), format!("{prefix}accept: abc]\n"));
        }
        assert_eq!(info("[HTTP/2] [x] [authorization: Basic abc]"), "[HTTP/2] [x] [authorization: Basic abc]");
    }

    #[test]
    fn content_types() {
        let both = |raw: &str| {
            let (kind, charset) = extract_content_type(raw.as_bytes());
            (String::from_utf8(kind).unwrap(), String::from_utf8(charset).unwrap())
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(both("TEXT/PLAIN; charset=utf-8"), pair("text/plain", "utf-8"));
        assert_eq!(both("text / plain"), pair("text/plain", "ISO-8859-1"));
        assert_eq!(both("a/b;x=y; Charset=z;w"), pair("a/b", "z"));
        assert_eq!(both("a/b;charset"), pair("a/b", ""));
        assert_eq!(both(""), pair("", ""));
    }

    #[test]
    fn follows_redirections() {
        let mut base = b"http://a/repo.git/".to_vec();
        assert!(!update_url_from_redirect(&mut base, b"http://a/repo.git/info/refs", b"http://a/repo.git/info/refs"));
        assert!(update_url_from_redirect(&mut base, b"http://a/repo.git/info/refs", b"https://b/x/info/refs"));
        assert_eq!(base, b"https://b/x/");
        // libcurl reports the URL without the login.
        let mut base = b"http://u:p@a/".to_vec();
        assert!(!update_url_from_redirect(&mut base, b"http://u:p@a/info/refs", b"http://a/info/refs"));
    }

    #[test]
    fn quotes_names_of_refs() {
        assert_eq!(quote_ref_url(b"http://a", b"refs/heads/x y%\xe4"), b"http://a/refs/heads/x%20y%25%e4");
        assert_eq!(get_remote_object_url(b"http://a/", "0123", false), b"http://a/objects/01/23");
        assert_eq!(get_remote_object_url(b"http://a/", "0123", true), b"http://a/objects/01/");
    }
}
