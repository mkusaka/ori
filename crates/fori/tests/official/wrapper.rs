//! Standalone test executable. No part of this ships in fori.
#![forbid(unsafe_code)]
use rustix::process::{Pid, Signal, kill_process};
use signal_hook::{
    consts::signal::{SIGCHLD, SIGPIPE, SIGTERM},
    iterator::Signals,
};
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsFd;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileTypeExt, MetadataExt, PermissionsExt},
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

// Two independent opens of the same regular file need not share an offset.
fn combined_output() -> io::Result<bool> {
    let mut out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let mut err = File::from(io::stderr().as_fd().try_clone_to_owned()?);
    let (a, b) = (out.metadata()?, err.metadata()?);
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Ok(false);
    }
    if !a.is_file() {
        return Ok(a.file_type().is_fifo());
    }
    let offset = out.stream_position()?;
    if err.stream_position()? != offset {
        return Ok(false);
    }
    let probe = u64::from(offset == 0);
    out.seek(io::SeekFrom::Start(probe))?;
    let other = err.stream_position();
    out.seek(io::SeekFrom::Start(offset))?;
    Ok(other? == probe)
}

// A batch client can wait for a NUL-terminated answer without closing stdin.
// Rust's line-buffered stdout would otherwise retain the last partial line.
fn forward(mut stream: impl Read) -> io::Result<bool> {
    let mut buf = [0; 16384];
    let mut stdout = io::stdout().lock();
    let mut wrote = false;
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(wrote);
        }
        stdout.write_all(buf.get(..n).ok_or_else(|| io::Error::other("invalid read"))?)?;
        stdout.flush()?;
        wrote = true;
    }
}

// Parallel local clones change shared object link counts. A marks exporter
// can also rename its marks while the consumer checks its command line.
// Coordinate those peers, never discount a changed path. A producer may
// need its consumer to drain a pipe, so bound the wait and keep the full
// snapshot check even if the two calls must overlap.
fn guard_window(root: &Path, cmd: &OsStr, args: &[OsString]) -> io::Result<Option<(File, File)>> {
    let name = match cmd.as_bytes() {
        b"submodule--helper" if args.iter().any(|a| a == "clone") => "clone.guard",
        b"fast-export" | b"fast-import" if args.iter().any(|a| a.as_bytes().starts_with(b"--export-marks=")) => {
            "marks.guard"
        }
        // Remote-helper imports may also create a pack in the server repo
        // while a fetch probes the helper URL in a different worktree.
        b"fetch" => "marks.guard",
        b"fast-import" if args.iter().any(|a| a == "--allow-unsafe-features") => "marks.guard",
        _ => return Ok(None),
    };
    let open = |name: &str| OpenOptions::new().create(true).append(true).open(root.join(name));
    let peers = open(&format!("{name}.peers"))?;
    peers.lock_shared()?;
    let window = open(name)?;
    wait_for_guard(&window, cmd)?;
    Ok(Some((peers, window)))
}

fn wait_for_guard(file: &File, cmd: &OsStr) -> io::Result<()> {
    if cmd == "submodule--helper" {
        return file.lock();
    }
    let start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::Error(e)) => return Err(e),
            Err(fs::TryLockError::WouldBlock) if start.elapsed().as_millis() >= 250 => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    }
}

