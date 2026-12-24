//! Number and boolean parsing. Ported from parse.c.
//!
//! Failures return `None` and leave the reason in `errno` (`EINVAL` or
//! `ERANGE`), as the C functions do.

use crate::cstdlib::StrCase;
use crate::usage::{b, set_errno};
use crate::wrapper::getenv;

fn skip_space(s: &[u8]) -> usize {
    // The C library's isspace(), which also accepts \v and \f.
    s.iter().take_while(|&&c| c == b' ' || (b'\t'..=b'\r').contains(&c)).count()
}

struct Digits {
    negative: bool,
    value: u64,
    overflow: bool,
    /// Bytes consumed, 0 when there was no number.
    len: usize,
}

/// The common part of strtoimax() and strtoumax(); base 0 detects prefixes.
/// The headers of glibc replace `strtol()` and the like with the variants of
/// C23, which know binary numbers.
const BINARY_NUMBERS: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

fn scan_digits(s: &[u8], mut base: u32) -> Digits {
    let mut i = skip_space(s);
    let negative = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'-' | b'+')) {
        i += 1;
    }
    let digit = |i: usize, base: u32| s.get(i).and_then(|&c| char::from(c).to_digit(base));
    if base == 0 {
        base = 10;
        if s.get(i) == Some(&b'0') {
            base = 8;
            if matches!(s.get(i + 1), Some(b'x' | b'X')) && digit(i + 2, 16).is_some() {
                base = 16;
                i += 2;
            } else if BINARY_NUMBERS && matches!(s.get(i + 1), Some(b'b' | b'B')) && digit(i + 2, 2).is_some() {
                base = 2;
                i += 2;
            }
        }
    }
    let mut d = Digits { negative, value: 0, overflow: false, len: 0 };
    while let Some(v) = digit(i, base) {
        match d.value.checked_mul(base.into()).and_then(|n| n.checked_add(v.into())) {
            Some(n) => d.value = n,
            None => d.overflow = true,
        }
        i += 1;
        d.len = i;
    }
    d
}

/// `strtoimax()`: the value and the number of bytes consumed. Saturates and
/// sets `errno` to `ERANGE` on overflow, and leaves it alone otherwise.
pub fn strtoimax(s: &[u8], base: u32) -> (i64, usize) {
    let d = scan_digits(s, base);
    let v = if d.negative { 0i64.checked_sub_unsigned(d.value) } else { i64::try_from(d.value).ok() };
    match v {
        Some(v) if !d.overflow => (v, d.len),
        _ => {
            set_errno(libc::ERANGE);
            (if d.negative { i64::MIN } else { i64::MAX }, d.len)
        }
    }
}

/// `strtoumax()`; see [`strtoimax`]. A minus sign negates modulo 2^64.
pub fn strtoumax(s: &[u8], base: u32) -> (u64, usize) {
    let d = scan_digits(s, base);
    if d.overflow {
        set_errno(libc::ERANGE);
        return (u64::MAX, d.len);
    }
    (if d.negative { d.value.wrapping_neg() } else { d.value }, d.len)
}

fn get_unit_factor(end: &[u8]) -> Option<u64> {
    match end {
        b"" => Some(1),
        v if v.strcaseeq(b"k") => Some(1024),
        v if v.strcaseeq(b"m") => Some(1024 * 1024),
        v if v.strcaseeq(b"g") => Some(1024 * 1024 * 1024),
        _ => None,
    }
}

fn fail<T>(errno: i32) -> Option<T> {
    set_errno(errno);
    None
}

pub fn git_parse_signed(value: &[u8], max: i64) -> Option<i64> {
    if max < 0 {
        BUG!("max must be a positive integer");
    }
    let d = scan_digits(value, 0);
    let val = if d.negative { 0i64.checked_sub_unsigned(d.value) } else { i64::try_from(d.value).ok() };
    let Some(val) = val.filter(|_| !d.overflow) else {
        return fail(libc::ERANGE);
    };
    if d.len == 0 {
        return fail(libc::EINVAL);
    }
    let Some(factor) = get_unit_factor(&value[d.len..]) else {
        return fail(libc::EINVAL);
    };
    let factor = factor as i64;
    if (val < 0 && (-max - 1) / factor > val) || (val > 0 && max / factor < val) {
        return fail(libc::ERANGE);
    }
    Some(val * factor)
}

pub fn git_parse_unsigned(value: &[u8], max: u64) -> Option<u64> {
    // Negative values would be accepted by strtoumax().
    if value.contains(&b'-') {
        return fail(libc::EINVAL);
    }
    let d = scan_digits(value, 0);
    if d.overflow {
        return fail(libc::ERANGE);
    }
    if d.len == 0 {
        return fail(libc::EINVAL);
    }
    let Some(factor) = get_unit_factor(&value[d.len..]) else {
        return fail(libc::EINVAL);
    };
    match factor.checked_mul(d.value) {
        Some(v) if v <= max => Some(v),
        _ => fail(libc::ERANGE),
    }
}

