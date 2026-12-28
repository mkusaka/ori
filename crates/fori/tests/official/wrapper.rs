//! Standalone test executable. No part of this ships in fori.
#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::{
    ffi::OsStrExt,
    fs::MetadataExt,
    process::{CommandExt, ExitStatusExt},
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// Include the whole fixture, not just cwd: -C, linked worktrees, bare remotes
// and alternate indexes all commonly point at siblings in the Git suite.
type Image = BTreeMap<PathBuf, [u64; 10]>;
fn snapshot(root: &Path) -> io::Result<Image> {
    let mut pending = vec![root.to_owned()];
    let mut image = Image::new();
    while let Some(path) = pending.pop() {
        let m = path.symlink_metadata()?;
        if m.is_dir() {
            for entry in fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
        image.insert(
            path,
            [
                m.dev(),
                m.ino(),
                m.mode().into(),
                m.uid().into(),
                m.gid().into(),
                m.len(),
                m.ctime() as u64,
                m.ctime_nsec() as u64,
                m.mtime() as u64,
                m.mtime_nsec() as u64,
            ],
        );
    }
    Ok(image)
}

fn command(args: &[OsString]) -> &OsStr {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"-c" | b"-C" | b"--git-dir" | b"--work-tree" | b"--namespace" | b"--super-prefix" | b"--config-env" => {
                iter.next();
            }
            b"--exec-path" | b"--version" | b"--help" => return arg,
            s if s.starts_with(b"-") => (),
            _ => return arg,
        }
    }
    OsStr::new("(global)")
}

fn main() -> io::Result<()> {
    let exe = env::current_exe()?;
    let root = exe.parent().and_then(Path::parent).ok_or_else(|| io::Error::other("missing harness"))?;
    let mut argv = env::args_os();
    let invoked = PathBuf::from(argv.next().unwrap_or_default());
    let name = invoked.file_name().unwrap_or_default();
    let original: Vec<_> = argv.collect();
    let mut args = original.clone();
    if let Some(dashed) = name.as_bytes().strip_prefix(b"git-") {
        args.insert(0, OsStr::from_bytes(dashed).to_owned());
    }
    let cmd = command(&args);
    let case = env::var("FORI_CASE").unwrap_or_default();
    let record = |reason: &str, detail: &str| -> io::Result<()> {
        let line = format!("{}\t{}\t{:?}\t{:?}\t{:?}\t{:?}\n", case, reason, cmd, invoked, original, detail);
        OpenOptions::new().append(true).create(true).open(root.join("calls"))?.write_all(line.as_bytes())
    };
    let upstream = |reason: &str, detail: &str| -> io::Result<()> {
        record(reason, detail)?;
        Err(Command::new(root.join("upstream").join(name)).args(&original).exec())
    };
    match cmd.as_bytes() {
        b"upload-pack" | b"receive-pack" | b"upload-archive" | b"daemon" | b"http-backend" | b"shell"
        | b"http-push-server" | b"cvsserver" => return upstream("server", ""),
        _ => (),
    }
    let fixture = root.join("fixture");
    let before = snapshot(&fixture);
    let path = root.join(format!("err-{}", std::process::id()));
    let mut err = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    fs::remove_file(path)?;
    // Drain stdout as it arrives: cat-file --batch clients wait for each reply.
    let mut child =
        Command::new(root.join("fori")).args(&args).stdout(Stdio::piped()).stderr(err.try_clone()?).spawn()?;
    let output =
        io::copy(&mut child.stdout.take().ok_or_else(|| io::Error::other("stdout"))?, &mut io::stdout().lock());
    let status = child.wait()?;
    err.rewind()?;
    let mut first = Vec::new();
    Read::by_ref(&mut err).take(4096).read_to_end(&mut first)?;
    let refusal =
        first.starts_with(b"fatal: not supported by fori yet") || first.starts_with(b"not supported by fori yet");
    if !status.success() && status.signal().is_none() && refusal {
        let why = String::from_utf8_lossy(&first);
        let after = snapshot(&fixture);
        match (before, after, output) {
            (Ok(a), Ok(b), Ok(0)) if a == b => return upstream("unsupported", &why),
            (Ok(a), Ok(b), _) => {
                let changed = a.keys().chain(b.keys()).find(|p| a.get(*p) != b.get(*p));
                record("changed", &format!("{changed:?} {why}"))?;
            }
            _ => record("unverified", &why)?,
        }
    } else if let Some(sig) = status.signal() {
        record("signal", &sig.to_string())?;
    } else if status.code() == Some(101) && first.windows(8).any(|s| s == b"panicked") {
        record("panic", &String::from_utf8_lossy(&first))?;
    } else {
        record("fori", &status.to_string())?;
    }
    err.rewind()?;
    io::copy(&mut err, &mut io::stderr().lock())?;
    std::process::exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or_default()))
}
