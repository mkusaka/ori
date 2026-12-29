//! Publish the first stack without releasing its conventional list lock.
use super::{Installed, Settings, adjust, check_draft};
use crate::table::read_list;
use fori_core::{Error, FileMode, Result, TempFile};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) struct Previous {
    path: PathBuf,
    stamp: fs::Metadata,
}

impl Previous {
    fn save(list: &Path, original: &[u8]) -> Result<Self> {
        let path = list.with_file_name("tables.list.prev");
        let stamp = list.symlink_metadata().map_err(|e| Error::io("inspect tables.list", list, e))?;
        if !stamp.is_file() {
            return Err(Error::invalid("expected a regular tables.list"));
        }
        if read_list(list)? != original {
            return Err(Error::invalid("tables.list changed before paired publication"));
        }
        fs::hard_link(list, &path).map_err(|e| Error::io("save tables.list", &path, e))?;
        Ok(Self { path, stamp })
    }

    fn check(&self, original: &[u8]) -> Result<()> {
        check_draft(&self.path, &self.stamp)?;
        if read_list(&self.path)? != original {
            return Err(Error::invalid("saved tables.list changed during publication"));
        }
        Ok(())
    }

    pub(super) fn discard(self, original: &[u8]) -> Result<()> {
        self.check(original)?;
        fs::remove_file(&self.path).map_err(|e| Error::io("remove saved tables.list", &self.path, e))
    }
}

pub(super) fn commit(
    first: &Installed,
    original: &[u8],
    second: &mut Installed,
    other: &[u8],
    settings: Settings,
) -> Result<Previous> {
    let list = first.lock_path.with_file_name("tables.list");
    // Do not hard-link a live list to a lock file that a user might edit or remove.
    let [(member, _)] = first.tables.as_slice() else { return Err(Error::invalid("expected one linked addition")) };
    let name = member.file_name().ok_or_else(|| Error::invalid("missing linked table name"))?;
    let bytes = [original, name.as_encoded_bytes(), b"\n"].concat();
    let mut next = TempFile::create(list.with_file_name("tables.list.new"), FileMode::Normal)?;
    adjust(next.file(), next.path(), settings.shared)?;
    next.write_all(&bytes).map_err(|e| Error::io("write paired tables.list", next.path(), e))?;
    if let Some(method) = settings.sync {
        fori_core::fsync_with(next.file(), method).map_err(|e| Error::io("sync paired tables.list", next.path(), e))?;
    }
    let stamp = next.file().metadata().map_err(|e| Error::io("inspect paired tables.list", next.path(), e))?;
    // Finish the fallible close before validating either stack for the rename.
    let next = next.close()?;
    let previous = Previous::save(&list, original)?;
    let publish = || {
        previous.check(original)?;
        second.check(other)?;
        first.check(original)?;
        check_draft(&list, &previous.stamp)?;
        check_draft(next.path(), &stamp)?;
        if read_list(next.path())? != bytes {
            return Err(Error::invalid("paired list draft changed during publication"));
        }
        check_draft(next.path(), &stamp)?;
        fs::rename(next.path(), &list).map_err(|e| Error::io("rename to", &list, e))?;
        next.keep();
        Ok(())
    };
    if let Err(error) = publish() {
        // A failed rename can have an ambiguous outcome. Keep the recovery
        // link unless the old inode is still at the live list path.
        if let Err(cleanup) = check_draft(&list, &previous.stamp).and_then(|()| previous.discard(original)) {
            eprintln!("warning: check {}: {cleanup}", list.with_file_name("tables.list.prev").display());
        }
        return Err(error);
    }
    crate::published();

    // Both locks must still exclude writers. Never undo an adopted second list
    // or overwrite an intervening first list, even one with identical contents.
    let check_first = || {
        previous.check(original)?;
        first.check(&bytes)?;
        check_draft(&list, &stamp)
    };
    let restore = |second: &Installed| {
        second.check(other)?;
        check_first()?;
        fs::rename(&previous.path, &list).map_err(|e| Error::io("restore tables.list", &list, e))
    };
    check_first().and_then(|()| second.commit_with(other, restore)).inspect_err(|_| {
        if !matches!(previous.path.try_exists(), Ok(false)) {
            eprintln!("warning: check linked stack recovery at {}", previous.path.display());
        }
    })?;
    Ok(previous)
}
