//! The part of the interface of libcurl that http.c uses, in a safe form.
//!
//! `curl-sys` only knows what cargo needs. Functions that are newer than the
//! oldest libcurl that upstream supports are looked up when the program runs,
//! which takes the place of the checks in git-curl-compat.h.

use curl_sys::*;
use gitcore::usage::b;
use gitcore::wrapper::cstr;
use gitcore::{BUG, die};
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::ptr::{null, null_mut};

pub const CURLOPT_PROTOCOLS_STR: CURLoption = 10318;
pub const CURLOPT_REDIR_PROTOCOLS_STR: CURLoption = 10319;
pub const CURLOPT_TCP_KEEPCNT: CURLoption = 326;
pub const CURLOPT_XOAUTH2_BEARER: CURLoption = 10220;
pub const CURLOPT_LOGIN_OPTIONS: CURLoption = 10224;
/// 8.13.0
pub const CURLOPT_UPLOAD_FLAGS: CURLoption = 327;
pub const CURLULFLAG_DRAFT: c_long = 1 << 2;
pub const CURLINFO_RETRY_AFTER: CURLINFO = 0x60_0000 + 57;
pub const CURLPROXY_HTTPS: c_long = 2;
pub const CURLPROTO_FTP: c_long = 1 << 2;
pub const CURLPROTO_FTPS: c_long = 1 << 3;
const CURLH_HEADER: c_uint = 1;
const CURLHE_OK: c_int = 0;
const CURLUPART_URL: c_int = 0;
const CURLUPART_USER: c_int = 2;
const CURLUPART_PASSWORD: c_int = 3;

#[repr(C)]
struct CurlSslBackend {
    id: c_int,
    name: *const c_char,
}

#[repr(C)]
struct CurlHeader {
    name: *mut c_char,
    value: *mut c_char,
    amount: usize,
    index: usize,
    origin: c_uint,
    anchor: *mut c_void,
}

type EasyHeader = unsafe extern "C" fn(*mut CURL, *const c_char, usize, c_uint, c_int, *mut *mut CurlHeader) -> c_int;
type GlobalTrace = unsafe extern "C" fn(*const c_char) -> CURLcode;

unsafe extern "C" {
    fn curl_global_sslset(id: c_int, name: *const c_char, avail: *mut *const *const CurlSslBackend) -> c_int;
    // 7.62.0
    fn curl_url() -> *mut c_void;
    fn curl_url_set(url: *mut c_void, what: c_int, part: *const c_char, flags: c_uint) -> c_int;
    fn curl_url_get(url: *mut c_void, what: c_int, part: *mut *mut c_char, flags: c_uint) -> c_int;
    fn curl_url_cleanup(url: *mut c_void);
}

/// A function of libcurl that may be missing.
fn lookup(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: `name` is NUL-terminated.
    let f = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!f.is_null()).then_some(f)
}

/// Copies a string of libcurl, which may be NULL.
fn copy(s: *const c_char) -> Option<Vec<u8>> {
    // SAFETY: libcurl hands out NUL-terminated strings, valid until the next
    // call for the same object.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_bytes().to_vec())
}

pub fn version_num() -> u32 {
    // SAFETY: libcurl returns a pointer to static data.
    unsafe { (*curl_version_info(CURLVERSION_FIRST)).version_num }
}

pub fn easy_strerror(code: CURLcode) -> Vec<u8> {
    // SAFETY: any code has a static string.
    copy(unsafe { curl_easy_strerror(code) }).unwrap_or_default()
}

pub fn global_init() -> bool {
    // SAFETY: called before anything else uses libcurl.
    unsafe { curl_global_init(CURL_GLOBAL_ALL) == CURLE_OK }
}

pub fn global_cleanup() {
    // SAFETY: http_cleanup() has released all handles.
    unsafe { curl_global_cleanup() }
}

/// `curl_global_trace()`, added in 8.3.0.
pub fn global_trace(components: &[u8]) {
    if let Some(f) = lookup(c"curl_global_trace") {
        // SAFETY: the symbol has this type in every version that has it.
        let f: GlobalTrace = unsafe { std::mem::transmute(f) };
        // SAFETY: the string is only read during the call.
        unsafe { f(cstr(components).as_ptr()) };
    }
}

pub enum SslSet {
    Ok,
    UnknownBackend(Vec<Vec<u8>>),
    TooLate,
    NoBackends,
}

