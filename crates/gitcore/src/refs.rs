//! References. Ported from refs.c; only names and formats so far.

use crate::hash::ObjectId;
use crate::lockfile::LOCK_SUFFIX;
use crate::odb::split_uri;
use crate::repository::{RefStorageFormat, Repository};

impl RefStorageFormat {
    pub fn by_name(name: &[u8]) -> Option<RefStorageFormat> {
        match name {
            b"files" => Some(RefStorageFormat::Files),
            b"reftable" => Some(RefStorageFormat::Reftable),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RefStorageFormat::Unknown => "unknown",
            RefStorageFormat::Files => "files",
            RefStorageFormat::Reftable => "reftable",
        }
    }

    /// Splits `<format>[://<payload>]`; the format is `Unknown` if there is
    /// no such format.
    pub fn by_uri(uri: &[u8]) -> (RefStorageFormat, Option<Vec<u8>>) {
        let (name, payload) = split_uri(uri);
        (Self::by_name(name).unwrap_or_default(), payload.map(<[u8]>::to_vec))
    }
}

/// How to handle various characters in reference names:
/// - 0: an acceptable character
/// - 1: end of component
/// - 2: `.`, look for a preceding `.` to reject `..`
/// - 3: `{`, look for a preceding `@` to reject `@{`
/// - 4: a bad character: ASCII control characters and `:?[\\^~`, space and tab
/// - 5: `*`, reject unless `REFNAME_REFSPEC_PATTERN` is set
#[rustfmt::skip]
static REFNAME_DISPOSITION: [u8; 128] = [
    1, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 2, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 4,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 4, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 4, 4,
];

pub const REFNAME_ALLOW_ONELEVEL: u32 = 1;
pub const REFNAME_REFSPEC_PATTERN: u32 = 2;

/// Length of the first component of `refname`; 0 if it is empty and `None` if
/// it is not legal. With `sanitized`, problems are replaced instead.
fn check_refname_component(refname: &[u8], flags: &mut u32, mut sanitized: Option<&mut Vec<u8>>) -> Option<usize> {
    let component_start = sanitized.as_ref().map_or(0, |s| s.len());
    let mut last = 0;
    let mut len = 0;
    loop {
        let ch = refname.get(len).copied().unwrap_or(0);
        let disposition = REFNAME_DISPOSITION.get(usize::from(ch)).copied().unwrap_or(0);
        if disposition == 1 {
            break;
        }
        if let Some(s) = sanitized.as_deref_mut() {
            s.push(ch);
        }
        let bad = match disposition {
            2 => last == b'.',
            3 => last == b'@',
            4 => true,
            5 => {
                // Accept only a single asterisk for one side of a refspec.
                let allowed = *flags & REFNAME_REFSPEC_PATTERN != 0;
                *flags &= !REFNAME_REFSPEC_PATTERN;
                !allowed
            }
            _ => false,
        };
        if bad {
            let s = sanitized.as_deref_mut()?;
            s.pop();
            if disposition != 2 {
                s.push(b'-');
            }
        }
        last = ch;
        len += 1;
    }
    if len == 0 {
        return Some(0);
    }
    if refname[0] == b'.' {
        sanitized.as_deref_mut()?[component_start] = b'-';
    }
    if refname[..len].ends_with(LOCK_SUFFIX) {
        let s = sanitized?;
        while s.ends_with(LOCK_SUFFIX) {
            s.truncate(s.len() - LOCK_SUFFIX.len());
        }
    }
    Some(len)
}

fn check_or_sanitize_refname(mut refname: &[u8], mut flags: u32, mut sanitized: Option<&mut Vec<u8>>) -> bool {
    if refname == b"@" {
        match sanitized.as_deref_mut() {
            Some(s) => s.push(b'-'),
            None => return false,
        }
    }
    let mut component_count = 0;
    let len = loop {
        if let Some(s) = sanitized.as_deref_mut() {
            crate::strbuf::complete(s, b'/');
        }
        let Some(len) = check_refname_component(refname, &mut flags, sanitized.as_deref_mut()) else {
            return false;
        };
        if len == 0 && sanitized.is_none() {
            return false;
        }
        component_count += 1;
        if refname.get(len).is_none_or(|&c| c == 0) {
            break len;
        }
        refname = &refname[len + 1..];
    };
    if len > 0 && refname[len - 1] == b'.' && sanitized.is_none() {
        return false;
    }
    flags & REFNAME_ALLOW_ONELEVEL != 0 || component_count >= 2
}

