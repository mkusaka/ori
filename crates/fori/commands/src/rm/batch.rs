use crate::work_path::{self, DirectoryId, Removal, directory_id};
use fori_core::{Error, Reason, Result};
use fori_work::FileStat;
use rustix::{fs, io::Errno};
use std::{collections::HashMap, ops::Range, path::Path};

pub(super) struct Target {
    pub name: Range<usize>,
    pub actual: Option<FileStat>,
}

impl Target {
    fn path<'a>(&self, names: &'a [u8]) -> Result<&'a [u8]> {
        names.get(self.name.clone()).ok_or_else(|| Error::corrupt("removal path"))
    }
}

fn inspect(files: &mut work_path::Siblings, root: &Path, name: &[u8]) -> Result<Option<fs::Stat>> {
    let (dir, leaf) = match files.parent(root, name) {
        Ok(found) => found,
        Err(err) if err.is_not_found() => return Ok(None),
        Err(err) if matches!(err.reason(), Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::NotADirectory) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    match fs::statat(dir, leaf, fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(Error::io("stat", leaf, err.into())),
    }
}

fn changed() -> Error {
    Error::invalid("file changed before removal")
}

struct Alias {
    slot: usize,
    device: i128,
    inode: u64,
}

struct Proof {
    aliases: HashMap<usize, Alias>,
    missing: HashMap<usize, DirectoryId>,
}

// Check the entire batch after filters and index preparation, before the first unlink.
// Chain only selected aliases, using full inode numbers rather than index-width fields.
fn verify(root: &Path, names: &[u8], plan: &[Target]) -> Result<Proof> {
    let mut links = HashMap::new();
    let mut next = HashMap::new();
    let mut missing = HashMap::new();
    let mut files = work_path::Siblings::default();
    for (i, target) in plan.iter().enumerate().rev() {
        if plan.len() == 1 && target.actual.is_some() {
            break;
        }
        let name = target.path(names)?;
        let stat = inspect(&mut files, root, name)?;
        if stat.map(FileStat::from) != target.actual {
            return Err(changed());
        }
        if stat.is_none()
            && name.contains(&b'/')
            && let Ok((parent, _)) = files.parent(root, name)
            && let Ok(stat) = fs::fstat(parent)
        {
            missing.insert(i, directory_id(&stat));
        }
        if let Some(stat) = stat
            && stat.st_nlink > 1
            && !fs::FileType::from_raw_mode(stat.st_mode).is_dir()
            && let Some(later) = links.insert((stat.st_dev, stat.st_ino), i)
        {
            next.insert(i, Alias { slot: later, device: i128::from(stat.st_dev), inode: stat.st_ino });
        }
    }
    Ok(Proof { aliases: next, missing })
}

// An unlink changes ctime and link count on the remaining names. Capture the
// next preimage immediately; never ignore ctime at the next unlink.
fn remaining(root: &Path, name: &[u8], alias: &Alias, mut before: FileStat) -> Result<FileStat> {
    let stat = inspect(&mut Default::default(), root, name)?.ok_or_else(changed)?;
    if i128::from(stat.st_dev) != alias.device || stat.st_ino != alias.inode {
        return Err(changed());
    }
    let now = FileStat::from(stat);
    before.nlink = before.nlink.checked_sub(1).ok_or_else(changed)?;
    before.stat.ctime = now.stat.ctime;
    if now != before {
        return Err(changed());
    }
    Ok(now)
}

// Once a removal succeeds, publish the index even if a later target changed.
// Return that failure separately so publication cannot turn it into success.
pub(super) fn remove(root: &Path, names: &[u8], plan: &mut [Target], keep: &[u8]) -> Result<Option<Error>> {
    let Proof { aliases, missing } = verify(root, names, plan)?;
    let mut removed = false;
    let mut files = work_path::Siblings::default();
    for i in 0..plan.len() {
        let target = plan.get(i).ok_or_else(|| Error::corrupt("removal target"))?;
        let action = match (target.actual, missing.get(&i)) {
            (Some(file), _) => Removal::File(file),
            (None, Some(&parent)) => Removal::Absent(parent),
            (None, None) => continue,
        };
        let name = target.path(names)?;
        // A file still to be removed keeps its directories from being empty.
        let later = match plan.get(i + 1) {
            Some(target) if target.actual.is_some() => target.path(names)?,
            _ => b"",
        };
        if let Err(err) = files.remove_observed(root, name, action, keep, later) {
            let err = if let Reason::Io { action: "remove", source, .. } = err.reason() {
                // Git leaves an obstructing directory intact after a prior success.
                if i != 0 && target.actual.is_some_and(|file| file.mode & 0o170000 == 0o040000) {
                    continue;
                }
                let message = source.to_string();
                let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                Error::invalid(format!("git rm: '{}': {reason}", String::from_utf8_lossy(name)))
            } else {
                err
            };
            return if removed { Ok(Some(err)) } else { Err(err) };
        }
        removed = true;
        if let (Some(later), Removal::File(file)) = (aliases.get(&i), action) {
            let target = plan.get_mut(later.slot).ok_or_else(|| Error::corrupt("removal alias"))?;
            match remaining(root, target.path(names)?, later, file) {
                Ok(now) => target.actual = Some(now),
                Err(err) => return Ok(Some(err)),
            }
        }
    }
    Ok(None)
}