pub fn global_sslset(name: &[u8]) -> SslSet {
    let mut backends = null();
    // SAFETY: libcurl reads the name and points to its static list.
    match unsafe { curl_global_sslset(-1, cstr(name).as_ptr(), &mut backends) } {
        0 => SslSet::Ok,
        1 => {
            let mut names = Vec::new();
            let mut i = 0;
            // SAFETY: the list ends with a NULL pointer.
            while let Some(backend) = unsafe { (*backends.add(i)).as_ref() } {
                names.extend(copy(backend.name));
                i += 1;
            }
            SslSet::UnknownBackend(names)
        }
        2 => SslSet::TooLate,
        _ => SslSet::NoBackends,
    }
}

/// Whether libcurl can parse the date.
pub fn is_date(date: &[u8]) -> bool {
    // SAFETY: the string is only read, and the second argument is unused.
    unsafe { curl_getdate(cstr(date).as_ptr(), null()) != -1 }
}

/// The URL without its user name and password, as libcurl would write it.
pub fn strip_url_credential(url: &[u8]) -> Option<Vec<u8>> {
    // SAFETY: the handle is released once, and so is the result, which is
    // copied before.
    unsafe {
        let handle = curl_url();
        if handle.is_null() {
            return None;
        }
        let mut ret = null_mut();
        if curl_url_set(handle, CURLUPART_URL, cstr(url).as_ptr(), 0) == 0 {
            curl_url_set(handle, CURLUPART_USER, null(), 0);
            curl_url_set(handle, CURLUPART_PASSWORD, null(), 0);
            curl_url_get(handle, CURLUPART_URL, &mut ret, 0);
        }
        curl_url_cleanup(handle);
        let stripped = copy(ret);
        curl_free(ret.cast());
        stripped
    }
}

/// An owned `struct curl_slist`.
pub struct SList(*mut curl_slist);

impl Default for SList {
    fn default() -> SList {
        SList(null_mut())
    }
}

impl SList {
    pub fn append(&mut self, s: impl AsRef<[u8]>) {
        // SAFETY: libcurl copies the string.
        let list = unsafe { curl_slist_append(self.0, cstr(s.as_ref()).as_ptr()) };
        if list.is_null() {
            die!("Out of memory, curl_slist_append failed");
        }
        self.0 = list;
    }
}

impl Drop for SList {
    fn drop(&mut self) {
        // SAFETY: we own the list. NULL is an empty one.
        unsafe { curl_slist_free_all(self.0) }
    }
}

/// `CURL *`, which may be NULL. Whoever keeps it decides when to clean it up;
/// all of them live in http.rs. Values that libcurl does not copy have to
/// outlive the handle or be replaced before they go away, which is up to the
/// `unsafe` functions' callers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Easy(pub *mut CURL);

impl Easy {
    pub const NULL: Easy = Easy(null_mut());

    pub fn init() -> Easy {
        // SAFETY: curl_global_init() has been called.
        Easy(unsafe { curl_easy_init() })
    }

    pub fn is_null(self) -> bool {
        self.0.is_null()
    }

    fn handle(self) -> *mut CURL {
        if self.0.is_null() {
            BUG!("use of a curl handle that has been cleaned up");
        }
        self.0
    }

    pub fn dup(self) -> Easy {
        // SAFETY: the handle is valid.
        Easy(unsafe { curl_easy_duphandle(self.handle()) })
    }

    pub fn cleanup(self) {
        // SAFETY: http.rs cleans up each handle once and forgets it.
        unsafe { curl_easy_cleanup(self.handle()) }
    }

    pub fn perform(self) -> CURLcode {
        // SAFETY: the handle is valid and not part of a multi handle. Without a
        // CURLOPT_WRITEFUNCTION the output is in the buffer of C's stdout.
        unsafe {
            let result = curl_easy_perform(self.handle());
            libc::fflush(null_mut());
            result
        }
    }

    /// `curl_easy_escape()`
    pub fn escape(self, s: &[u8]) -> Option<Vec<u8>> {
        // SAFETY: the string is only read, and the result is released once.
        unsafe {
            let escaped = curl_easy_escape(self.handle(), cstr(s).as_ptr(), 0);
            let copied = copy(escaped);
            curl_free(escaped.cast());
            copied
        }
    }

    /// Sets an option that takes a `long`.
    pub fn long(self, option: CURLoption, value: c_long) {
        if option >= CURLOPTTYPE_OBJECTPOINT {
            BUG!("curl option {} does not take a number", option);
        }
        // SAFETY: options of this range take a long.
        unsafe { curl_easy_setopt(self.handle(), option, value) };
    }

    /// Sets an option that takes a `curl_off_t`.
    pub fn off_t(self, option: CURLoption, value: i64) {
        if !(CURLOPTTYPE_OFF_T..CURLOPTTYPE_OFF_T + 10000).contains(&option) {
            BUG!("curl option {} does not take an offset", option);
        }
        // SAFETY: options of this range take a curl_off_t, which has 64 bits.
        unsafe { curl_easy_setopt(self.handle(), option, value) };
    }

