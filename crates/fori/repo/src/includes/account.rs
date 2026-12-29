//! Static glibc may load dynamic NSS modules on a passwd miss. Keep those
//! modules and their matching libc together in the system lookup process.
use fori_core::{Error, Result};

#[cfg(all(target_os = "linux", target_env = "gnu", target_feature = "crt-static"))]
pub(super) fn named_home(user: &str) -> Result<Option<std::ffi::OsString>> {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, process::Command};

    // No repository-controlled PATH, loader environment or option parsing.
    let result = fori_core::child::output(Command::new("/usr/bin/getent").env_clear().args(["--", "passwd", user]))
        .map_err(|_| Error::unsupported("system account lookup unavailable"))?;
    match result.status.code() {
        Some(0) => Ok(Some(OsString::from_vec(home_field(user.as_bytes(), &result.stdout)?.to_vec()))),
        Some(2) => Ok(None),
        _ => Err(Error::unsupported("system account lookup failed")),
    }
}

fn home_field<'a>(user: &[u8], line: &'a [u8]) -> Result<&'a [u8]> {
    let invalid = || Error::unsupported("unexpected system account record");
    let row = line.strip_suffix(b"\n").ok_or_else(invalid)?;
    if row.contains(&b'\n') || row.contains(&0) {
        return Err(invalid());
    }
    let mut fields = row.split(|&b| b == b':');
    if fields.next() != Some(user) {
        // getent interprets decimal keys as UIDs, not login names.
        return Err(Error::unsupported("system account name mismatch"));
    }
    let home = fields.nth(4).ok_or_else(invalid)?;
    if fields.next().is_none() || fields.next().is_some() {
        return Err(invalid());
    }
    Ok(home)
}

#[test]
fn validates_account_record() -> Result<()> {
    let row = b"test:x:42:42:Example:/home/t\xff:/bin/sh\n";
    assert_eq!(home_field(b"test", row)?, b"/home/t\xff");
    assert!(home_field(b"42", row).is_err());
    assert!(home_field(b"test", b"test:x:42:42:Example:/home/example\n").is_err());
    assert!(home_field(b"test", b"test:x:42:42:Example:/home/example:/bin/sh\nextra\n").is_err());
    Ok(())
}
