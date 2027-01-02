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
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt},
    },
    path::PathBuf,
};

type Digest = <Sha256 as HashKind>::File;
fn fingerprint(bytes: &[u8]) -> Id<Sha256> {
    let mut d = Digest::default();
    d.update(bytes);
    d.finish()
}
fn field(d: &mut Digest, bytes: &[u8]) {
    d.update(&(bytes.len() as u64).to_be_bytes());
    d.update(bytes);
}

pub(super) struct Witness {
    pub(super) cursor: Cursor,
    pub(super) dirty: Vec<Vec<u8>>,
    pub(super) previous: Option<Vec<u8>>,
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
            || git && !base.index.racy().is_empty()
            || base.index.conflicts().len() != 0
            || base.index.extension(b"sdir").is_some()
            || !git && repo.config.boolean("core.sparsecheckout", false).ok()?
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
        d.update(if git { b"fori-clean-v2\x01" } else { b"fori-summary-v1" });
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
        if git {
            d.update(&meta.dev().to_be_bytes());
            d.update(&meta.ino().to_be_bytes());
            for t in [meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()] {
                d.update(&t.to_be_bytes());
            }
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
        if git {
            field(&mut d, base.index.as_bytes());
        }
        Some(Self { file, key: d.finish(), rules: Some(rules) })
    }

    fn check(&self, parts: &[&[u8]]) -> Id<Sha256> {
        let mut d = Digest::default();
        d.update(self.key.as_bytes());
        for bytes in parts {
            d.update(bytes);
        }
        d.finish()
    }

    pub(super) fn read(&self) -> Option<Cursor> {
        let mut file = File::open(&self.file).ok()?;
        if file.metadata().ok()?.len() != 56 {
            return None;
        }
        let mut buf = [0; 56];
        file.read_exact(&mut buf).ok()?;
        (self.check(&[&buf[..24]]).as_bytes() == &buf[24..]).then_some(())?;
        Cursor::read(&mut &buf[..24]).ok()
    }

    // Removing another reader's newer witness in a race only costs a scan.
    pub(super) fn retire(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    pub(super) fn save(&self, cursor: Cursor) -> Option<()> {
        self.publish(cursor, &[], &[])
    }

    pub(super) fn read_private(&self, image: &[u8]) -> Option<Witness> {
        let _region = fori_core::trace::region("watch", "witness_read");
        let mut file = File::open(&self.file).ok()?;
        let len = file.metadata().ok()?.len();
        if len > MAX_WITNESS as u64 {
            return None;
        }
        let mut header = [0; 92];
        file.read_exact(&mut header).ok()?;
        let cursor = Cursor::read(&mut &header[..24]).ok()?;
        let n = u32::from_be_bytes(header[24..28].try_into().ok()?) as usize;
        let start = header.len() as u64 + n as u64;
        let bytes = len.checked_sub(start + 32)?;
        let mut roots = vec![0; n];
        file.read_exact(&mut roots).ok()?;
        let mut seal = [0; 32];
        file.read_exact_at(&mut seal, len - 32).ok()?;
        if self.check(&[&header, &roots]).as_bytes() != seal {
            return None;
        }
        let dirty = roots.split(|&b| b == 0).filter(|r| !r.is_empty()).map(<[u8]>::to_vec).collect();
        // A matching image doesn't need to read the table of previous directory digests.
        let previous = if fingerprint(image).as_bytes() == &header[28..60] {
            None
        } else {
            let mut table = vec![0; bytes as usize];
            file.read_exact(&mut table).ok()?;
            (fingerprint(&table).as_bytes() == &header[60..]).then_some(())?;
            Some(table)
        };
        Some(Witness { cursor, dirty, previous })
    }

    pub(super) fn save_private(&self, cursor: Cursor, dirty: &[u8], index: &[u8], table: &[u8]) -> Option<()> {
        let _region = fori_core::trace::region("watch", "witness_save");
        if dirty.len() + table.len() > MAX_WITNESS - 124 {
            return None;
        }
        let mut header = Vec::with_capacity(68 + dirty.len());
        header.extend_from_slice(&(dirty.len() as u32).to_be_bytes());
        header.extend_from_slice(fingerprint(index).as_bytes());
        header.extend_from_slice(fingerprint(table).as_bytes());
        header.extend_from_slice(dirty);
        self.publish(cursor, &header, table)
    }

    fn publish(&self, cursor: Cursor, header: &[u8], table: &[u8]) -> Option<()> {
        let mut tmp = TempFile::new(self.file.parent()?, FileMode::Private).ok()?;
        let mut token = Vec::with_capacity(24);
        cursor.write(&mut token).ok()?;
        let seal = self.check(&[&token, header]);
        for bytes in [&token[..], header, table, seal.as_bytes()] {
            tmp.write_all(bytes).ok()?;
        }
        tmp.persist(&self.file).ok()
    }
}

pub(super) const MAX_WITNESS: usize = 64 * 1024 * 1024;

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