    /// Sets an option that takes a string, which libcurl copies.
    pub fn string(self, option: CURLoption, value: Option<&[u8]>) {
        const STRINGS: &[CURLoption] = &[
            CURLOPT_URL,
            CURLOPT_PROXY,
            CURLOPT_NOPROXY,
            CURLOPT_USERPWD,
            CURLOPT_USERNAME,
            CURLOPT_PASSWORD,
            CURLOPT_PROXYUSERNAME,
            CURLOPT_PROXYPASSWORD,
            CURLOPT_RANGE,
            CURLOPT_USERAGENT,
            CURLOPT_COOKIEFILE,
            CURLOPT_COOKIEJAR,
            CURLOPT_CUSTOMREQUEST,
            CURLOPT_ACCEPT_ENCODING,
            CURLOPT_SSL_CIPHER_LIST,
            CURLOPT_SSLCERT,
            CURLOPT_SSLCERTTYPE,
            CURLOPT_SSLKEY,
            CURLOPT_SSLKEYTYPE,
            CURLOPT_KEYPASSWD,
            CURLOPT_CAPATH,
            CURLOPT_CAINFO,
            CURLOPT_PINNEDPUBLICKEY,
            CURLOPT_PROXY_SSLCERT,
            CURLOPT_PROXY_SSLKEY,
            CURLOPT_PROXY_KEYPASSWD,
            CURLOPT_PROXY_CAINFO,
            CURLOPT_PROTOCOLS_STR,
            CURLOPT_REDIR_PROTOCOLS_STR,
            CURLOPT_XOAUTH2_BEARER,
            CURLOPT_LOGIN_OPTIONS,
        ];
        if !STRINGS.contains(&option) {
            BUG!("curl option {} is not known to take a string", option);
        }
        let value = value.map(cstr);
        let p = value.as_ref().map_or(null(), |v| v.as_ptr());
        // SAFETY: the options above take a string or NULL, and libcurl copies
        // the string.
        unsafe { curl_easy_setopt(self.handle(), option, p) };
    }

    /// Sets an option that takes a list.
    ///
    /// # Safety
    /// The option must take a `struct curl_slist *`, and the list must live
    /// until the option is set again or the handle is cleaned up.
    pub unsafe fn slist(self, option: CURLoption, list: &SList) {
        // SAFETY: guaranteed by the caller.
        unsafe { curl_easy_setopt(self.handle(), option, list.0) };
    }

    /// Sets an option that takes a pointer or a function.
    ///
    /// # Safety
    /// The option must take a pointer of this kind, and what it points to must
    /// live until the option is set again or the handle is cleaned up.
    pub unsafe fn pointer(self, option: CURLoption, p: *const c_void) {
        // SAFETY: guaranteed by the caller.
        unsafe { curl_easy_setopt(self.handle(), option, p) };
    }

    // libcurl refuses to tell something about NULL, which is what is left of a
    // slot whose handle was cleaned up because of http.minSessions.

    pub fn getinfo_long(self, info: CURLINFO) -> Result<c_long, CURLcode> {
        if info & CURLINFO_TYPEMASK != CURLINFO_LONG {
            BUG!("curl info {} is not a number", info);
        }
        let mut value: c_long = 0;
        // SAFETY: infos of this type store a long.
        match unsafe { curl_easy_getinfo(self.0, info, &mut value as *mut c_long) } {
            CURLE_OK => Ok(value),
            err => Err(err),
        }
    }

    /// The value of a Retry-After header in seconds, 0 without one.
    pub fn getinfo_retry_after(self) -> Option<i64> {
        let mut value: i64 = 0;
        // SAFETY: this info stores a curl_off_t; older versions refuse it.
        let ret = unsafe { curl_easy_getinfo(self.0, CURLINFO_RETRY_AFTER, &mut value as *mut i64) };
        (ret == CURLE_OK).then_some(value)
    }

    pub fn getinfo_string(self, info: CURLINFO) -> Option<Vec<u8>> {
        if info & CURLINFO_TYPEMASK != CURLINFO_STRING {
            BUG!("curl info {} is not a string", info);
        }
        let mut value: *const c_char = null();
        // SAFETY: infos of this type store a pointer to a string.
        let ret = unsafe { curl_easy_getinfo(self.0, info, &mut value as *mut *const c_char) };
        if ret == CURLE_OK { copy(value) } else { None }
    }

