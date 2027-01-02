use crate::{Error, Result};

/// Append a C-quoted operand and return the bytes following its closing quote.
/// The caller decides which separators and decoded bytes are legal.
pub fn unquote_into<'a>(input: &'a [u8], out: &mut Vec<u8>) -> Option<&'a [u8]> {
    let mut bytes = input.strip_prefix(b"\"")?.iter();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'"' => return Some(bytes.as_slice()),
            b'\\' => out.push(match *bytes.next()? {
                b'a' => 7,
                b'b' => 8,
                b't' => 9,
                b'n' => 10,
                b'v' => 11,
                b'f' => 12,
                b'r' => 13,
                b @ (b'\\' | b'"') => b,
                n @ b'0'..=b'3' => {
                    let mut digit = || bytes.next().copied().filter(|c| matches!(c, b'0'..=b'7')).map(|c| c - b'0');
                    ((n - b'0') << 6) | (digit()? << 3) | digit()?
                }
                _ => return None,
            }),
            _ => out.push(byte),
        }
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RepoPath<'a>(&'a [u8]);

impl<'a> RepoPath<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        Self::checked(bytes, cfg!(target_os = "macos"), true)
    }

    pub fn checked(bytes: &'a [u8], protect_hfs: bool, protect_ntfs: bool) -> Result<Self> {
        let invalid = || Error::invalid("invalid repository path");
        // Tracked scans check one leaf at a time. Prove all three absent
        // delimiters together instead of starting three searches per leaf.
        if memchr::memchr3(0, b'/', b'\\', bytes).is_none() {
            let git = if protect_ntfs { ntfs_git(bytes) } else { bytes.eq_ignore_ascii_case(b".git") };
            return if matches!(bytes, b"" | b"." | b"..") || git || (protect_hfs && hfs_alias(bytes, b".git")) {
                Err(invalid())
            } else {
                Ok(Self(bytes))
            };
        }
        if memchr::memchr(0, bytes).is_some() {
            return Err(invalid());
        }
        let backslash = protect_ntfs && memchr::memchr(b'\\', bytes).is_some();
        let protect_hfs = protect_hfs && !bytes.is_ascii();
        let mut start = 0;
        for end in memchr::memchr_iter(b'/', bytes).chain(std::iter::once(bytes.len())) {
            let part = &bytes[start..end];
            start = end + 1;
            let git = if backslash {
                part.split(|&b| b == b'\\').any(ntfs_git)
            } else if protect_ntfs {
                ntfs_git(part)
            } else {
                part.eq_ignore_ascii_case(b".git")
            };
            if matches!(part, b"" | b"." | b"..") || git || (protect_hfs && hfs_alias(part, b".git")) {
                return Err(invalid());
            }
        }
        Ok(Self(bytes))
    }

    /// A .gitmodules blob is legal, but its symlink aliases must never
    /// become index entries (Git read-cache.c:verify_path_internal).
    pub fn check_symlink(self, protect_hfs: bool, protect_ntfs: bool) -> Result<()> {
        let leaf = self.0.rsplit(|&b| b == b'/').next().unwrap_or_default();
        if self.0.split(|&b| b == b'/').any(|part| part.eq_ignore_ascii_case(b".gitmodules"))
            || (protect_hfs && hfs_alias(leaf, b".gitmodules"))
            || (protect_ntfs
                && leaf.rsplit(|&b| b == b'\\').next().is_some_and(|name| ntfs_alias(name, b".gitmodules", b"gi7eba")))
        {
            return Err(Error::invalid(format!("invalid path '{}'", String::from_utf8_lossy(self.0))));
        }
        Ok(())
    }

    pub fn as_bytes(self) -> &'a [u8] {
        self.0
    }
}

fn ntfs_git(part: &[u8]) -> bool {
    let Some((first, rest)) = part.split_first() else { return false };
    let name: &[u8] = if *first == b'.' {
        b"git"
    } else if first.eq_ignore_ascii_case(&b'g') {
        b"it~1"
    } else {
        return false;
    };
    rest.split_at_checked(name.len()).is_some_and(|(prefix, suffix)| {
        prefix.eq_ignore_ascii_case(name)
            && matches!(suffix.iter().find(|&&c| !matches!(c, b' ' | b'.')), None | Some(b':'))
    })
}

