//! Decimal number parsing with the exact semantics of the C library's
//! `strtol()` family, which upstream uses to scan text: leading white space
//! and a sign are accepted, and overflow saturates.

use crate::wrapper::cstr;
use std::cmp::Ordering;

/// `*(s + i)` for a NUL-terminated string: the terminator past the end.
pub(crate) fn at(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// The C string at the start of `s`: what precedes the first NUL.
pub fn c_str(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// `strcasecmp()`. It is that of the system, unlike `istarts_with()` and the
/// functions of ctype.rs, and depends on the locale: with UTF-8 on macOS, and
/// with the locales of one byte per character everywhere, bytes above 0x7f
/// have two cases as well.
pub fn strcasecmp(a: &[u8], b: &[u8]) -> Ordering {
    let len = a.len().min(b.len());
    // SAFETY: strncasecmp() reads up to `len` bytes of both.
    match unsafe { libc::strncasecmp(a.as_ptr().cast(), b.as_ptr().cast(), len) } {
        // The strings end here, or before with a NUL in both.
        0 if a[..len].contains(&0) => Ordering::Equal,
        0 => at(a, len).cmp(&at(b, len)),
        n => n.cmp(&0),
    }
}

/// `strncasecmp()`, see [`strcasecmp`].
pub fn strncasecmp(a: &[u8], b: &[u8], n: usize) -> Ordering {
    strcasecmp(&a[..a.len().min(n)], &b[..b.len().min(n)])
}

/// `strcasestr()`: the position, see [`strcasecmp`].
pub fn strcasestr(s: &[u8], needle: &[u8]) -> Option<usize> {
    let (s, needle) = (cstr(s), cstr(needle));
    // SAFETY: both are NUL-terminated, and the result points into the first.
    unsafe {
        let found = libc::strcasestr(s.as_ptr(), needle.as_ptr());
        (!found.is_null()).then(|| found.offset_from(s.as_ptr()) as usize)
    }
}

pub trait StrCase {
    /// `!strcasecmp()`, see [`strcasecmp`].
    fn strcaseeq(&self, other: &[u8]) -> bool;
}

impl StrCase for [u8] {
    fn strcaseeq(&self, other: &[u8]) -> bool {
        strcasecmp(self, other).is_eq()
    }
}

/// Returns the sign, the magnitude (`None` on overflow) and the number of
/// bytes consumed, which is 0 if there are no digits.
fn scan(s: &[u8]) -> (bool, Option<u64>, usize) {
    let mut i = s.iter().take_while(|c| matches!(c, b' ' | b'\t'..=b'\r')).count();
    let negative = at(s, i) == b'-';
    if negative || at(s, i) == b'+' {
        i += 1;
    }
    let digits = s[i.min(s.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return (false, Some(0), 0);
    }
    let value = s[i..i + digits].iter().try_fold(0u64, |v, &c| v.checked_mul(10)?.checked_add(u64::from(c - b'0')));
    (negative, value, i + digits)
}

/// `strtol(s, &end, 10)`: the value and the number of bytes consumed.
pub fn strtol(s: &[u8]) -> (i64, usize) {
    let (negative, value, used) = scan(s);
    let value = match value {
        Some(v) if negative => 0i64.checked_sub_unsigned(v),
        Some(v) => i64::try_from(v).ok(),
        None => None,
    };
    (value.unwrap_or(if negative { i64::MIN } else { i64::MAX }), used)
}

/// [`strtol`] for callers that check `errno`: `None` if it is set because the
/// number is out of range or, with the C library of macOS, because there is
/// none.
pub fn strtol_checked(s: &[u8]) -> Option<(i64, usize)> {
    let (negative, value, used) = scan(s);
    let value = value?;
    if used == 0 && cfg!(target_os = "macos") {
        return None;
    }
    let value = if negative { 0i64.checked_sub_unsigned(value)? } else { i64::try_from(value).ok()? };
    Some((value, used))
}

/// `strtoumax(s, &end, 10)`, also `strtoul()` on LP64 systems. A minus sign
/// negates the result in unsigned arithmetic, as C specifies.
pub fn strtoumax(s: &[u8]) -> (u64, usize) {
    let (negative, value, used) = scan(s);
    let value = match value {
        Some(v) if negative => v.wrapping_neg(),
        Some(v) => v,
        None => u64::MAX,
    };
    (value, used)
}

/// `strtoul(s, &end, 8)`: the value and the number of bytes consumed.
pub(crate) fn strtoul_octal(s: &[u8]) -> (u64, usize) {
    let mut pos = s.iter().take_while(|c| matches!(**c, b' ' | b'\t'..=b'\r')).count();
    let negative = at(s, pos) == b'-';
    pos += usize::from(negative || at(s, pos) == b'+');
    let digits = s[pos..].iter().take_while(|c| (b'0'..=b'7').contains(*c));
    let (value, len) =
        digits.fold((0u64, 0), |(v, n), c| (v.saturating_mul(8).saturating_add(u64::from(c - b'0')), n + 1));
    if len == 0 {
        return (0, 0);
    }
    (if negative { value.wrapping_neg() } else { value }, pos + len)
}

/// `atoi()`, which truncates the result of `strtol()`.
pub fn atoi(s: &[u8]) -> i32 {
    strtol(s).0 as i32
}

/// `strtol_i(s, 10, ...)` of git-compat-util.h: the whole string as an `int`.
pub fn strtol_i(s: &[u8]) -> Option<i32> {
    let (value, used) = strtol(s);
    if used == 0 || used != s.len() { None } else { i32::try_from(value).ok() }
}

/// `strtoul_ui(s, 10, ...)` of git-compat-util.h: the whole string as an
/// `unsigned int`; negative values are not accepted.
pub fn strtoul_ui(s: &[u8]) -> Option<u32> {
    if s.contains(&b'-') {
        return None;
    }
    let (value, used) = strtoumax(s);
    if used == 0 || used != s.len() { None } else { u32::try_from(value).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_c_library() {
        assert_eq!(strtol(b" \x0b-12x"), (-12, 5));
        assert_eq!(strtol(b"- 1"), (0, 0));
        assert_eq!(strtol(b"-9223372036854775808"), (i64::MIN, 20));
        assert_eq!(strtol(b"9223372036854775808"), (i64::MAX, 19));
        assert_eq!(strtol_checked(b"-9223372036854775808"), Some((i64::MIN, 20)));
        assert_eq!(strtol_checked(b"-9223372036854775809"), None);
        assert_eq!(strtol_checked(b"9223372036854775807"), Some((i64::MAX, 19)));
        assert_eq!(strtol_checked(b"9223372036854775808"), None);
        assert_eq!(strtol_checked(b"99999999999999999999"), None);
        assert_eq!(strtoumax(b"-1"), (u64::MAX, 2));
        assert_eq!(strtoumax(b"99999999999999999999z"), (u64::MAX, 20));
        assert_eq!(strtoumax(b"+"), (0, 0));
        assert_eq!(atoi(b"4294967297"), 1);
    }
}
