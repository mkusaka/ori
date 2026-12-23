//! Version number comparison. Ported from versioncmp.c.
//!
//! versioncmp(): copied from string/strverscmp.c in glibc commit
//! ee9247c38a8def24a59eb5cfb7196a98bef8cfdc, reformatted to Git coding
//! style. The implementation is under LGPL-2.1 and Git relicenses it
//! to GPLv2.

use crate::cstdlib::at;
use crate::ctype::isdigit;

// states: S_N: normal, S_I: comparing integral part, S_F: comparing
// fractional parts, S_Z: idem but with leading Zeroes only
const S_N: usize = 0x0;
const S_I: usize = 0x3;
const S_F: usize = 0x6;
const S_Z: usize = 0x9;

// result_type: CMP: return diff; LEN: compare using len_diff/diff
const CMP: i32 = 2;
const LEN: i32 = 3;

struct SuffixMatch {
    conf_pos: i32,
    start: i32,
    len: i32,
}

fn find_better_matching_suffix(tagname: &[u8], suffix: &[u8], start: i32, conf_pos: i32, m: &mut SuffixMatch) {
    // A better match either starts earlier or starts at the same offset but
    // is longer.
    let suffix_len = suffix.len() as i32;
    let end = if m.len < suffix_len { m.start } else { m.start - 1 };
    if let Some(i) = (start..=end).find(|&i| tagname[i as usize..].starts_with(suffix)) {
        *m = SuffixMatch { conf_pos, start: i, len: suffix_len };
    }
}

/// `off` is the offset of the first different character in the two strings
/// `s1` and `s2`. If either contains a prerelease suffix containing that
/// offset or a suffix ends right before that offset, then that string will be
/// forced to be on top.
///
/// If both contain a (different) suffix around that position, their order is
/// determined by the order of those two suffixes in the configuration. If any
/// of the strings contains more than one different suffixes around that
/// position, then that string is sorted according to the contained suffix
/// which starts at the earliest offset in that string. If more than one
/// different contained suffixes start at that earliest offset, then that
/// string is sorted according to the longest of those suffixes.
///
/// Returns the result of the comparison if the suffixes decide it.
fn swap_prereleases(prereleases: &[Vec<u8>], s1: &[u8], s2: &[u8], off: i32) -> Option<i32> {
    let mut match1 = SuffixMatch { conf_pos: -1, start: off, len: -1 };
    let mut match2 = SuffixMatch { conf_pos: -1, start: off, len: -1 };
    for (i, suffix) in prereleases.iter().enumerate() {
        let start = (off - suffix.len() as i32).max(0);
        find_better_matching_suffix(s1, suffix, start, i as i32, &mut match1);
        find_better_matching_suffix(s2, suffix, start, i as i32, &mut match2);
    }
    match (match1.conf_pos, match2.conf_pos) {
        // Neither has a suffix, or both have the same, e.g. "-rc" in
        // "v1.0-rcX" and "v1.0-rcY": the caller should decide based on "X"
        // and "Y".
        (a, b) if a == b => None,
        (a, b) if a >= 0 && b >= 0 => Some(a - b),
        (a, _) if a >= 0 => Some(-1),
        _ => Some(1),
    }
}

/// Chooses between the values of `versionsort.suffix` (`new`) and the older
/// `versionsort.prereleasesuffix` (`old`).
pub fn select_prereleases<T>(new: Option<T>, old: Option<T>) -> Option<T> {
    if new.is_some() && old.is_some() {
        warning!("ignoring {} because {} is set", "versionsort.prereleasesuffix", "versionsort.suffix");
    }
    new.or(old)
}

/// [`versioncmp`] with the suffixes of the configuration.
pub fn versioncmp_configured(s1: &[u8], s2: &[u8]) -> i32 {
    static PRERELEASES: std::sync::OnceLock<Option<Vec<Vec<u8>>>> = std::sync::OnceLock::new();
    versioncmp(s1, s2, || {
        let prereleases = PRERELEASES.get_or_init(|| {
            let config = crate::repository::the_repository().config();
            let list = |key| config.get_string_multi(key).ok().flatten();
            select_prereleases(list("versionsort.suffix"), list("versionsort.prereleasesuffix"))
        });
        prereleases.as_deref()
    })
}

