use super::{Fsck, Level, Special, commit, tag, tree};
use crate::ObjectStore;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use std::collections::BTreeSet;
use std::path::Path;

/// One local fsck pass. Blobs named by special tree entries can occur
/// before or after their trees; check those once, after the walk.
pub struct Inspection<H: HashKind> {
    policy: Fsck,
    files: BTreeSet<(Id<H>, Special)>,
}

impl Fsck {
    pub fn inspection<H: HashKind>(mut self, strict: bool) -> Inspection<H> {
        if !strict {
            self.allow_legacy_mode = true;
            // WARN entries from Git fsck.h:FOREACH_FSCK_MSG_ID. In strict
            // mode the existing index-pack policy promotes them to errors.
            for name in [
                "emptyname",
                "fullpathname",
                "hasdot",
                "hasdotdot",
                "hasdotgit",
                "largepathname",
                "nullsha1",
                "nulincommit",
                "zeropaddedfilemode",
            ] {
                self.levels.entry(name.to_owned()).or_insert(Level::Warn);
            }
        }
        Inspection { policy: self, files: BTreeSet::new() }
    }
}

impl<H: HashKind> Inspection<H> {
    /// Check this specific file even when a packed copy shadows it.
    pub fn loose(path: &Path, id: &Id<H>, output: &mut impl std::io::Write) -> Result<ObjectKind> {
        crate::loose::read(path, id, Some(output)).map(|(kind, _)| kind)
    }

    pub fn check(
        &mut self,
        id: &Id<H>,
        kind: ObjectKind,
        bytes: &[u8],
        link: impl FnMut(Id<H>, ObjectKind) -> Result<()>,
    ) -> Result<()> {
        let silent = Fsck { suppress: true, ..Default::default() };
        let policy = if self.policy.skipped(id) { &silent } else { &self.policy };
        match kind {
            ObjectKind::Commit => commit(bytes, policy, link),
            ObjectKind::Tree => tree(bytes, policy, &mut self.files, link),
            ObjectKind::Tag => tag(bytes, policy, link),
            ObjectKind::Blob => Ok(()),
        }
    }

    pub fn finish(self, store: &ObjectStore<H>) -> Result<()> {
        let mut data = Vec::new();
        let mut reader = store.reader();
        for (id, special) in self.files {
            if self.policy.skipped(&id) {
                continue;
            }
            if reader.read(&id, &mut data)? != ObjectKind::Blob {
                return Err(Error::corrupt("expected a blob for a special file"));
            }
            special.check(&self.policy, &data)?;
        }
        Ok(())
    }
}
