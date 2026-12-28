use super::{Error, Fsck, HashKind, Id, Result};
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
            let value = value.ok_or_else(|| Error::invalid("fsck setting needs a value"))?;
            self.setting::<H>(name, value, cwd)?;
        }
        Ok(())
    }
    pub fn setting<H: HashKind>(&mut self, name: &[u8], value: &[u8], cwd: &Path) -> Result<()> {
        if name.eq_ignore_ascii_case(b"skiplist") {
            let path = cwd.join(std::ffi::OsStr::from_bytes(value));
            let data = std::fs::read(&path).map_err(|e| Error::io("read fsck skip list", &path, e))?;
            for line in data.split(|&b| b == b'\n') {
                let line = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
                if !line.is_empty() {
                    self.skip.insert(Id::<H>::parse(line)?.as_bytes().to_vec());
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
