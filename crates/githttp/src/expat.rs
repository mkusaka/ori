//! The part of libexpat that http-push.c uses.

use std::ffi::{CStr, c_char, c_int, c_void};

type Parser = *mut c_void;
type StartHandler = extern "C" fn(*mut c_void, *const c_char, *mut *const c_char);
type EndHandler = extern "C" fn(*mut c_void, *const c_char);
type DataHandler = extern "C" fn(*mut c_void, *const c_char, c_int);

const XML_STATUS_OK: c_int = 1;

#[cfg(kani)]
use proofs::*;
#[cfg(not(kani))]
#[link(name = "expat")]
unsafe extern "C" {
    fn XML_ParserCreate(encoding: *const c_char) -> Parser;
    fn XML_ParserFree(parser: Parser);
    fn XML_SetUserData(parser: Parser, data: *mut c_void);
    fn XML_SetElementHandler(parser: Parser, start: StartHandler, end: EndHandler);
    fn XML_SetCharacterDataHandler(parser: Parser, handler: DataHandler);
    fn XML_Parse(parser: Parser, s: *const c_char, len: c_int, is_final: c_int) -> c_int;
    fn XML_GetErrorCode(parser: Parser) -> c_int;
    fn XML_ErrorString(code: c_int) -> *const c_char;
}

pub enum XmlEvent<'a> {
    Start(&'a [u8]),
    End(&'a [u8]),
    /// Text may come in several parts.
    Data(&'a [u8]),
}

struct Handler<'a> {
    f: &'a mut dyn FnMut(XmlEvent<'_>),
}