// Short-name rules from Git path.c:is_ntfs_dot_generic.
pub fn ntfs_alias(name: &[u8], long: &[u8], prefix: &[u8; 6]) -> bool {
    let mut part = name.split(|&c| c == b':').next().unwrap_or_default();
    while let Some((b'.' | b' ', rest)) = part.split_last() {
        part = rest;
    }
    if part.eq_ignore_ascii_case(long) {
        return true;
    }
    if part.len() != 8 {
        return false;
    }
    let Some((head, suffix)) = part.split_at_checked(6) else { return false };
    if matches!(suffix, [b'~', b'1'..=b'4']) && long.get(1..7).is_some_and(|s| s.eq_ignore_ascii_case(head)) {
        return true;
    }
    let Some(n) = memchr::memchr(b'~', part) else { return false };
    let (left, right) = part.split_at(n);
    prefix.get(..n).is_some_and(|p| p.eq_ignore_ascii_case(left))
        && matches!(right,[b'~',b'1'..=b'9',more @ ..] if more.iter().all(u8::is_ascii_digit))
}

pub fn hfs_alias(part: &[u8], canonical: &[u8]) -> bool {
    if part.is_ascii() {
        return false;
    }
    // Ignored code points from Git utf8.c:next_hfs_char.
    std::str::from_utf8(part).is_ok_and(|s| s.chars().filter(|&c| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')).map(|c| c.to_ascii_lowercase()).eq(canonical.iter().copied().map(char::from)))
}

#[test]
fn symlinks() -> Result<()> {
    for name in [
        b".gitmodules".as_slice(),
        b"x/.Gitmodules .",
        b"gitmod~4",
        b"gi7eba~1",
        b"dir\\GI7EB~12:foo",
        ".\u{200c}gitmodules".as_bytes(),
    ] {
        assert!(RepoPath::new(name)?.check_symlink(true, true).is_err());
    }
    for name in [b"gitmod~5".as_slice(), b".gitmodules.txt", b"gitmodules/link"] {
        RepoPath::new(name)?.check_symlink(true, true)?;
    }
    Ok(())
}

#[test]
fn component_checks_agree_with_the_unspecialized_walk() {
    let parts: &[&[u8]] = &[
        b"",
        b".",
        b"..",
        b"leaf",
        b"a\0b",
        b".GiT",
        b".git\\data",
        b"root\\GIT~1 .:stream",
        b"GIT~10",
        b".github",
        b".git ",
        ".\u{200d}git".as_bytes(),
        b"\xff",
    ];
    let check = |path: &[u8]| {
        for protect_hfs in [false, true] {
            for protect_ntfs in [false, true] {
                let invalid = path.split(|&c| c == b'/').any(|part| {
                    matches!(part, b"" | b"." | b"..")
                        || part.contains(&0)
                        || part.eq_ignore_ascii_case(b".git")
                        || protect_ntfs && part.split(|&c| c == b'\\').any(ntfs_git)
                        || protect_hfs && hfs_alias(part, b".git")
                });
                assert_eq!(RepoPath::checked(path, protect_hfs, protect_ntfs).is_err(), invalid, "{path:?}");
            }
        }
    };
    for &a in parts {
        check(a);
        for &b in parts {
            check(&[a, b"/", b].concat());
        }
    }
}

#[test]
fn components() {
    for bad in [
        b"".as_slice(),
        b"/a",
        b"a/",
        b"a//b",
        b"a/./b",
        b"../x",
        b"a\0b",
        b"a/.GiT/b",
        b"GIT~1 .:foo",
        b"a\\.git\\b",
        ".g\u{200d}it".as_bytes(),
    ] {
        assert!(RepoPath::checked(bad, true, true).is_err(), "{bad:?}");
    }
    for good in [b"a/\xff".as_slice(), b".github", b"a/.gitignore", b"...", b"git~10"] {
        assert_eq!(RepoPath::new(good).map(RepoPath::as_bytes).ok(), Some(good));
    }
}
