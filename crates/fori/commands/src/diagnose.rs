//! Assemble every member before opening the output file. Never follow a link
//! when collecting optional repository metadata for a report.
use crate::{
    Context, ExitStatus, archive,
    bugreport::{Mode, Options},
    output_error,
};
use fori_core::{Error, Result};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode as Permissions, OFlags};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some(opts) = Options::parse(args, false)? else {
        eprintln!("usage: git diagnose [-o <path>] [-s <format>] [--mode=<mode>]");
        return Ok(ExitStatus::Usage);
    };
    if let Some(mode) = opts.mode {
        create(ctx, &opts, mode)?;
    }
    Ok(ExitStatus::Success)
}

fn inspect(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::io("inspect", path, e)
}

fn statistics(objects: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut packs = format!("Contents of {}:\n", objects.display()).into_bytes();
    let dir = objects.join("pack");
    match dir.read_dir() {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(inspect(&dir))?;
                let meta = entry.metadata().map_err(inspect(&dir))?;
                if meta.is_file() {
                    let name = entry.file_name();
                    packs.extend_from_slice(name.as_bytes());
                    packs.extend(std::iter::repeat_n(b' ', 70usize.saturating_sub(name.len())));
                    packs.extend_from_slice(format!(" {:16}\n", meta.len()).as_bytes());
                    if packs.len() > 8 << 20 {
                        return Err(Error::refused("diagnose: large pack inventory"));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(inspect(&dir)(e)),
    }
    let mut loose = format!("Object directory stats for {}:\n", objects.display());
    let mut total = 0usize;
    for entry in objects.read_dir().map_err(inspect(objects))? {
        let entry = entry.map_err(inspect(objects))?;
        let name = entry.file_name();
        if name.len() != 2
            || !name.as_bytes().iter().all(u8::is_ascii_hexdigit)
            || !entry.file_type().map_err(inspect(objects))?.is_dir()
        {
            continue;
        }
        let mut count = 0usize;
        for file in entry.path().read_dir().map_err(inspect(objects))? {
            if file.and_then(|f| f.file_type()).map_err(inspect(objects))?.is_file() {
                count = count.saturating_add(1);
            }
        }
        total = total.saturating_add(count);
        loose.push_str(&format!("{} : {count:7} files\n", name.to_string_lossy()));
    }
    loose.push_str(&format!("Total: {total} loose objects"));
    Ok((packs, loose.into_bytes()))
}

struct Members {
    files: Vec<(Vec<u8>, Vec<u8>)>,
    remaining: u64,
}

impl Members {
    fn collect(&mut self, dir: &File, prefix: &Path, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(Error::refused("diagnose --mode=all: deep log directory"));
        }
        let fail = |e: rustix::io::Errno| Error::io("inspect", prefix, e.into());
        for item in Dir::read_from(dir).map_err(fail)? {
            let entry = item.map_err(fail)?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            let path = prefix.join(OsStr::from_bytes(name));
            let info = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(fail)?;
            let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
            match FileType::from_raw_mode(info.st_mode) {
                FileType::Directory
                    if path.starts_with(".git/logs")
                        || matches!(
                            path.to_str(),
                            Some(".git/hooks" | ".git/info" | ".git/objects" | ".git/objects/info")
                        ) =>
                {
                    let fd = fs::openat(dir, name, flags | OFlags::DIRECTORY, Permissions::empty()).map_err(fail)?;
                    self.collect(&File::from(fd), &path, depth.saturating_add(1))?;
                }
                FileType::RegularFile if prefix != Path::new(".git/objects") => {
                    if self.files.len() >= 16384 {
                        return Err(Error::refused("diagnose --mode=all: too many files"));
                    }
                    let fd = fs::openat(dir, name, flags, Permissions::empty()).map_err(fail)?;
                    let file = File::from(fd);
                    if !file.metadata().map_err(inspect(&path))?.is_file() {
                        return Err(Error::invalid("diagnostic file changed type"));
                    }
                    let mut data = Vec::new();
                    file.take(self.remaining.saturating_add(1)).read_to_end(&mut data).map_err(inspect(&path))?;
                    self.remaining = self
                        .remaining
                        .checked_sub(data.len() as u64)
                        .ok_or_else(|| Error::refused("diagnose --mode=all: large files"))?;
                    self.files.push((path.as_os_str().as_bytes().to_vec(), data));
                }
                _ => (),
            }
        }
        Ok(())
    }
}

pub(super) fn create(ctx: &mut Context<'_>, opts: &Options, mode: Mode) -> Result<()> {
    let root = ctx.root()?;
    let layout = &ctx.repo.layout;
    if layout.git_dir != root.join(".git")
        || layout.objects_dir != layout.git_dir.join("objects")
        || !layout.alternates.is_empty()
        || layout.objects_dir.join("info/alternates").exists()
    {
        return Err(Error::refused("diagnose: nonstandard repository layout or object alternates"));
    }
    let stat = fs::statvfs(root).map_err(|e| Error::io("statvfs", root, e.into()))?;
    let available = stat.f_bavail.saturating_mul(stat.f_frsize);
    let log = format!(
        "Collecting diagnostic info\n\n{}Repository root: {}\nAvailable space: {available} bytes\n",
        crate::version::build_options(),
        root.display()
    );
    let (packs, loose) = statistics(&layout.objects_dir)?;
    let mut members = Members {
        files: vec![
            (b"diagnostics.log".to_vec(), log.as_bytes().to_vec()),
            (b"packs-local.txt".to_vec(), packs),
            (b"objects-local.txt".to_vec(), loose),
        ],
        remaining: 64 << 20,
    };
    if matches!(mode, Mode::All) {
        let fd = fs::open(
            &layout.git_dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Permissions::empty(),
        )
        .map_err(|e| Error::io("open", &layout.git_dir, e.into()))?;
        members.collect(&File::from(fd), Path::new(".git"), 0)?;
    }
    let zip = archive::diagnostics_zip(members.files)?;
    let relative = opts.path("git-diagnostics", "zip");
    let path = ctx.cwd.join(&relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io("mkdir", parent, e))?;
    }
    let fd = fs::open(
        &path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Permissions::from_raw_mode(0o666),
    )
    .map_err(|e| Error::io("create", &path, e.into()))?;
    ctx.out.write_all(log.as_bytes()).map_err(output_error)?;
    let mut file = File::from(fd);
    file.write_all(&zip).map_err(|e| Error::io("write", &path, e))?;
    fori_core::close(file).map_err(|e| Error::io("close", &path, e))?;
    eprintln!("\nDiagnostics complete.\nAll of the gathered info is captured in '{}'", relative.display());
    Ok(())
}
