use super::{Error, Fsck, HashKind, Id, Result};
use std::io::{Write, stderr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub enum FsckScope {
    Local,
    Fetch,
    Receive,
}

impl Fsck {
    /// Each transport has its own message settings, with no fallback to fsck.*.
    pub fn configure<'a, H: HashKind>(
        &mut self,
        scope: FsckScope,
        cwd: &Path,
        entries: impl IntoIterator<Item = (&'a [u8], Option<&'a [u8]>)>,
    ) -> Result<()> {
        let prefix = match scope {
            FsckScope::Local => b"fsck.".as_slice(),
            FsckScope::Fetch => b"fetch.fsck.",
            FsckScope::Receive => b"receive.fsck.",
        };
        for (key, value) in entries {
            let Some(name) = key.strip_prefix(prefix) else {
                continue;
            };
            if !matches!(scope, FsckScope::Local)
                && !name.eq_ignore_ascii_case(b"skiplist")
                && !super::MESSAGES.iter().any(|id| name.eq_ignore_ascii_case(id.as_bytes()))
            {
                let verb = if matches!(scope, FsckScope::Fetch) { "Skipping" } else { "skipping" };
                let _ = writeln!(stderr().lock(), "warning: {verb} unknown msg id '{}'", String::from_utf8_lossy(name));
                continue;
            }
            let value = value.ok_or_else(|| {
                let key = String::from_utf8_lossy(key);
                let _ = writeln!(stderr().lock(), "error: missing value for '{key}'");
                Error::invalid(format!("unable to parse '{key}' from command-line config"))
            })?;
            self.setting::<H>(name, value, cwd)?;
        }
        Ok(())
    }
    pub fn setting<H: HashKind>(&mut self, name: &[u8], value: &[u8], cwd: &Path) -> Result<()> {
        if name.eq_ignore_ascii_case(b"skiplist") {
            let path = cwd.join(std::ffi::OsStr::from_bytes(value));
            let data = std::fs::read(&path).map_err(|_| {
                Error::invalid(format!("could not open object name list: {}", String::from_utf8_lossy(value)))
            })?;
            for line in data.split(|&b| b == b'\n') {
                let line = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
                if !line.is_empty() {
                    let id = Id::<H>::from_hex(line).ok_or_else(|| {
                        Error::invalid(format!("invalid object name: {}", String::from_utf8_lossy(line)))
                    })?;
                    self.skip.insert(id.as_bytes().to_vec());
                }
            }
            return Ok(());
        }
        let bad = |_| Error::invalid("invalid fsck setting");
        self.set(std::str::from_utf8(name).map_err(bad)?, std::str::from_utf8(value).map_err(bad)?)
    }
    pub(super) fn skipped<H: HashKind>(&self, id: &Id<H>) -> bool {
        self.skip.contains(id.as_bytes())
    }
}
