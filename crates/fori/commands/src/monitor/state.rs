//! Negative evidence belongs to one image and one policy. Never trust the
//! DIRC trailer as identity: it can be zero or left over from another image.
use crate::stage::Snapshot;
use fori_core::{
    FileDigest, FileMode, HashKind, Id, Sha256, TempFile,
    watch::{self, Cursor},
};
use fori_repo::{Ignore, Repository, Scope};
use fori_work::Scan;
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
};

type Digest = <Sha256 as HashKind>::File;
fn field(d: &mut Digest, bytes: &[u8]) {
    d.update(&(bytes.len() as u64).to_be_bytes());
    d.update(bytes);
}

pub(super) struct State {
    file: PathBuf,
    key: Id<Sha256>,
    pub(super) rules: Option<Ignore>,
}

impl State {
    pub(super) fn bind<H: HashKind>(repo: &Repository, base: &Snapshot<H>, git: bool) -> Option<Self> {
        let layout = &repo.layout;
        let root = layout.worktree.as_ref()?;
        let meta = base.metadata.as_ref()?;
        // The witness binds one physical index, not a shared base and delta.
        if base.index.shared_base().is_some()
            || !base.index.racy().is_empty()
            || base.index.conflicts().len() != 0
            || base.index.extension(b"sdir").is_some()
        {
            return None;
        }
        // An external attributes file is not covered by a worktree event.
        for path in [
            Some(PathBuf::from("/etc/gitattributes")),
            fori_repo::global(repo, "core.attributesfile", "attributes").ok()?,
            Some(layout.common_dir.join("info/attributes")),
        ]
        .into_iter()
        .flatten()
        {
            if path.try_exists().ok()? {
                return None;
            }
        }
        let mut d = Digest::default();
        d.update(b"fori-clean-v2");
        d.update(&[u8::from(git)]);
        for path in [root, &layout.git_dir, &layout.common_dir, &layout.index_file] {
            field(&mut d, path.as_os_str().as_bytes());
        }
        let name = d.finish();
        let file = watch::private_dir().ok()?.join(format!("clean-{name}"));
        let mut d = Digest::default();
        d.update(name.as_bytes());
        for path in [root, &layout.git_dir, &layout.common_dir] {
            let m = path.metadata().ok()?;
            d.update(&m.dev().to_be_bytes());
            d.update(&m.ino().to_be_bytes());
        }
        d.update(&meta.dev().to_be_bytes());
        d.update(&meta.ino().to_be_bytes());
        for t in [meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()] {
            d.update(&t.to_be_bytes());
        }
        for (_, key, value) in repo.config.entries() {
            if key.starts_with(b"filter.") {
                return None;
            }
            field(&mut d, key);
            d.update(&[u8::from(value.is_some())]);
            if let Some(value) = value {
                field(&mut d, value);
            }
        }
        field(&mut d, b"");
        // Worktree rules are covered by the interval. These two sources
        // may live anywhere, including inside the excluded Git directory.
        let rules = Ignore::open_with(repo, |scope, _, bytes| {
            d.update(&[if scope == Scope::Global { 1 } else { 2 }]);
            field(&mut d, bytes);
            Ok(())
        })
        .ok()?;
        d.update(&[0]);
        field(&mut d, base.index.as_bytes());
        Some(Self { file, key: d.finish(), rules: Some(rules) })
    }

    fn check(&self, cursor: Cursor) -> Option<Id<Sha256>> {
        let mut buf = Vec::with_capacity(24);
        cursor.write(&mut buf).ok()?;
        let mut d = Digest::default();
        d.update(self.key.as_bytes());
        d.update(&buf);
        Some(d.finish())
    }

    pub(super) fn read(&self) -> Option<Cursor> {
        let mut file = File::open(&self.file).ok()?;
        if file.metadata().ok()?.len() != 56 {
            return None;
        }
        let mut buf = [0; 56];
        file.read_exact(&mut buf).ok()?;
        let mut input = buf.as_slice();
        let cursor = Cursor::read(&mut input).ok()?;
        (self.check(cursor)?.as_bytes() == input).then_some(cursor)
    }

    // A partial or dirty scan cannot renew this witness. Removing another
    // reader's newer witness in a race merely costs one more full scan.
    pub(super) fn retire(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    pub(super) fn save(&self, cursor: Cursor) -> Option<()> {
        let mut tmp = TempFile::new(self.file.parent()?, FileMode::Private).ok()?;
        cursor.write(&mut tmp).ok()?;
        tmp.write_all(self.check(cursor)?.as_bytes()).ok()?;
        tmp.persist(&self.file).ok()
    }
}

/// Only a whole, ordinary clean scan can seed reuse. In particular neither
/// an assumed-clean flag nor a content conversion is evidence for a slot.
pub(super) fn ordinary<H: HashKind>(base: &Snapshot<H>, scan: &Scan) -> bool {
    scan.untracked.is_empty()
        && scan.tracked.len() == base.index.len()
        && base.index.slots().zip(&scan.tracked).all(|(s, actual)| {
            let (Ok(entry), Some(file)) = (base.index.entry(s), actual) else { return false };
            entry.stage == 0
                && matches!(entry.mode, 0o100644 | 0o100755)
                && !entry.flags.assume_valid
                && !entry.flags.skip_worktree
                && !entry.flags.intent_to_add
                && file.nlink == 1
                && entry.stat == file.stat
                && file.mode & 0o170000 == 0o100000
        })
}
