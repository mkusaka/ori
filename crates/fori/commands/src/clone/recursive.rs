//! All child gitfiles and core.worktree entries are relative. Publish the
//! private root after checkout, including hook and retryable child failures.
use super::{Error, ExitStatus, Request, Result, Source};

mod separate;
mod stats;
use crate::effects::claim::{Claimed, move_new_at};
use fori_core::HashKind;
use rustix::fs::{self, Dir, Mode, OFlags};
use std::{
    cell::Cell,
    ffi::OsStr,
    fs::File,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(super) fn create<H: HashKind>(mut request: Request<'_>, peer: Source, out: &mut dyn Write) -> Result<ExitStatus> {
    let disputed = Cell::new(false);
    if request.opts.active.is_empty() || request.opts.init.bare || request.opts.no_checkout {
        let destination = request.dest.clone();
        return super::create::<H>(request, peer, out, &destination, None, &disputed);
    }
    if request.opts.init.separate.is_some() {
        return separate::create::<H>(request, peer, out, &disputed);
    }
    let existing = if request.dest.exists() {
        let open = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let pin = fs::open(&request.dest, open, Mode::empty())
            .map_err(|error| Error::io("pin clone destination", &request.dest, error.into()))?;
        Some(File::from(pin))
    } else {
        None
    };
    let parent = request
        .dest
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| Error::unsupported("recursive clone into missing parent directory"))?;
    let private = Claimed::create(parent)?;
    let overrides = request.overrides;
    let mut output = Vec::new();
    let result = (|| {
        let mut staging = private.checkout()?;
        let destination = std::mem::replace(&mut request.dest, staging.path().to_owned());
        let result = super::create::<H>(request, peer, &mut output, &destination, None, &disputed);
        if disputed.get() {
            eprintln!("warning: retaining disputed clone at '{}'", staging.path().display());
            staging.retain();
            return result;
        }
        // Unsupported plans and interrupted operations still discard private state.
        let status = result?;
        if let Some(pin) = &existing {
            let published = publish_into_empty(&staging, &destination, pin, |names| {
                stats::refresh::<H>(staging.path(), overrides, pin, names)
            });
            if published.is_err() {
                eprintln!("warning: retaining unfinished clone at '{}'", staging.path().display());
                staging.retain();
            } else {
                staging.release_container();
            }
            published?;
        } else if matches!(status, ExitStatus::Code(_)) {
            // A failing post-checkout hook can leave recovery files of its own.
            let published = staging.move_to(&destination);
            if published.is_err() {
                eprintln!("warning: retaining failed checkout at '{}'", staging.path().display());
            }
            staging.retain();
            published?;
        } else {
            staging.publish(&destination)?;
        }
        Ok(status)
    })();
    // Never sweep a retained checkout, a substituted directory or a peer sibling.
    private.release_container();
    let status = result?;
    if status == ExitStatus::Success {
        out.write_all(&output).map_err(crate::output_error)?;
    }
    Ok(status)
}

fn publish_into_empty(
    staging: &Claimed,
    destination: &Path,
    pin: &File,
    refresh: impl FnOnce(&[PathBuf]) -> Result<()>,
) -> Result<()> {
    let identity = |meta: std::fs::Metadata| (meta.dev(), meta.ino());
    let err = |error: std::io::Error| Error::io("publish clone", destination, error);
    let original = identity(pin.metadata().map_err(err)?);
    for entry in Dir::read_from(pin).map_err(|error| err(error.into()))? {
        let entry = entry.map_err(|error| err(error.into()))?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Err(Error::invalid("clone destination is no longer empty"));
        }
    }
    let mut names = Vec::new();
    for entry in Dir::read_from(staging.directory_handle()?).map_err(|error| err(error.into()))? {
        let entry = entry.map_err(|error| err(error.into()))?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b".." | b".git") {
            names.push(PathBuf::from(OsStr::from_bytes(name)));
        }
    }
    // Publish .git last and preserve concurrent additions with exclusive moves.
    // shortcut: per-entry moves can leave partial output; use a transactional directory effect if atomicity is required.
    let publish = |name: &Path| {
        let current = destination.symlink_metadata().map_err(err)?;
        if !current.is_dir() || identity(current) != original {
            return Err(Error::invalid("clone destination changed"));
        }
        move_new_at(staging.directory_handle()?, name, pin, name).map_err(|error| err(error.into()))
    };
    for name in &names {
        publish(name)?;
    }
    refresh(&names)?;
    publish(Path::new(".git"))
}

#[test]
fn existing_directory_publication() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = Claimed::scratch(None)?;
    let staging = root.checkout()?;
    std::fs::create_dir(staging.path().join(".git"))?;
    std::fs::write(staging.path().join("file"), b"clone")?;
    let destination = root.path().join("target");
    std::fs::create_dir(&destination)?;
    let pin = File::open(&destination)?;
    std::fs::write(destination.join("file"), b"peer")?;
    assert!(publish_into_empty(&staging, &destination, &pin, |_| Ok(())).is_err());
    assert_eq!(std::fs::read(destination.join("file"))?, b"peer");
    std::fs::remove_file(destination.join("file"))?;
    publish_into_empty(&staging, &destination, &pin, |_| Ok(()))?;
    assert_eq!(pin.metadata()?.ino(), destination.metadata()?.ino());
    assert_eq!(std::fs::read(destination.join("file"))?, b"clone");
    assert!(destination.join(".git").is_dir());
    Ok(())
}
