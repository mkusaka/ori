//! The driver orders hooks and decides whether an empty draft stops the operation.
//! Keep the published name, not a file handle: a hook or editor can replace it.
use super::{
    hooks::{Hook, Outcome},
    sequence,
};
use crate::{Context, bounded::Budget, config::editor};
use fori_core::{Error, FileMode, HashKind, Id, Result, TempFile};
use std::{
    ffi::OsStr,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) struct Message {
    name: &'static str,
    path: PathBuf,
}

impl Message {
    fn new(ctx: &Context<'_>, name: &'static str) -> Self {
        Self { name, path: ctx.repo.layout.git_dir.join(name) }
    }

    pub(crate) fn template(dir: &Path, name: &'static str, text: &[u8]) -> Result<Self> {
        let path = dir.join(name);
        let mode = if name == "TAG_EDITMSG" { FileMode::Private } else { FileMode::Normal };
        let mut temp = TempFile::new(dir, mode)?;
        temp.write_all(text).map_err(|e| Error::io("write", &path, e))?;
        temp.persist(&path)?;
        Ok(Self { name, path })
    }

    pub(crate) fn patch(dir: &Path, text: &[u8]) -> Result<(fori_core::ClosedTemp, std::fs::Metadata)> {
        // Atomic editor saves replace the inode. Leave replacements alone and never reuse their name.
        let mut file = TempFile::with_suffix(dir, FileMode::Private, ".diff")?;
        file.write_all(text).map_err(|e| Error::io("write", file.path(), e))?;
        let original = file.file().metadata().map_err(|e| Error::io("stat", file.path(), e))?;
        Ok((file.close()?, original))
    }

    pub(crate) fn recover_patch(dir: &Path, bytes: &[u8]) -> Result<()> {
        Self::patch(dir, bytes)?.0.persist_new(&dir.join("ADD_EDIT.patch"))
    }

    pub(crate) fn read_patch(draft: fori_core::ClosedTemp, original: std::fs::Metadata) -> Result<Vec<u8>> {
        let (bytes, owned) = Self::patch_bytes(&draft, original)?;
        if owned.is_none() {
            // An atomic save replaces the inode; its name is never ours to unlink.
            draft.keep();
        }
        Ok(bytes)
    }

    pub(crate) fn patch_bytes(
        draft: &fori_core::ClosedTemp,
        original: std::fs::Metadata,
    ) -> Result<(Vec<u8>, Option<std::fs::Metadata>)> {
        use std::os::unix::fs::MetadataExt;
        let identity = |m: &std::fs::Metadata| (m.dev(), m.ino());
        let path = draft.path();
        let (bytes, opened) = Self::budget().regular_file(path)?;
        if identity(&original) != identity(&opened) {
            let current = path.symlink_metadata().map_err(|e| Error::io("stat", path, e))?;
            if identity(&current) != identity(&opened) {
                return Err(Error::invalid("edited patch replaced during read"));
            }
            return Ok((bytes, None));
        }
        Ok((bytes, Some(opened)))
    }

    pub(crate) fn discard_tag(ctx: &Context<'_>) {
        let _ = std::fs::remove_file(Self::new(ctx, "TAG_EDITMSG").path);
    }

    pub(crate) fn discard_note(ctx: &Context<'_>) {
        let _ = std::fs::remove_file(Self::new(ctx, "NOTES_EDITMSG").path);
    }

    pub(crate) fn budget() -> Budget {
        Budget::new(64 << 20)
    }

    pub(crate) fn merge_text(ctx: &Context<'_>) -> Result<Vec<u8>> {
        Self::new(ctx, "MERGE_MSG").read()
    }

    pub(crate) fn commit(ctx: &Context<'_>, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        let draft = Self::new(ctx, "COMMIT_EDITMSG");
        let mut file = std::fs::File::create(&draft.path).map_err(|e| Error::io("create", &draft.path, e))?;
        file.write_all(text).map_err(|e| Error::io("write", &draft.path, e))?;
        fori_core::close(file).map_err(|e| Error::io("close", &draft.path, e))?;
        Ok(draft)
    }

    pub(crate) fn replay_checked(
        ctx: &Context<'_>,
        text: &[u8],
        prior: Option<crate::prune_packed::Stamp>,
    ) -> Result<Self> {
        sequence::save_failed_message(ctx, text, prior)?;
        Ok(Self::new(ctx, "COMMIT_EDITMSG"))
    }

    pub(crate) fn replay(ctx: &Context<'_>, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        let draft = Self::new(ctx, "COMMIT_EDITMSG");
        sequence::state(ctx, draft.name, text)?;
        Ok(draft)
    }

    pub(crate) fn merge<H: HashKind>(ctx: &Context<'_>, next: &[Id<H>], no_ff: bool, text: &[u8]) -> Result<Self> {
        Self::budget().charge(text.len())?;
        sequence::pending_merge(ctx, next, no_ff, text)?;
        Ok(Self::new(ctx, "MERGE_MSG"))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn argument(&self, ctx: &Context<'_>) -> Result<&OsStr> {
        Ok(self.path.strip_prefix(ctx.root()?).unwrap_or(&self.path).as_os_str())
    }

    pub(crate) fn prepare_merge(&self, ctx: &Context<'_>, editing: bool) -> Result<Outcome> {
        ctx.hook(Hook::PrepareMergeMessage(self.argument(ctx)?, editing))
    }

    pub(crate) fn prepare(&self, ctx: &Context<'_>) -> Result<Outcome> {
        ctx.hook(Hook::PrepareMessage(&ctx.repo.layout.index_file, self.argument(ctx)?))
    }

    pub(crate) fn verify_merge(&self, ctx: &Context<'_>, editing: bool) -> Result<Outcome> {
        ctx.hook(Hook::MergeMessage(self.argument(ctx)?, editing))
    }

    pub(crate) fn read(&self) -> Result<Vec<u8>> {
        Self::budget().file(&self.path)
    }

    pub(crate) fn edit(&self, ctx: &Context<'_>, prepared: &[u8]) -> Result<Vec<u8>> {
        editor::edit(ctx, self.name, prepared)
    }
}

#[test]
fn separate_hunk_drafts_keep_atomic_saves() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = super::claim::Claimed::scratch(None)?;
    let dir = root.path();
    let reserved = dir.join("addp-hunk-edit.diff");
    fs::write(&reserved, b"peer")?;
    let (first, original) = Message::patch(dir, b"first")?;
    let saved = first.path().to_owned();
    assert_eq!(saved.extension().unwrap(), "diff");
    assert!(TempFile::with_suffix(dir, FileMode::Private, "/other").is_err());
    assert_eq!(saved.metadata()?.permissions().mode() & 0o077, 0);
    let replacement = dir.join("replacement");
    fs::write(&replacement, b"edited")?;
    fs::rename(replacement, &saved)?;
    assert_eq!(Message::read_patch(first, original)?, b"edited");
    let (next, original) = Message::patch(dir, b"second")?;
    assert_ne!(next.path(), saved);
    assert_eq!(fs::read(next.path())?, b"second");
    assert_eq!(Message::read_patch(next, original)?, b"second");
    assert_eq!(fs::read(&reserved)?, b"peer");
    assert_eq!(fs::read(saved)?, b"edited");
    assert_eq!(fs::read_dir(dir)?.count(), 2);
    Ok(())
}