    /// The last header of the response with this name. Needs libcurl 7.84.0,
    /// which enabled `curl_easy_header()` by default.
    pub fn last_header(self, name: &CStr) -> Option<Vec<u8>> {
        if version_num() < 0x075400 {
            return None;
        }
        // SAFETY: the symbol has this type in every version that has it.
        let f: EasyHeader = unsafe { std::mem::transmute(lookup(c"curl_easy_header")?) };
        let mut hdr = null_mut();
        // SAFETY: on success, `hdr` points to a header that is valid until the
        // next call for this handle.
        unsafe {
            if f(self.handle(), name.as_ptr(), 0, CURLH_HEADER, -1, &mut hdr) != CURLHE_OK {
                return None;
            }
            let amount = (*hdr).amount;
            if amount > 1 && f(self.handle(), name.as_ptr(), amount - 1, CURLH_HEADER, -1, &mut hdr) != CURLHE_OK {
                return None;
            }
            copy((*hdr).value)
        }
    }
}

/// `CURLM *`, which may be NULL.
#[derive(Clone, Copy)]
pub struct Multi(*mut CURLM);

pub enum Message {
    Done(Easy, CURLcode),
    Unknown(i32),
}

impl Multi {
    pub const NULL: Multi = Multi(null_mut());

    pub fn init() -> Option<Multi> {
        // SAFETY: curl_global_init() has been called.
        let m = unsafe { curl_multi_init() };
        (!m.is_null()).then_some(Multi(m))
    }

    pub fn cleanup(self) {
        // SAFETY: http_cleanup() has removed all easy handles.
        unsafe { curl_multi_cleanup(self.0) };
    }

    pub fn add(self, curl: Easy) -> CURLMcode {
        // SAFETY: both handles are valid.
        unsafe { curl_multi_add_handle(self.0, curl.handle()) }
    }

    pub fn remove(self, curl: Easy) {
        // SAFETY: both handles are valid; removing one twice does nothing.
        unsafe { curl_multi_remove_handle(self.0, curl.handle()) };
    }

    /// The number of transfers that are still running.
    pub fn perform(self) -> (CURLMcode, i32) {
        let mut running: c_int = 0;
        // SAFETY: the handle is valid, as is all that the callbacks get.
        let ret = unsafe { curl_multi_perform(self.0, &mut running) };
        (ret, running)
    }

    pub fn info_read(self) -> Option<Message> {
        let mut num: c_int = 0;
        // SAFETY: the message is valid until the next call. `data` is a union
        // of a pointer and a CURLcode, which finished transfers use.
        unsafe {
            let msg = curl_multi_info_read(self.0, &mut num).as_ref()?;
            Some(match msg.msg {
                CURLMSG_DONE => Message::Done(Easy(msg.easy_handle), *std::ptr::from_ref(&msg.data).cast::<CURLcode>()),
                other => Message::Unknown(other as i32),
            })
        }
    }

    pub fn timeout(self) -> c_long {
        let mut ms: c_long = -1;
        // SAFETY: the handle is valid.
        unsafe { curl_multi_timeout(self.0, &mut ms) };
        ms
    }

    /// Waits for the descriptors of the transfers; the timeout is in
    /// microseconds, and is computed from whether there are any.
    pub fn select(self, timeout: impl FnOnce(bool) -> i64) {
        // SAFETY: the sets are initialized before they are used, and libcurl
        // only adds descriptors that fit.
        unsafe {
            let mut sets: [libc::fd_set; 3] = std::mem::zeroed();
            for set in &mut sets {
                libc::FD_ZERO(set);
            }
            let [read, write, exc] = &mut sets;
            let mut max_fd: c_int = -1;
            curl_multi_fdset(self.0, read, write, exc, &mut max_fd);
            let us = timeout(max_fd >= 0);
            let mut tv = libc::timeval {
                tv_sec: (us / 1_000_000) as libc::time_t,
                tv_usec: (us % 1_000_000) as libc::suseconds_t,
            };
            libc::select(max_fd + 1, read, write, exc, &mut tv);
        }
    }
}

pub fn multi_strerror(code: CURLMcode) -> String {
    // SAFETY: any code has a static string.
    b(&copy(unsafe { curl_multi_strerror(code) }).unwrap_or_default()).to_string()
}

#[cfg(test)]
mod tests {
    /// `git version --build-options` names the library that is linked here.
    #[test]
    fn version_of_build_options() {
        let version = gitcore::version::LIBCURL_VERSION.expect("curl-config is missing");
        let num = version.split('.').fold(0, |n, part| n << 8 | part.parse::<u32>().expect("a number"));
        assert_eq!(num, super::version_num());
    }
}