/// Compares `s1` and `s2` as strings holding indices/version numbers,
/// returning less than, equal to or greater than zero.
///
/// `prereleases` supplies the configured suffixes, see
/// [`select_prereleases`]. As upstream reads the configuration lazily, it is
/// only called once the strings are known to differ; the caller caches it.
pub fn versioncmp<'a>(s1: &[u8], s2: &[u8], prereleases: impl FnOnce() -> Option<&'a [Vec<u8>]>) -> i32 {
    // Symbol(s)    0       [1-9]   others
    // Transition   (10) 0  (01) d  (00) x
    #[rustfmt::skip]
    const NEXT_STATE: [usize; 12] = [
        // state   x    d    0
        /* S_N */  S_N, S_I, S_Z,
        /* S_I */  S_N, S_I, S_I,
        /* S_F */  S_N, S_F, S_F,
        /* S_Z */  S_N, S_F, S_Z,
    ];
    #[rustfmt::skip]
    const RESULT_TYPE: [i32; 36] = [
        // state   x/x  x/d  x/0  d/x  d/d  d/0  0/x  0/d  0/0
        /* S_N */  CMP, CMP, CMP, CMP, LEN, CMP, CMP, CMP, CMP,
        /* S_I */  CMP, -1,  -1,  1,   LEN, LEN, 1,   LEN, LEN,
        /* S_F */  CMP, CMP, CMP, CMP, CMP, CMP, CMP, CMP, CMP,
        /* S_Z */  CMP, 1,   1,   -1,  CMP, CMP, -1,  CMP, CMP,
    ];
    // Hint: '0' is a digit too.
    let class = |c: u8| usize::from(c == b'0') + usize::from(isdigit(c));

    let mut i = 0;
    let mut state = S_N + class(at(s1, 0));
    while at(s1, i) == at(s2, i) {
        if at(s1, i) == 0 {
            return 0;
        }
        i += 1;
        state = NEXT_STATE[state] + class(at(s1, i));
    }
    let diff = i32::from(at(s1, i)) - i32::from(at(s2, i));

    if let Some(diff) = prereleases().and_then(|p| swap_prereleases(p, s1, s2, i as i32)) {
        return diff;
    }

    match RESULT_TYPE[state * 3 + class(at(s2, i))] {
        CMP => diff,
        LEN => {
            loop {
                i += 1;
                if !isdigit(at(s1, i)) {
                    break;
                }
                if !isdigit(at(s2, i)) {
                    return 1;
                }
            }
            if isdigit(at(s2, i)) { -1 } else { diff }
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted<'a>(mut tags: Vec<&'a str>, suffixes: &[&str]) -> Vec<&'a str> {
        let suffixes: Vec<Vec<u8>> = suffixes.iter().map(|s| s.as_bytes().to_vec()).collect();
        tags.sort_by(|a, b| versioncmp(a.as_bytes(), b.as_bytes(), || Some(&suffixes)).cmp(&0));
        tags
    }

    #[test]
    fn glibc_ordering() {
        let order = ["000", "00", "01", "010", "09", "0", "1", "9", "10"];
        for w in order.windows(2) {
            assert!(versioncmp(w[0].as_bytes(), w[1].as_bytes(), || None) < 0, "{w:?}");
            assert!(versioncmp(w[1].as_bytes(), w[0].as_bytes(), || None) > 0, "{w:?}");
        }
        assert_eq!(versioncmp(b"1.2", b"1.2", || unreachable!()), 0);
    }

    // The orderings below are the expectations of t7004.
    #[test]
    fn prerelease_suffixes() {
        assert_eq!(sorted(vec!["foo1.10", "foo1.3", "foo1.6"], &[]), ["foo1.3", "foo1.6", "foo1.10"]);
        assert_eq!(
            sorted(vec!["foo1.10", "foo1.3", "foo1.6", "foo1.6-rc1", "foo1.6-rc2"], &["-rc"]),
            ["foo1.3", "foo1.6-rc1", "foo1.6-rc2", "foo1.6", "foo1.10"]
        );
        assert_eq!(
            sorted(vec!["foo1.8", "foo1.8-gamma", "foo1.8-alpha", "foo1.8-beta"], &["-alpha", "-beta", "-gamma"]),
            ["foo1.8-alpha", "foo1.8-beta", "foo1.8-gamma", "foo1.8"]
        );
    }
}
