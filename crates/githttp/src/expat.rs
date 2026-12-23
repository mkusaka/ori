//! The part of libexpat that http-push.c uses.

use std::ffi::{CStr, c_char, c_int, c_void};

type Parser = *mut c_void;
type StartHandler = extern "C" fn(*mut c_void, *const c_char, *mut *const c_char);
type EndHandler = extern "C" fn(*mut c_void, *const c_char);
type DataHandler = extern "C" fn(*mut c_void, *const c_char, c_int);

const XML_STATUS_OK: c_int = 1;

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
