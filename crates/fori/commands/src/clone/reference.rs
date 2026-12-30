//! Resolve references before initializing the destination. Like the local
//! source, references are repositories, not arbitrary object directory names.
use super::{Config, Error, Format, OsStr, OsStrExt, OsString, Path, PathBuf, Repository, Result, fs};

pub(super) fn protected(cwd: &Path, config: &Config, overrides: &[OsString]) -> Vec<OsString> {
    // Changing the discovery root must not grant safe.directory=. to the
    // source. Preserve only the caller's protected settings after a reset.
    let mut args = overrides.to_vec();
    args.push("safe.directory=".into());
    for (_, key, value) in config.entries() {
        if key == b"safe.directory" {
            let mut setting = OsString::from("safe.directory=");
            setting.push(match value {
                Some(b".") => cwd.as_os_str(),
                other => OsStr::from_bytes(other.unwrap_or_default()),
            });
            args.push(setting);
        }
    }
    args
}

// Match compute_alternate_path before contacting a service. Only known unusable
// references are optional; discovery, permissions and format errors remain fatal.
pub(super) fn locate(cwd: &Path, name: &Path, optional: bool) -> Result<Option<PathBuf>> {
    let skip = |reason: String| {
        if !optional {
            return Err(Error::invalid(reason));
        }
        eprintln!("info: Could not add alternate for '{}': {reason}", name.display());
        Ok(None)
    };
    let dir = cwd.join(name);
    let git = if dir.is_dir() { Repository::resolve_git_dir(cwd, &dir.join(".git"))? } else { None };
    let git = match git {
        Some(path) => Some(path),
        None => Repository::resolve_git_dir(cwd, &dir)?,
    };
    let Some(git) = git else {
        if let Some(parent) = dir.parent()
            && !parent.try_exists().map_err(|e| Error::io("inspect", parent, e))?
        {
            return skip(format!("path '{}' does not exist", name.display()));
        }
        return skip(format!("reference repository '{}' is not a local repository.", name.display()));
    };
    let root = git.canonicalize().map_err(|e| Error::io("resolve", &git, e))?;
    for (marker, reason) in [
        ("commondir", "as a linked checkout is not supported yet."),
        ("shallow", "is shallow"),
        ("info/grafts", "is grafted"),
    ] {
        let file = root.join(marker);
        if file.try_exists().map_err(|e| Error::io("inspect", &file, e))? {
            return skip(format!("reference repository '{}' {reason}", name.display()));
        }
    }
    Ok(Some(root))
}

pub(super) fn resolve(
    cwd: &Path,
    args: &[OsString],
    name: &Path,
    optional: bool,
    format: Format,
) -> Result<Option<PathBuf>> {
    let Some(root) = locate(cwd, name, optional)? else { return Ok(None) };
    let layout = Repository::discover(&root, args)?.layout;
    if layout.git_dir != root
        || layout.common_dir != root
        || layout.format != format
        || layout.partial_clone.is_some()
        || layout.objects_dir != layout.common_dir.join("objects")
    {
        return Err(Error::unsupported("nonstandard, shallow or incompatible clone reference"));
    }
    check(&layout.objects_dir)?;
    Ok(Some(layout.objects_dir))
}

fn check(dir: &Path) -> Result<()> {
    let metadata = dir.symlink_metadata().map_err(|e| Error::io("inspect", dir, e))?;
    if metadata.is_symlink() {
        return Err(Error::invalid(format!("'{}' is a symlink, refusing to clone with --local", dir.display())));
    }
    if !dir.is_absolute() || dir.as_os_str().as_bytes().iter().any(|b| matches!(b, b'\r' | b'\n')) || !metadata.is_dir()
    {
        return Err(Error::invalid("invalid alternate object directory"));
    }
    Ok(())
}

pub(crate) fn inherited(src: &Path, dest: &mut Vec<PathBuf>) -> Result<()> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::io::Read;
    check(src)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = open(src, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|e| Error::io("open", src, e.into()))?;
    let info = match openat(&dir, "info", flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(e) => return Err(Error::io("open", src.join("info"), e.into())),
    };
    let path = src.join("info/alternates");
    let file = match openat(&info, "alternates", flags | OFlags::NONBLOCK, Mode::empty()) {
        Ok(fd) => fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(e) => return Err(Error::io("open", &path, e.into())),
    };
    let mut data = Vec::new();
    if !file.metadata().map_err(|e| Error::io("stat", &path, e))?.is_file()
        || file.take(1048577).read_to_end(&mut data).map_err(|e| Error::io("read", &path, e))? > 1048576
    {
        return Err(Error::unsupported("nonregular or large alternates file"));
    }
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if line.starts_with(b"\"") {
            return Err(Error::unsupported("quoted local alternate"));
        }
        let name = src.join(OsStr::from_bytes(line));
        let dir = if line.starts_with(b"/") {
            name
        } else {
            name.canonicalize().map_err(|e| Error::io("resolve", &name, e))?
        };
        check(&dir)?;
        dest.push(dir);
    }
    Ok(())
}
