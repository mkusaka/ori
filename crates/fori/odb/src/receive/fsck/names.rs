use super::{HashKind, Report, Result, Special};

// Ignored characters from Git utf8.c:next_hfs_char.
fn hfs(name: &[u8], canonical: &[u8]) -> bool {
    !name.is_ascii() && std::str::from_utf8(name).is_ok_and(|s| {
        s.chars().filter(|c| !matches!(c,'\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'))
            .map(|c| c.to_ascii_lowercase()).eq(canonical.iter().copied().map(char::from))
    })
}
fn filename(name: &[u8]) -> &[u8] {
    let mut name = name.split(|&c| c == b':').next().unwrap_or_default();
    while let Some((b'.' | b' ', rest)) = name.split_last() {
        name = rest;
    }
    name
}
fn is_git(name: &[u8]) -> bool {
    let part = filename(name.split(|b| matches!(b, b'/' | b'\\')).next().unwrap_or_default());
    part.eq_ignore_ascii_case(b".git") || part.eq_ignore_ascii_case(b"git~1")
}
// Short-name rules and fallback prefixes from Git path.c:is_ntfs_dot_generic.
fn alias(name: &[u8], long: &[u8], prefix: &[u8; 6]) -> bool {
    let part = filename(name);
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

pub(super) fn classify<H: HashKind>(name: &[u8], symlink: bool, policy: &Report<'_, H>) -> Result<Option<Special>> {
    let mut git = is_git(name) || hfs(name, b".git");
    let mut modules = alias(name, b".gitmodules", b"gi7eba") || hfs(name, b".gitmodules");
    if let Some(i) = memchr::memrchr(b'\\', name) {
        modules |= alias(name.split_at(i + 1).1, b".gitmodules", b"gi7eba");
        git |= name.split(|&c| c == b'\\').skip(1).any(is_git);
    }
    if git {
        policy.issue("hasdotgit")?;
    }
    let attrs = alias(name, b".gitattributes", b"gi7d29") || hfs(name, b".gitattributes");
    if symlink {
        if modules {
            policy.issue("gitmodulessymlink")?;
        }
        if attrs {
            policy.issue("gitattributessymlink")?;
        }
        if alias(name, b".gitignore", b"gi250a") || hfs(name, b".gitignore") {
            policy.issue("gitignoresymlink")?;
        }
        if alias(name, b".mailmap", b"maba30") || hfs(name, b".mailmap") {
            policy.issue("mailmapsymlink")?;
        }
        Ok(None)
    } else if modules {
        Ok(Some(Special::Modules))
    } else if attrs {
        Ok(Some(Special::Attributes))
    } else {
        Ok(None)
    }
}