/// Whether `refname` is well-formed.
pub fn check_refname_format(refname: &[u8], flags: u32) -> bool {
    check_or_sanitize_refname(refname, flags, None)
}

/// Appends a usable replacement for `refname`.
pub fn sanitize_refname_component(refname: &[u8], out: &mut Vec<u8>) {
    if !check_or_sanitize_refname(refname, REFNAME_ALLOW_ONELEVEL, Some(out)) {
        BUG!("sanitizing refname '{}' check returned error", crate::usage::b(refname));
    }
}

/// The branch `HEAD` points at, for `onbranch:` conditions.
pub fn head_branch_for_config(_repo: &'static Repository) -> Option<Vec<u8>> {
    die!("not ported: reading HEAD for an includeIf \"onbranch:\" condition")
}

/// `refs_for_each_replace_ref()`: calls `cb` with the original name, its
/// replacement and the reference name. Until the reference backends are ported,
/// this only recognizes repositories that cannot have any.
pub fn for_each_replace_ref(r: &'static Repository, _cb: &mut dyn FnMut(&ObjectId, &ObjectId, &[u8])) {
    let dir = r.common_dir();
    let mut packed = Vec::new();
    let has_packed = crate::strbuf::read_file(&mut packed, &[dir, b"/packed-refs"].concat()) >= 0
        && packed.windows(14).any(|w| w == b" refs/replace/");
    if has_packed
        || crate::abspath::is_directory(&[dir, b"/refs/replace"].concat())
        || crate::abspath::is_directory(&[dir, b"/reftable"].concat())
        || crate::wrapper::getenv("GIT_REFERENCE_BACKEND").is_some()
    {
        die!("not ported: reading replace references")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Cases from upstream t1402-check-ref-format.sh.
    #[test]
    fn format() {
        for (name, flags, want) in [
            ("", 0, false),
            ("/", 0, false),
            ("foo/bar/baz", 0, true),
            ("refs///heads/foo", 0, false),
            ("heads/foo/", 0, false),
            ("///heads/foo", 0, false),
            ("foo", 0, false),
            ("foo", REFNAME_ALLOW_ONELEVEL, true),
            ("foo/bar/.", 0, false),
            ("foo/.bar/baz", 0, false),
            ("heads/foo..bar", 0, false),
            ("heads/foo?bar", 0, false),
            ("foo./bar", 0, true),
            ("heads/foo.lock", 0, false),
            ("heads///foo.lock", 0, false),
            ("foo.lock/bar", 0, false),
            ("heads/foo@bar", 0, true),
            ("heads/v@{ation", 0, false),
            ("heads/foo\\bar", 0, false),
            ("@", REFNAME_ALLOW_ONELEVEL, false),
            ("foo/*", 0, false),
            ("foo/*", REFNAME_REFSPEC_PATTERN, true),
            ("foo/*/*", REFNAME_REFSPEC_PATTERN, false),
            ("heads/foo\u{7f}", 0, false),
            ("heads/fu\u{df}", 0, true),
        ] {
            assert_eq!(check_refname_format(name.as_bytes(), flags), want, "{name:?}");
        }
    }

    #[test]
    fn sanitize() {
        let clean = |s: &str| {
            let mut out = Vec::new();
            sanitize_refname_component(s.as_bytes(), &mut out);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(clean("a..b"), "a.b");
        assert_eq!(clean(".x"), "-x");
        assert_eq!(clean("a b.lock.lock"), "a-b");
        assert_eq!(clean("v@{1}"), "v@-1}");
    }
}