/// # Safety
/// `data` must be what `parse()` has set, and `name` NUL-terminated.
unsafe fn tag(data: *mut c_void, name: *const c_char, start: bool) {
    // SAFETY: the parser calls one handler at a time, and `parse()` does not
    // use the handler while the parser runs.
    let (handler, name) = unsafe { (&mut *data.cast::<Handler<'_>>(), CStr::from_ptr(name).to_bytes()) };
    (handler.f)(if start { XmlEvent::Start(name) } else { XmlEvent::End(name) });
}

extern "C" fn start_tag(data: *mut c_void, name: *const c_char, _atts: *mut *const c_char) {
    // SAFETY: libexpat passes the user data and a string.
    unsafe { tag(data, name, true) }
}

extern "C" fn end_tag(data: *mut c_void, name: *const c_char) {
    // SAFETY: as in start_tag().
    unsafe { tag(data, name, false) }
}

extern "C" fn cdata(data: *mut c_void, s: *const c_char, len: c_int) {
    // SAFETY: as in tag(); there are `len` bytes at `s`.
    let (handler, s) =
        unsafe { (&mut *data.cast::<Handler<'_>>(), std::slice::from_raw_parts(s.cast::<u8>(), len as usize)) };
    (handler.f)(XmlEvent::Data(s));
}

/// Parses a whole document. The error is what `XML_ErrorString()` says.
pub fn parse(document: &[u8], f: &mut dyn FnMut(XmlEvent<'_>)) -> Result<(), String> {
    let Ok(len) = c_int::try_from(document.len()) else { return Err("out of memory".into()) };
    let mut handler = Handler { f };
    // SAFETY: the parser is used and freed here only. The handler and the
    // document outlive it. Error strings are static.
    unsafe {
        let parser = XML_ParserCreate(std::ptr::null());
        if parser.is_null() {
            return Err("out of memory".into());
        }
        XML_SetUserData(parser, (&raw mut handler).cast());
        XML_SetElementHandler(parser, start_tag, end_tag);
        XML_SetCharacterDataHandler(parser, cdata);
        let result = match XML_Parse(parser, document.as_ptr().cast(), len, 1) {
            XML_STATUS_OK => Ok(()),
            _ => {
                let msg = XML_ErrorString(XML_GetErrorCode(parser));
                Err(if msg.is_null() { "unknown".into() } else { CStr::from_ptr(msg).to_string_lossy().into_owned() })
            }
        };
        XML_ParserFree(parser);
        result
    }
}

#[cfg(kani)]
#[allow(non_snake_case)]
mod proofs {
    use super::*;

    struct State {
        data: *mut c_void,
        tags: Option<(StartHandler, EndHandler)>,
        text: Option<DataHandler>,
    }

    static mut LIVE: Parser = std::ptr::null_mut();
    static mut DELIVERED: bool = false;
    static mut FREED: bool = false;
    static mut STATUS: Option<bool> = None;

    pub(super) unsafe fn XML_ParserCreate(encoding: *const c_char) -> Parser {
        assert!(encoding.is_null());
        // SAFETY: one synchronous parse in one thread.
        unsafe {
            STATUS = kani::any();
            let status = STATUS;
            if status.is_some() {
                LIVE = Box::into_raw(Box::new(State { data: std::ptr::null_mut(), tags: None, text: None })).cast();
            }
            LIVE
        }
    }

    fn state(p: Parser) -> *mut State {
        // SAFETY: one harness thread.
        assert!(!p.is_null() && p == unsafe { LIVE });
        p.cast()
    }

    pub(super) unsafe fn XML_SetUserData(p: Parser, data: *mut c_void) {
        // SAFETY: the checked parser is live and exclusively borrowed.
        unsafe { (*state(p)).data = data };
    }

    pub(super) unsafe fn XML_SetElementHandler(p: Parser, start: StartHandler, end: EndHandler) {
        // SAFETY: as above.
        unsafe { (*state(p)).tags = Some((start, end)) };
    }

    pub(super) unsafe fn XML_SetCharacterDataHandler(p: Parser, text: DataHandler) {
        // SAFETY: as above.
        unsafe { (*state(p)).text = Some(text) };
    }

    pub(super) unsafe fn XML_Parse(p: Parser, s: *const c_char, len: c_int, last: c_int) -> c_int {
        assert!(len == 3 && last == 1);
        // SAFETY: the parser is live and the callback returns before parse does.
        unsafe {
            let parser = state(p);
            assert!((*parser).tags.is_some());
            (*parser).text.unwrap()((*parser).data, s, len);
            assert!(DELIVERED, "registered closure receives data before free");
            i32::from(STATUS.unwrap())
        }
    }

    pub(super) unsafe fn XML_GetErrorCode(p: Parser) -> c_int {
        state(p);
        1
    }

    pub(super) unsafe fn XML_ErrorString(_: c_int) -> *const c_char {
        std::ptr::null()
    }

    pub(super) unsafe fn XML_ParserFree(p: Parser) {
        // SAFETY: only a live, allocated parser can pass state().
        unsafe {
            assert!(!FREED && DELIVERED);
            drop(Box::from_raw(state(p)));
            LIVE = std::ptr::null_mut();
            FREED = true;
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn u14_expat() {
        let document: [u8; 3] = kani::any();
        let result = parse(&document, &mut |event| {
            let XmlEvent::Data(bytes) = event else { panic!("expected text") };
            assert!(bytes.as_ptr() == document.as_ptr() && bytes == document);
            // SAFETY: synchronous delivery on the harness thread.
            unsafe {
                assert!(!DELIVERED && !FREED);
                DELIVERED = true;
            }
        });
        // SAFETY: one harness thread.
        let (status, delivered, freed, live) = unsafe { (STATUS, DELIVERED, FREED, LIVE) };
        assert!(live.is_null() && freed == status.is_some() && delivered == freed);
        assert!(result.is_ok() == (status == Some(true)));
        kani::cover!(status.is_none(), "allocation rejected");
        kani::cover!(status == Some(false), "parse failed");
        kani::cover!(status == Some(true), "parse succeeded");
        kani::cover!(true, "the end is reached");
    }
}