fn refused(first: &[u8]) -> bool {
    let message = first.strip_prefix(b"fatal: ").or_else(|| first.strip_prefix(b"error: ")).unwrap_or(first);
    message
        .strip_prefix(b"not supported by fori yet")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b":") || rest.starts_with(b"\n"))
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
    let pending = root.join(format!("pending-{}", std::process::id()));
    let entry = |reason: &str, detail: &str| {
        format!("{}\t{}\t{:?}\t{:?}\t{:?}\t{:?}\n", case, reason, cmd, invoked, original, detail)
    };
    let record = |reason: &str, detail: &str| -> io::Result<()> {
        let mut log = OpenOptions::new().append(true).create(true).open(root.join("calls"))?;
        log.write_all(entry(reason, detail).as_bytes())?;
        if reason != "server" {
            fs::remove_file(&pending)?;
        }
        Ok(())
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
    // If the script times out, the harness kills the process group, including
    // us. Keep the command that was in progress for diagnosis in that case.
    fs::write(&pending, entry("interrupted", "no final disposition"))?;
    let fixture = root.join("fixture");
    let guard = guard_window(root, cmd, &args)?;
    let before = snapshot(&fixture);
    let path = root.join(format!("err-{}", std::process::id()));
    let mut err = OpenOptions::new().read(true).append(true).create_new(true).open(&path)?;
    // Independent append offsets preserve write order and still tell us
    // whether stdout was used, even if stderr began with a refusal.
    let mut merged = if combined_output()? {
        // A script's umask can deny even the owner a second open (t1301).
        err.set_permissions(fs::Permissions::from_mode(0o600))?;
        Some(OpenOptions::new().append(true).open(&path)?)
    } else {
        None
    };
    fs::remove_file(path)?;
    let stdout = match &merged {
        Some(file) => Stdio::from(file.try_clone()?),
        None => Stdio::piped(),
    };
    // Editors and checkpoint tests signal the wrapper PID. Relay before
    // reaping so the PID cannot be reused or an importer left holding a pipe.
    let signals = matches!(cmd.as_bytes(), b"commit" | b"fast-import" | b"merge")
        .then(|| Signals::new([SIGTERM, SIGCHLD]))
        .transpose()?;
    let mut child = Command::new(root.join("fori")).args(&args).stdout(stdout).stderr(err.try_clone()?).spawn()?;
    let mut terminated = false;
    let (output, status) = if let Some(mut signals) = signals {
        let stream = child.stdout.take().map(|pipe| std::thread::spawn(move || forward(pipe)));
        for sig in signals.forever() {
            if sig == SIGTERM {
                terminated = true;
                kill_process(Pid::from_child(&child), Signal::TERM)?;
            } else if child.try_wait()?.is_some() {
                break;
            }
        }
        (stream.map(|t| t.join().expect("stdout forwarder")), child.wait()?)
    } else {
        (child.stdout.take().map(forward), child.wait()?)
    };
    let stdout_end = merged.as_mut().map(Seek::stream_position).transpose()?.unwrap_or(0);
    let output = output.unwrap_or(Ok(stdout_end != 0));
    let broken_pipe = matches!(&output, Err(e) if e.kind() == io::ErrorKind::BrokenPipe);
    let stderr_end = err.stream_position()?;
    err.rewind()?;
    let mut first = Vec::new();
    Read::by_ref(&mut err).take(4096).read_to_end(&mut first)?;
    // A client that wrote stdout before refusing still counts as a guard
    // violation, not a native failure. Never replay such a call.
    if !status.success() && stdout_end != 0 && stdout_end < stderr_end && !refused(&first) {
        err.seek(io::SeekFrom::Start(stdout_end))?;
        first.clear();
        Read::by_ref(&mut err).take(4096).read_to_end(&mut first)?;
    }
    if terminated {
        record("signal", &format!("forwarded TERM: {status}"))?;
    } else if !status.success() && status.signal().is_none() && stderr_end != 0 && refused(&first) {
        let why = String::from_utf8_lossy(&first);
        let after = snapshot(&fixture);
        match (before, after, output) {
            (Ok(a), Ok(b), Ok(false)) if a == b => {
                // An upstream importer creates its pack before reading stdin.
                // Let queued peers finish checking before replay can write.
                if let Some((peers, window)) = guard {
                    drop(window);
                    peers.unlock()?;
                    wait_for_guard(&peers, cmd)?;
                }
                return upstream("unsupported", &why);
            }
            (Ok(a), Ok(b), wrote) => {
                let changed = a.keys().chain(b.keys()).find(|p| a.get(*p) != b.get(*p));
                record("changed", &format!("path={changed:?} stdout={wrote:?} {why}"))?;
            }
            (Err(e), _, _) | (_, Err(e), _) => record("unverified", &format!("{e}: {why}"))?,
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
    if terminated && status.signal() == Some(SIGTERM) {
        signal_hook::low_level::emulate_default_handler(SIGTERM)?;
    }
    // Git.pm ignores a real SIGPIPE after closing its reader, but throws on exit 141.
    if broken_pipe {
        signal_hook::low_level::emulate_default_handler(SIGPIPE)?;
    }
    std::process::exit(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or_default()))
}