pub fn git_parse_int(value: &[u8]) -> Option<i32> {
    git_parse_signed(value, i32::MAX.into()).map(|v| v as i32)
}

pub fn git_parse_int64(value: &[u8]) -> Option<i64> {
    git_parse_signed(value, i64::MAX)
}

pub fn git_parse_uint(value: &[u8]) -> Option<u32> {
    git_parse_unsigned(value, u32::MAX.into()).map(|v| v as u32)
}

/// `unsigned long` is 64 bits wide on every supported platform.
pub fn git_parse_ulong(value: &[u8]) -> Option<u64> {
    git_parse_unsigned(value, u64::MAX)
}

pub fn git_parse_ssize_t(value: &[u8]) -> Option<isize> {
    git_parse_signed(value, isize::MAX as i64).map(|v| v as isize)
}

/// Upstream limits this to the maximum of the signed type.
pub fn git_parse_size_t(value: &[u8]) -> Option<usize> {
    git_parse_unsigned(value, isize::MAX as u64).map(|v| v as usize)
}

/// Hexadecimal floats: `0x1.8p3`. `s` starts after the prefix. Returns the
/// value, the bytes consumed and whether the mantissa was non-zero.
fn scan_hex_float(s: &[u8]) -> Option<(f64, usize, bool)> {
    let (mut mant, mut exp, mut i) = (0u64, 0i64, 0);
    let (mut digits, mut point) = (false, false);
    while let Some(&c) = s.get(i) {
        if c == b'.' && !point {
            point = true;
        } else if let Some(v) = char::from(c).to_digit(16) {
            digits = true;
            if mant >> 60 == 0 {
                mant = mant << 4 | u64::from(v);
                exp -= if point { 4 } else { 0 };
            } else {
                // Keep a sticky bit so that rounding stays correct.
                mant |= u64::from(v != 0);
                exp += if point { 0 } else { 4 };
            }
        } else {
            break;
        }
        i += 1;
    }
    if !digits {
        return None;
    }
    if matches!(s.get(i), Some(b'p' | b'P')) {
        let (sign, start) = match s.get(i + 1) {
            Some(b'-') => (-1, i + 2),
            Some(b'+') => (1, i + 2),
            _ => (1, i + 1),
        };
        let n = s[start..].iter().take_while(|c| c.is_ascii_digit()).count();
        if n > 0 {
            let e = s[start..start + n].iter().fold(0i64, |e, c| (e * 10 + i64::from(c - b'0')).min(1 << 40));
            exp += sign * e;
            i = start + n;
        }
    }
    let nonzero = mant != 0;
    let mut v = mant as f64;
    // Scale in steps that are exact unless the final result is subnormal.
    let mut e = if nonzero { exp.clamp(-3000, 3000) } else { 0 };
    while e > 0 {
        let step = e.min(1000);
        v *= 2f64.powi(step as i32);
        e -= step;
    }
    while e < 0 {
        let step = (-e).min(1000);
        v *= 2f64.powi(-step as i32);
        e += step;
    }
    Some((v, i, nonzero))
}

/// `strtod()`: the value and the bytes consumed; sets `ERANGE` like C.
pub fn strtod(s: &[u8]) -> (f64, usize) {
    let mut start = skip_space(s);
    let negative = s.get(start) == Some(&b'-');
    if matches!(s.get(start), Some(b'-' | b'+')) {
        start += 1;
    }
    let sign = if negative { -1.0 } else { 1.0 };
    let t = &s[start..];
    let word = |w: &[u8]| t.len() >= w.len() && t[..w.len()].eq_ignore_ascii_case(w);
    if word(b"infinity") {
        return (sign * f64::INFINITY, start + 8);
    }
    if word(b"inf") {
        return (sign * f64::INFINITY, start + 3);
    }
    if word(b"nan") {
        let tail = &t[3..];
        let n = tail.iter().skip(1).take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_').count();
        let paren = tail.first() == Some(&b'(') && tail.get(n + 1) == Some(&b')');
        return (f64::NAN, start + 3 + if paren { n + 2 } else { 0 });
    }
    let (v, len, nonzero) = match word(b"0x").then(|| scan_hex_float(&t[2..])).flatten() {
        Some((v, len, nonzero)) => (v, len + 2, nonzero),
        None => {
            let digits = |from: usize| t[from..].iter().take_while(|c| c.is_ascii_digit()).count();
            let int = digits(0);
            let mut len = int;
            if t.get(len) == Some(&b'.') {
                let frac = digits(len + 1);
                if int + frac > 0 {
                    len += 1 + frac;
                }
            }
            if len == 0 {
                return (0.0, 0);
            }
            let nonzero = t[..len].iter().any(|c| (b'1'..=b'9').contains(c));
            if matches!(t.get(len), Some(b'e' | b'E')) {
                let from = len + 1 + usize::from(matches!(t.get(len + 1), Some(b'-' | b'+')));
                let exp = if from <= t.len() { digits(from) } else { 0 };
                if exp > 0 {
                    len = from + exp;
                }
            }
            let text = std::str::from_utf8(&t[..len]).expect("only ASCII was scanned");
            (text.parse::<f64>().expect("valid decimal float"), len, nonzero)
        }
    };
    if v.is_infinite() || (nonzero && v < f64::MIN_POSITIVE) {
        set_errno(libc::ERANGE);
    }
    (sign * v, start + len)
}

