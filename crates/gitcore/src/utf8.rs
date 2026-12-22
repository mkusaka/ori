//! UTF-8 display width, text wrapping and re-encoding. Ported from utf8.c.
//!
//! This code is originally from https://www.cl.cam.ac.uk/~mgk25/ucs/
//!
//! C's variants for NUL-terminated and for counted strings coincide here,
//! because a slice carries its length.

use crate::cstdlib::at;
use crate::ctype::{isalnum, isdigit, isspace};
use crate::stdio::Stream;
use crate::strbuf::{addchars, istarts_with};
use crate::unicode_width::{DOUBLE_WIDTH, ZERO_WIDTH};
use crate::usage::errno;
use crate::wrapper::cstr;
use std::cmp::Ordering;
use std::ffi::c_void;
use std::fmt;

const UTF16_BE_BOM: &[u8] = b"\xFE\xFF";
const UTF16_LE_BOM: &[u8] = b"\xFF\xFE";
const UTF32_BE_BOM: &[u8] = b"\0\0\xFE\xFF";
const UTF32_LE_BOM: &[u8] = b"\xFF\xFE\0\0";

pub const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Return the length of the ANSI display mode escape sequence (e.g.,
/// "\033[1;31m") that appears at the beginning of `s`, or 0 if it does not
/// begin with a complete such sequence.
pub fn display_mode_esc_sequence_len(s: &[u8]) -> usize {
    let Some(rest) = s.strip_prefix(b"\x1b[") else {
        return 0;
    };
    let params = rest.iter().take_while(|&&c| isdigit(c) || c == b';').count();
    if at(rest, params) == b'm' { params + 3 } else { 0 }
}

fn bisearch(ucs: u32, table: &[(u32, u32)]) -> bool {
    table
        .binary_search_by(|&(first, last)| {
            if ucs > last {
                Ordering::Less
            } else if ucs < first {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

/// Defines the column width of an ISO 10646 character as follows:
///
///  - The null character (U+0000) has a column width of 0.
///
///  - Other C0/C1 control characters and DEL will lead to a return value of
///    -1.
///
///  - Non-spacing and enclosing combining characters (general category code Mn
///    or Me in the Unicode database) have a column width of 0.
///
///  - SOFT HYPHEN (U+00AD) has a column width of 1.
///
///  - Other format characters (general category code Cf in the Unicode
///    database) and ZERO WIDTH SPACE (U+200B) have a column width of 0.
///
///  - Hangul Jamo medial vowels and final consonants (U+1160-U+11FF) have a
///    column width of 0.
///
///  - Spacing characters in the East Asian Wide (W) or East Asian Full-width
///    (F) category as defined in Unicode Technical Report #11 have a column
///    width of 2.
///
///  - All remaining characters (including all printable ISO 8859-1 and WGL4
///    characters, Unicode control characters, etc.) have a column width of 1.
fn git_wcwidth(ch: u32) -> i32 {
    match ch {
        0 => 0,
        1..32 | 0x7f..0xa0 => -1,
        _ if bisearch(ch, ZERO_WIDTH) => 0,
        _ if bisearch(ch, DOUBLE_WIDTH) => 2,
        _ => 1,
    }
}

/// Picks one character off the start of `s` and advances past it. Returns
/// `None`, leaving `s` alone, at the end or if it is not valid UTF-8.
fn pick_one_utf8_char(s: &mut &[u8]) -> Option<u32> {
    let cont = |c: u8| c & 0xc0 == 0x80;
    let bits = |c: u8, mask: u8| u32::from(c & mask);
    let (ch, incr) = match **s {
        // 0xxxxxxx
        [a, ..] if a < 0x80 => (u32::from(a), 1),
        // 110XXXXx 10xxxxxx
        [a, b, ..] if a & 0xe0 == 0xc0 => {
            if !cont(b) || a & 0xfe == 0xc0 {
                return None;
            }
            (bits(a, 0x1f) << 6 | bits(b, 0x3f), 2)
        }
        // 1110XXXX 10Xxxxxx 10xxxxxx
        [a, b, c, ..] if a & 0xf0 == 0xe0 => {
            let overlong = a == 0xe0 && b & 0xe0 == 0x80;
            let surrogate = a == 0xed && b & 0xe0 == 0xa0;
            // U+FFFE or U+FFFF
            let noncharacter = a == 0xef && b == 0xbf && c & 0xfe == 0xbe;
            if !cont(b) || !cont(c) || overlong || surrogate || noncharacter {
                return None;
            }
            (bits(a, 0x0f) << 12 | bits(b, 0x3f) << 6 | bits(c, 0x3f), 3)
        }
        // 11110XXX 10XXxxxx 10xxxxxx 10xxxxxx
        [a, b, c, d, ..] if a & 0xf8 == 0xf0 => {
            let overlong = a == 0xf0 && b & 0xf0 == 0x80;
            // > U+10FFFF
            let too_large = (a == 0xf4 && b > 0x8f) || a > 0xf4;
            if !cont(b) || !cont(c) || !cont(d) || overlong || too_large {
                return None;
            }
            (bits(a, 0x07) << 18 | bits(b, 0x3f) << 12 | bits(c, 0x3f) << 6 | bits(d, 0x3f), 4)
        }
        _ => return None,
    };
    *s = &s[incr..];
    Some(ch)
}

/// Returns the number of columns occupied by the character at the start of
/// `s` (-1 for control characters) and advances past it, or `None` if it is
/// not valid UTF-8.
pub fn utf8_width(s: &mut &[u8]) -> Option<i32> {
    pick_one_utf8_char(s).map(git_wcwidth)
}

/// Returns the total number of columns required by a string, assuming that the
/// string is utf8. Returns its length instead if it does not look like a valid
/// utf8 string.
pub fn utf8_strnwidth(string: &[u8], skip_ansi: bool) -> i32 {
    let mut rest = string;
    let mut width = 0usize;
    while !rest.is_empty() {
        if skip_ansi {
            loop {
                let skip = display_mode_esc_sequence_len(rest);
                if skip == 0 {
                    break;
                }
                rest = &rest[skip..];
            }
            if rest.is_empty() {
                break;
            }
        }
        match utf8_width(&mut rest) {
            Some(glyph_width) => width += glyph_width.max(0) as usize,
            None => {
                width = string.len();
                break;
            }
        }
    }
    i32::try_from(width).unwrap_or_else(|_| die!("number too large to represent as int on this platform: {}", width))
}

pub fn utf8_strwidth(string: &[u8]) -> i32 {
    utf8_strnwidth(string, false)
}

pub fn is_utf8(mut text: &[u8]) -> bool {
    while at(text, 0) != 0 {
        if pick_one_utf8_char(&mut text).is_none() {
            return false;
        }
    }
    true
}

fn add_indented_text(buf: &mut Vec<u8>, text: &[u8], indent: i32, indent2: i32) {
    let mut indent = indent.max(0);
    for line in text.split_inclusive(|&c| c == b'\n') {
        addchars(buf, b' ', indent);
        buf.extend_from_slice(line);
        indent = indent2;
    }
}

/// `strbuf_add_wrapped_text()`: wraps the text, if necessary. `indent1` is the
/// indent for the first line, `indent2` is the indent for all other lines. If
/// `indent1` is negative, assume that already `-indent1` columns have been
/// consumed (and no extra indent is necessary for the first line).
pub fn add_wrapped_text(buf: &mut Vec<u8>, text: &[u8], indent1: i32, indent2: i32, width: i32) {
    if width <= 0 {
        add_indented_text(buf, text, indent1, indent2);
        return;
    }
    let orig_len = buf.len();
    if !try_wrap(buf, text, indent1, indent2, width, true) {
        buf.truncate(orig_len);
        try_wrap(buf, text, indent1, indent2, width, false);
    }
}

/// Returns false if `assume_utf8` turns out to be wrong.
fn try_wrap(buf: &mut Vec<u8>, s: &[u8], indent1: i32, indent2: i32, width: i32, assume_utf8: bool) -> bool {
    let (mut text, mut bol) = (0, 0);
    let mut indent = indent1;
    let mut w = indent;
    let mut space = None;
    if indent < 0 {
        w = -indent;
        space = Some(text);
    }

    loop {
        loop {
            let skip = display_mode_esc_sequence_len(&s[text..]);
            if skip == 0 {
                break;
            }
            text += skip;
        }

        let c = at(s, text);
        if c == 0 || isspace(c) {
            let new_line_after = match space {
                Some(sp) if w > width => Some(sp),
                _ => {
                    if c == 0 && text == bol {
                        return true;
                    }
                    let start = space.unwrap_or_else(|| {
                        addchars(buf, b' ', indent);
                        bol
                    });
                    buf.extend_from_slice(&s[start..text]);
                    if c == 0 {
                        return true;
                    }
                    let mut sp = text;
                    let mut break_line = false;
                    if c == b'\t' {
                        w |= 0x07;
                    } else if c == b'\n' {
                        sp += 1;
                        if at(s, sp) == b'\n' {
                            buf.push(b'\n');
                            break_line = true;
                        } else if !isalnum(at(s, sp)) {
                            break_line = true;
                        } else {
                            buf.push(b' ');
                        }
                    }
                    space = Some(sp);
                    if break_line {
                        Some(sp)
                    } else {
                        w += 1;
                        text += 1;
                        None
                    }
                }
            };
            if let Some(sp) = new_line_after {
                buf.push(b'\n');
                bol = sp + usize::from(isspace(at(s, sp)));
                text = bol;
                space = None;
                indent = indent2;
                w = indent;
            }
            continue;
        }
        if assume_utf8 {
            let mut rest = &s[text..];
            match utf8_width(&mut rest) {
                Some(glyph_width) => w += glyph_width,
                None => return false,
            }
            text = s.len() - rest.len();
        } else {
            w += 1;
            text += 1;
        }
    }
}

/// `strbuf_add_wrapped_bytes()`: like [`add_wrapped_text`], but stops at the
/// first NUL.
pub fn add_wrapped_bytes(buf: &mut Vec<u8>, data: &[u8], indent: i32, indent2: i32, width: i32) {
    let len = data.iter().position(|&c| c == 0).unwrap_or(data.len());
    add_wrapped_text(buf, &data[..len], indent, indent2, width);
}

/// `strbuf_utf8_replace()`: replaces the `width` columns starting at column
/// `pos` by `subst`. Does nothing if the text is not valid UTF-8.
pub fn utf8_replace(sb: &mut Vec<u8>, pos: i32, width: i32, mut subst: Option<&[u8]>) {
    let mut dst = Vec::with_capacity(sb.len());
    let mut src = &sb[..];
    let mut w = 0;
    while !src.is_empty() {
        loop {
            let n = display_mode_esc_sequence_len(src);
            if n == 0 {
                break;
            }
            dst.extend_from_slice(&src[..n]);
            src = &src[n..];
        }
        if src.is_empty() {
            break;
        }

        let old = src;
        let Some(glyph_width) = utf8_width(&mut src) else {
            return; // broken utf-8, do nothing
        };
        // In case we see a control character we copy it into the buffer, but
        // don't add it to the width.
        let glyph_width = glyph_width.max(0);
        if glyph_width != 0 && w >= pos && w < pos.saturating_add(width) {
            if let Some(subst) = subst.take() {
                dst.extend_from_slice(subst);
            }
        } else {
            dst.extend_from_slice(&old[..old.len() - src.len()]);
        }
        w += glyph_width;
    }
    *sb = dst;
}

/// Returns true if the src encoding name matches the dst encoding name
/// directly or one of its alternative names. E.g. UTF-16BE is the same as
/// UTF16BE.
fn same_utf_encoding(src: &[u8], dst: &[u8]) -> bool {
    fn variant(name: &[u8]) -> Option<&[u8]> {
        let rest = istarts_with(name, b"utf").then(|| &name[3..])?;
        Some(rest.strip_prefix(b"-").unwrap_or(rest))
    }
    matches!((variant(src), variant(dst)), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
}

/// A missing name means the default, UTF-8.
pub fn is_encoding_utf8(name: Option<&[u8]>) -> bool {
    name.is_none_or(|name| same_utf_encoding(b"utf-8", name))
}

pub fn same_encoding(src: Option<&[u8]>, dst: Option<&[u8]>) -> bool {
    let (src, dst) = (src.unwrap_or(b"UTF-8"), dst.unwrap_or(b"UTF-8"));
    same_utf_encoding(src, dst) || src.eq_ignore_ascii_case(dst)
}

/// Wrapper for fprintf and returns the total number of columns required for
/// the printed string, assuming that the string is utf8; -1 on I/O errors.
pub fn utf8_fprintf(stream: &mut Stream, args: fmt::Arguments<'_>) -> i32 {
    let mut buf = Vec::new();
    crate::strbuf::addf(&mut buf, args);
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let had_error = stream.error();
    stream.write(&buf[..len]);
    if stream.error() && !had_error {
        return -1;
    }
    utf8_strwidth(&buf[..len])
}

mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    // Declared here because the `libc` crate deprecates its declarations.
    #[cfg_attr(target_os = "macos", link(name = "iconv"))]
    unsafe extern "C" {
        pub fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> *mut c_void;
        pub fn iconv(
            cd: *mut c_void,
            inbuf: *mut *mut c_char,
            inbytesleft: *mut usize,
            outbuf: *mut *mut c_char,
            outbytesleft: *mut usize,
        ) -> usize;
        pub fn iconv_close(cd: *mut c_void) -> c_int;
    }
}

/// An open iconv(3) conversion descriptor.
pub struct Iconv(*mut c_void);

impl Iconv {
    pub fn open(out_encoding: &[u8], in_encoding: &[u8]) -> Option<Iconv> {
        let (to, from) = (cstr(out_encoding), cstr(in_encoding));
        // SAFETY: both arguments are valid C strings.
        let cd = unsafe { ffi::iconv_open(to.as_ptr(), from.as_ptr()) };
        (cd as isize != -1).then_some(Iconv(cd))
    }
}

impl Drop for Iconv {
    fn drop(&mut self) {
        // SAFETY: the descriptor is open and not used afterwards.
        unsafe { ffi::iconv_close(self.0) };
    }
}

/// If iconv(3) messes up piecemeal conversions (`ICONV_RESTART_RESET`), retry
/// with the full string whenever the output buffer had to grow. Upstream
/// enables this for the iconv that ships with macOS.
const ICONV_RESTART_RESET: bool = cfg!(target_os = "macos");

/// The iconv implementation does not write a byte-order mark for UTF-16 and
/// UTF-32 (`ICONV_OMITS_BOM`).
const ICONV_OMITS_BOM: bool = cfg!(target_env = "musl");

/// Converts `input`, leaving `bom_len` bytes at the start of the result for
/// the caller to fill in. If the conversion fails, returns `None`.
pub fn reencode_string_iconv(input: &[u8], conv: &mut Iconv, bom_len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; bom_len + input.len()];
    let (mut consumed, mut produced) = (0, bom_len);
    loop {
        let rest = &input[consumed..];
        let mut cp = rest.as_ptr().cast_mut().cast();
        let mut insz = rest.len();
        let free = &mut out[produced..];
        let mut outsz = free.len();
        let mut outpos = free.as_mut_ptr().cast();
        // SAFETY: the pointers and sizes describe `rest` and `free`; iconv
        // does not write to its input despite the parameter type.
        let cnt = unsafe { ffi::iconv(conv.0, &mut cp, &mut insz, &mut outpos, &mut outsz) };
        let err = errno();
        consumed = input.len() - insz;
        produced = out.len() - outsz;
        if cnt != usize::MAX {
            out.truncate(produced);
            return Some(out);
        }
        if err != libc::E2BIG {
            return None;
        }
        // Since the output started out as large as the input, it is likely
        // that this is not enough for converting the rest.
        out.resize(produced + insz * 2 + 32, 0);
        if ICONV_RESTART_RESET {
            (consumed, produced) = (0, bom_len);
            let null = std::ptr::null_mut();
            // SAFETY: null buffers reset the descriptor to its initial state.
            unsafe { ffi::iconv(conv.0, null, null.cast(), null, null.cast()) };
        }
    }
}

fn fallback_encoding(name: &[u8]) -> &[u8] {
    // Some platforms do not have the variously spelled variants of UTF-8, so
    // let's fall back to trying the most official spelling. We do so only as a
    // fallback in case the platform does understand the user's spelling, but
    // not our official one.
    if is_encoding_utf8(Some(name)) {
        return b"UTF-8";
    }
    // Even though latin-1 is still seen in e-mail headers, some platforms only
    // install ISO-8859-1.
    if name.eq_ignore_ascii_case(b"latin-1") {
        return b"ISO-8859-1";
    }
    name
}

/// `reencode_string_len()` and `reencode_string()`: returns `input` re-encoded
/// with iconv, or `None` if that is not possible.
pub fn reencode_string(input: &[u8], out_encoding: &[u8], in_encoding: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut in_encoding = in_encoding?;

    // UTF-16LE-BOM is the same as UTF-16 for reading
    if same_utf_encoding(b"UTF-16LE-BOM", in_encoding) {
        in_encoding = b"UTF-16";
    }

    // For writing, UTF-16 iconv typically creates "UTF-16BE-BOM"
    // Some users under Windows want the little endian version
    //
    // We handle UTF-16 and UTF-32 ourselves only if the platform does not
    // provide a BOM (which we require), since we want to match the behavior of
    // the system tools and libc as much as possible.
    let (bom, out_encoding): (&[u8], &[u8]) = if same_utf_encoding(b"UTF-16LE-BOM", out_encoding) {
        (UTF16_LE_BOM, b"UTF-16LE")
    } else if same_utf_encoding(b"UTF-16BE-BOM", out_encoding)
        || (ICONV_OMITS_BOM && same_utf_encoding(b"UTF-16", out_encoding))
    {
        (UTF16_BE_BOM, b"UTF-16BE")
    } else if ICONV_OMITS_BOM && same_utf_encoding(b"UTF-32", out_encoding) {
        (UTF32_BE_BOM, b"UTF-32BE")
    } else {
        (b"", out_encoding)
    };

    let mut conv = Iconv::open(out_encoding, in_encoding)
        .or_else(|| Iconv::open(fallback_encoding(out_encoding), fallback_encoding(in_encoding)))?;
    let mut out = reencode_string_iconv(input, &mut conv, bom.len())?;
    out[..bom.len()].copy_from_slice(bom);
    Some(out)
}

fn has_utf16_bom(data: &[u8]) -> bool {
    data.starts_with(UTF16_BE_BOM) || data.starts_with(UTF16_LE_BOM)
}

fn has_utf32_bom(data: &[u8]) -> bool {
    data.starts_with(UTF32_BE_BOM) || data.starts_with(UTF32_LE_BOM)
}

/// If a data stream is declared as UTF-16BE or UTF-16LE, then a UTF-16 BOM
/// must not be used [1]. The same applies for the UTF-32 equivalents. The
/// function returns true if this rule is violated.
///
/// [1] <https://unicode.org/faq/utf_bom.html#bom10>
pub fn has_prohibited_utf_bom(enc: &[u8], data: &[u8]) -> bool {
    ((same_utf_encoding(b"UTF-16BE", enc) || same_utf_encoding(b"UTF-16LE", enc)) && has_utf16_bom(data))
        || ((same_utf_encoding(b"UTF-32BE", enc) || same_utf_encoding(b"UTF-32LE", enc)) && has_utf32_bom(data))
}

/// If the endianness is not defined in the encoding name, then we require a
/// BOM. The function returns true if a required BOM is missing.
///
/// The Unicode standard instructs to assume big-endian if there in no BOM for
/// UTF-16/32. However, the W3C/WHATWG encoding standard used in HTML5
/// recommends to assume little-endian to "deal with deployed content".
///
/// Therefore, strictly requiring a BOM seems to be the safest option for
/// content in Git.
pub fn is_missing_required_utf_bom(enc: &[u8], data: &[u8]) -> bool {
    (same_utf_encoding(enc, b"UTF-16") && !has_utf16_bom(data))
        || (same_utf_encoding(enc, b"UTF-32") && !has_utf32_bom(data))
}

/// Returns first character length in bytes for multi-byte `text` according to
/// `encoding`, and advances past it; 0 at the end of the text.
pub fn mbs_chrlen(text: &mut &[u8], encoding: Option<&[u8]>) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut rest = *text;
    let chrlen = if is_encoding_utf8(encoding) && pick_one_utf8_char(&mut rest).is_some() {
        text.len() - rest.len()
    } else {
        // Not valid UTF-8 -> raw byte sequence. As upstream, treat encodings
        // != UTF-8 as one-byte.
        1
    };
    *text = &text[chrlen..];
    chrlen
}

/// Pick the next char from the stream, ignoring codepoints an HFS+ would. Note
/// that this is _not_ complete by any means. It's just enough to make
/// [`is_hfs_dotgit`] work, and should not be used otherwise.
///
/// Malformed utf8 technically gets converted to a percent-sequence, but
/// returning 0 is good enough to realize it cannot be .git
fn next_hfs_char(s: &mut &[u8]) -> u32 {
    loop {
        match pick_one_utf8_char(s) {
            None => return 0,
            // these code points are ignored completely
            Some(0x200c..=0x200f | 0x202a..=0x202e | 0x206a..=0x206f | 0xfeff) => (),
            Some(ch) => return ch,
        }
    }
}

fn is_hfs_dot_str(mut path: &[u8], needle: &str) -> bool {
    if next_hfs_char(&mut path) != u32::from(b'.') {
        return false;
    }
    // there's a great deal of other case-folding that occurs in HFS+, but this
    // is enough to catch our fairly vanilla hard-coded needles.
    for n in needle.bytes() {
        match u8::try_from(next_hfs_char(&mut path)) {
            Ok(c) if c.to_ascii_lowercase() == n => (),
            _ => return false,
        }
    }
    matches!(next_hfs_char(&mut path), 0 | 0x2f)
}

/// Returns true if the path would match ".git" after HFS case-folding. We will
/// match variants of both ".git" and ".git/..." (but _not_ ".../.git"). This
/// makes it suitable for both fsck and verify_path().
///
/// Likewise, the variants below look for ".gitfoo".
pub fn is_hfs_dotgit(path: &[u8]) -> bool {
    is_hfs_dot_str(path, "git")
}

pub fn is_hfs_dotgitmodules(path: &[u8]) -> bool {
    is_hfs_dot_str(path, "gitmodules")
}

pub fn is_hfs_dotgitignore(path: &[u8]) -> bool {
    is_hfs_dot_str(path, "gitignore")
}

pub fn is_hfs_dotgitattributes(path: &[u8]) -> bool {
    is_hfs_dot_str(path, "gitattributes")
}

pub fn is_hfs_dotmailmap(path: &[u8]) -> bool {
    is_hfs_dot_str(path, "mailmap")
}

pub fn skip_utf8_bom(text: &mut &[u8]) -> bool {
    match text.strip_prefix(UTF8_BOM) {
        Some(rest) => {
            *text = rest;
            true
        }
        None => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Middle,
    Right,
}

/// `strbuf_utf8_align()`: aligns the string given and stores it into a buffer
/// as per the `position` and `width`. If the given string length is larger
/// than `width` then the input string is not truncated and no alignment is
/// done.
pub fn utf8_align(buf: &mut Vec<u8>, position: Align, width: u32, s: &[u8]) {
    let pad = (width as i32).saturating_sub(utf8_strnwidth(s, false)).max(0);
    let left = match position {
        Align::Left => 0,
        Align::Middle => pad / 2,
        Align::Right => pad,
    };
    addchars(buf, b' ', left);
    buf.extend_from_slice(s);
    addchars(buf, b' ', pad - left);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from t/unit-tests/u-utf8-ansi.c.
    #[test]
    fn sgr_len() {
        let cases: &[(&[u8], usize)] = &[
            (b"", 0),
            (b"\x1b", 0),
            (b"\x1b[", 0),
            (b"\x1b[m", 3),
            (b"\x1b[ma", 3),
            (b"\x1b[3", 0),
            (b"\x1b[31", 0),
            (b"\x1b[31m", 5),
            (b"\x1b[31ma", 5),
            (b"\x1b[31;", 0),
            (b"\x1b[31;m", 6),
            (b"\x1b[31;ma", 6),
            (b"\x1b[31;0m", 7),
            (b"\x1b[31;0ma", 7),
        ];
        for &(s, len) in cases {
            assert_eq!(display_mode_esc_sequence_len(s), len, "{s:?}");
            // Limiting the length must hide the end of the sequence.
            for n in 0..s.len() {
                assert_eq!(display_mode_esc_sequence_len(&s[..n]), if n < len { 0 } else { len });
            }
        }
    }

    // Ported from t/unit-tests/u-utf8-width.c.
    #[test]
    fn strnwidth() {
        let w = |s: &str, len: usize, skip| utf8_strnwidth(&s.as_bytes()[..len], skip);
        assert_eq!(w("三bytes long, 二columns wide", 1, true), 1);
        assert_eq!(w("三bytes long, 二columns wide", 3, true), 2);
        assert_eq!(w("\x1b[31mhello", 4, true), 3);
        assert_eq!(w("\x1b[31mhello", 5, true), 0);
        assert_eq!(w("\x1b[31mhello", 6, true), 1);
        assert_eq!(w("Hello", 5, false), 5);
        assert_eq!(w("Hello", 5, true), 5);
        assert_eq!(w("你好", 6, false), 4);
        assert_eq!(w("Hi你好", 8, false), 6);
        assert_eq!(w("你好世界！", 15, false), 10);
        assert_eq!(w("", 0, false), 0);
        assert_eq!(w("你好世界", 3, false), 2);
        assert_eq!(w("你好世界", 6, false), 4);
        assert_eq!(w("こんにちは", 15, false), 10);
        assert_eq!(w("안녕하세요", 15, false), 10);
        assert_eq!(utf8_strwidth("Hello世界".as_bytes()), 9);
        assert_eq!(utf8_strwidth("Hi世界!".as_bytes()), 7);
        assert_eq!(utf8_strnwidth("\x1b[1m你好\x1b[0m".as_bytes(), true), 4);
        assert_eq!(utf8_strnwidth("Hello\x1b[32m世界\x1b[0m!".as_bytes(), true), 10);
    }

    #[test]
    fn align() {
        let cases = [
            (Align::Left, 10, "你好", "你好      "),
            (Align::Right, 8, "世界", "    世界"),
            (Align::Middle, 10, "中", "    中    "),
            (Align::Middle, 5, "中", " 中  "),
            (Align::Left, 2, "你好", "你好"),
        ];
        for (position, width, s, expect) in cases {
            let mut buf = Vec::new();
            utf8_align(&mut buf, position, width, s.as_bytes());
            assert_eq!(String::from_utf8(buf).unwrap(), expect);
        }
    }

    #[test]
    fn width_tables_are_sorted() {
        for table in [ZERO_WIDTH, DOUBLE_WIDTH] {
            assert!(table.iter().all(|t| t.0 <= t.1) && table.windows(2).all(|w| w[0].1 < w[1].0));
        }
        assert_eq!(
            [0, 7, 0x41, 0x7f, 0xad, 0x300, 0x200b, 0x1160, 0x4e00].map(git_wcwidth),
            [0, -1, 1, -1, 1, 0, 0, 0, 2]
        );
    }

    #[test]
    fn wrapping() {
        let wrap = |s: &[u8], i1, i2, w| {
            let mut buf = Vec::new();
            add_wrapped_text(&mut buf, s, i1, i2, w);
            buf
        };
        assert_eq!(wrap(b"one two three", 1, 2, 8), b" one two\n  three");
        assert_eq!(wrap(b"a\n\nb\nc", 0, 0, 20), b"a\n\nb c");
        assert_eq!(wrap(b"a\nb\n", 1, 3, 0), b" a\n   b\n");
        // Not UTF-8: every byte counts as one column.
        assert_eq!(wrap(b"\xc3\xa9\xc3\xa9 \xff x", 0, 0, 6), b"\xc3\xa9\xc3\xa9 \xff\nx");
    }

    #[test]
    fn replace_columns() {
        let mut s = "ab你好cd".as_bytes().to_vec();
        utf8_replace(&mut s, 2, 4, Some(b".."));
        assert_eq!(s, b"ab..cd");
        let mut bad = b"ab\xff".to_vec();
        utf8_replace(&mut bad, 0, 1, None);
        assert_eq!(bad, b"ab\xff");
    }

    #[test]
    fn encodings() {
        assert!(same_encoding(Some(b"utf8"), None) && same_encoding(Some(b"UTF-16be"), Some(b"utf16BE")));
        assert!(!same_encoding(Some(b"latin1"), Some(b"latin-1")));
        assert_eq!(reencode_string(b"\xe9", b"UTF-8", Some(b"ISO-8859-1")).unwrap(), "é".as_bytes());
        assert_eq!(reencode_string(b"a", b"UTF-16LE-BOM", Some(b"UTF8")).unwrap(), b"\xff\xfea\0");
        assert_eq!(reencode_string(b"a", b"UTF-16BE-BOM", Some(b"UTF-8")).unwrap(), b"\xfe\xff\0a");
        assert_eq!(reencode_string(b"\xff\xfea\0", b"UTF-8", Some(b"UTF-16LE-BOM")).unwrap(), b"a");
        assert_eq!(reencode_string(b"\xff", b"UTF-16LE", Some(b"UTF-8")), None);
        assert_eq!(reencode_string(b"a", b"no-such-encoding", Some(b"UTF-8")), None);
        // Large enough that the output buffer has to grow.
        let long = "é".repeat(5000);
        let latin = vec![0xe9; 5000];
        assert_eq!(reencode_string(&latin, b"UTF-8", Some(b"latin-1")).unwrap(), long.as_bytes());
        let utf32 = reencode_string(&latin, b"UTF-32LE", Some(b"latin-1")).unwrap();
        assert_eq!(utf32, b"\xe9\0\0\0".repeat(5000));
    }

    #[test]
    fn byte_order_marks() {
        assert!(has_prohibited_utf_bom(b"utf-16le", b"\xfe\xffxx") && !has_prohibited_utf_bom(b"utf-16", b"\xfe\xff"));
        assert!(has_prohibited_utf_bom(b"UTF32BE", b"\0\0\xfe\xff"));
        assert!(is_missing_required_utf_bom(b"UTF-16", b"ab") && !is_missing_required_utf_bom(b"UTF-16BE", b"ab"));
    }

    #[test]
    fn hfs_variants() {
        assert!(is_hfs_dotgit(b".git") && is_hfs_dotgit(b".GIT/x") && is_hfs_dotgit(".g\u{200c}iT\u{feff}".as_bytes()));
        assert!(!is_hfs_dotgit(b"a/.git") && !is_hfs_dotgit(b".gitx") && !is_hfs_dotgit(b".gi\xff"));
        assert!(is_hfs_dotgitmodules(".git\u{200d}modules".as_bytes()) && is_hfs_dotmailmap(b".mailmap"));
        assert!(is_hfs_dotgitignore(b".gitIgnore") && is_hfs_dotgitattributes(b".gitattributes"));
    }
}
