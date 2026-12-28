use crate::{Error, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RepoPath<'a>(&'a [u8]);

impl<'a> RepoPath<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        Self::checked(bytes, cfg!(target_os = "macos"), true)
    }

    pub fn checked(bytes: &'a [u8], protect_hfs: bool, protect_ntfs: bool) -> Result<Self> {
        for part in bytes.split(|b| *b == b'/') {
            if matches!(part, b"" | b"." | b"..")
                || memchr::memchr(0, part).is_some()
                || part.eq_ignore_ascii_case(b".git")
                || (protect_ntfs && part.split(|b| *b == b'\\').any(ntfs_git))
                || (protect_hfs && hfs_git(part))
            {
                return Err(Error::invalid("invalid repository path"));
            }
        }
        Ok(Self(bytes))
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

fn hfs_git(part: &[u8]) -> bool {
    if part.is_ascii() {
        return false;
    }
    // Ignored code points from Git utf8.c:next_hfs_char.
    std::str::from_utf8(part).is_ok_and(|s| s.chars().filter(|&c| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')).map(|c| c.to_ascii_lowercase()).eq(".git".chars()))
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