pub fn git_parse_double(value: &[u8]) -> Option<f64> {
    set_errno(0);
    let (val, len) = strtod(value);
    if crate::usage::errno() == libc::ERANGE {
        return None;
    }
    if len == 0 {
        return fail(libc::EINVAL);
    }
    match get_unit_factor(&value[len..]) {
        Some(factor) => Some(val * factor as f64),
        None => fail(libc::EINVAL),
    }
}

/// `None` as the value means "no value given", which is true.
pub fn git_parse_maybe_bool_text(value: Option<&[u8]>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    let is = |words: [&[u8]; 3]| words.iter().any(|w| value.strcaseeq(w));
    if value.is_empty() || is([b"false", b"no", b"off"]) {
        Some(false)
    } else if is([b"true", b"yes", b"on"]) {
        Some(true)
    } else {
        None
    }
}

/// Like `git_config_bool()`, but returns `None` instead of dying.
pub fn git_parse_maybe_bool(value: Option<&[u8]>) -> Option<bool> {
    git_parse_maybe_bool_text(value).or_else(|| git_parse_int(value?).map(|v| v != 0))
}

pub fn git_env_bool(k: &str, def: bool) -> bool {
    match getenv(k) {
        None => def,
        Some(v) => git_parse_maybe_bool(Some(&v))
            .unwrap_or_else(|| die!("bad boolean environment value '{}' for '{}'", b(&v), k)),
    }
}

pub fn git_env_ulong(k: &str, val: u64) -> u64 {
    match getenv(k) {
        None => val,
        Some(v) => git_parse_ulong(&v).unwrap_or_else(|| die!("failed to parse {}", k)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::errno;

    #[test]
    fn signed_ranges_and_units() {
        assert_eq!(git_parse_int(b"-234k"), Some(-239616));
        assert_eq!(git_parse_int(b" 0x10"), Some(16));
        assert_eq!(git_parse_int(b"010"), Some(8));
        assert_eq!(git_parse_int(b"2g"), None);
        assert_eq!(errno(), libc::ERANGE);
        assert_eq!(git_parse_int(b"-2g"), Some(i32::MIN));
        assert_eq!(git_parse_int64(b"-9223372036854775808"), Some(i64::MIN));
        assert_eq!(git_parse_int64(b"9223372036854775808"), None);
        assert_eq!(errno(), libc::ERANGE);
        for bad in [&b""[..], b"k", b"1kb", b"0x", b"1 ", b"-"] {
            assert_eq!(git_parse_int(bad), None, "{bad:?}");
            assert_eq!(errno(), libc::EINVAL, "{bad:?}");
        }
    }

    #[test]
    fn unsigned_ranges_and_units() {
        assert_eq!(git_parse_ulong(b"3g"), Some(3 << 30));
        assert_eq!(git_parse_ulong(b"18446744073709551615"), Some(u64::MAX));
        assert_eq!(git_parse_ulong(b"18446744073709551616"), None);
        assert_eq!(errno(), libc::ERANGE);
        assert_eq!(git_parse_ulong(b"-1"), None);
        assert_eq!(errno(), libc::EINVAL);
        assert_eq!(git_parse_size_t(b"9223372036854775808"), None);
        assert_eq!(git_parse_unsigned(b"64k", 65535), None);
    }

    #[test]
    fn booleans() {
        assert_eq!(git_parse_maybe_bool(None), Some(true));
        assert_eq!(git_parse_maybe_bool(Some(b"")), Some(false));
        assert_eq!(git_parse_maybe_bool(Some(b"YES")), Some(true));
        assert_eq!(git_parse_maybe_bool(Some(b"off")), Some(false));
        assert_eq!(git_parse_maybe_bool(Some(b"-2")), Some(true));
        assert_eq!(git_parse_maybe_bool(Some(b"maybe")), None);
        assert_eq!(git_parse_maybe_bool_text(Some(b"1")), None);
    }

    #[test]
    fn doubles() {
        assert_eq!(git_parse_double(b"1.5k"), Some(1536.0));
        assert_eq!(git_parse_double(b" -.5e1"), Some(-5.0));
        assert_eq!(git_parse_double(b"0x1.8p3"), Some(12.0));
        assert_eq!(git_parse_double(b"0x"), None);
        assert_eq!(git_parse_double(b"1e999"), None);
        assert_eq!(errno(), libc::ERANGE);
        assert_eq!(git_parse_double(b"."), None);
        assert_eq!(errno(), libc::EINVAL);
        assert_eq!(strtod(b"1e+"), (1.0, 1));
        assert_eq!(strtod(b"nan(x)y").1, 6);
        assert_eq!(git_parse_double(b"-inf"), Some(f64::NEG_INFINITY));
    }
}
