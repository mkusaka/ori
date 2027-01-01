//! Stage both roots with the same relative layout as their final destinations.
use super::{Claimed, Error, ExitStatus, Request, Result, Source, move_new_at};
use crate::effects::bootstrap::{directory, retarget_gitfile};
use fori_core::{HashKind, open_parent_nofollow};
use rustix::fs::{AtFlags, FileType, statat};
use std::{
    cell::Cell,
    fs::File,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

struct Location {
    path: PathBuf,
    parent: File,
}

impl Location {
    fn new(path: &Path) -> Result<Self> {
        let parent = path.parent().ok_or_else(|| Error::invalid("missing clone parent directory"))?;
        let parent = parent.canonicalize().map_err(|e| Error::io("resolve clone parent", parent, e))?;
        let file = open_parent_nofollow(&parent).map_err(|e| Error::io("pin clone parent", &parent, e))?;
        let leaf = path.file_name().ok_or_else(|| Error::invalid("missing clone destination name"))?;
        Ok(Self { path: parent.join(leaf), parent: file })
    }

    fn leaf(&self) -> Result<&Path> {
        self.path.file_name().map(Path::new).ok_or_else(|| Error::invalid("missing clone destination name"))
    }

    fn binding(&self) -> Result<()> {
        let check = |error| Error::io("verify clone parent", &self.path, error);
        let pinned = self.parent.metadata().map_err(check)?;
        let now = self
            .path
            .parent()
            .ok_or_else(|| Error::invalid("missing clone parent"))?
            .symlink_metadata()
            .map_err(check)?;
        if !now.is_dir() || (now.dev(), now.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(Error::invalid("clone parent changed"));
        }
        Ok(())
    }

    fn publish(&self, source: &Self) -> Result<()> {
        source.binding()?;
        self.binding()?;
        let from = source.leaf()?;
        let before = statat(&source.parent, from, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| Error::io("inspect staged clone", &source.path, e.into()))?;
        if FileType::from_raw_mode(before.st_mode) != FileType::Directory {
            return Err(Error::invalid("staged clone directory changed"));
        }
        move_new_at(&source.parent, from, &self.parent, self.leaf()?)
            .map_err(|e| Error::io("publish clone directory", &self.path, e.into()))
    }
}

pub(super) fn create<H: HashKind>(
    request: Request<'_>,
    peer: Source,
    out: &mut dyn Write,
    disputed: &Cell<bool>,
) -> Result<ExitStatus> {
    let admin = request.opts.init.separate.ok_or_else(|| Error::invalid("missing separate git directory"))?;
    let public = Location::new(&request.dest)?;
    let git = Location::new(&request.cwd.join(admin))?;
    // shortcut: two new, disjoint roots on one filesystem; extend publication before supporting replacement or cross-device copies.
    if public.path.starts_with(&git.path)
        || git.path.starts_with(&public.path)
        || public.path.symlink_metadata().is_ok()
        || git.path.symlink_metadata().is_ok()
        || public.parent.metadata().map_err(|e| Error::io("stat clone parent", &public.path, e))?.dev()
            != git.parent.metadata().map_err(|e| Error::io("stat clone parent", &git.path, e))?.dev()
    {
        return Err(Error::unsupported(
            "recursive clone with overlapping, existing or cross-device separate destinations",
        ));
    }
    let common = public
        .path
        .ancestors()
        .find(|p| git.path.starts_with(p))
        .ok_or_else(|| Error::invalid("no common clone ancestor"))?;
    let parent = public.path.parent().ok_or_else(|| Error::invalid("missing clone parent"))?;
    let private = Claimed::create(parent)?;
    let stage = |path: &Path| -> Result<Location> {
        let path = private.path().join(path.strip_prefix(common).map_err(|_| Error::invalid("clone path changed"))?);
        directory(path.parent().ok_or_else(|| Error::invalid("missing staged clone parent"))?)?;
        Location::new(&path)
    };
    let work = stage(&public.path)?;
    let admin = stage(&git.path)?;
    let request = Request {
        dest: work.path.clone(),
        opts: super::super::Options {
            init: crate::init::Options { separate: Some(&admin.path), ..request.opts.init },
            ..request.opts
        },
        ..request
    };
    let mut output = Vec::new();
    let result = super::super::create::<H>(request, peer, &mut output, &public.path, Some(&git.path), disputed);
    if disputed.get() {
        eprintln!("warning: retaining disputed clone at '{}'", private.path().display());
        private.retain();
        return result;
    }
    let status = result?;
    let published = retarget_gitfile(&work.path.join(".git"), &admin.path, &git.path)
        .and_then(|()| git.publish(&admin))
        .and_then(|()| public.publish(&work));
    if published.is_err() {
        eprintln!("warning: retaining unfinished checkout at '{}'", private.path().display());
        private.retain();
    }
    published?;
    if status == ExitStatus::Success {
        out.write_all(&output).map_err(crate::output_error)?;
    }
    Ok(status)
}
