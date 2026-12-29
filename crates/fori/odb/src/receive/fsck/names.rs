use super::{HashKind, Report, Result, Special};

use fori_core::{hfs_alias as hfs, ntfs_alias as alias};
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
