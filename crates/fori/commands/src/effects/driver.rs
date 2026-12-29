//! Configured low-level merge drivers. Only private temporaries are exposed
//! to the child. The caller decides whether to publish its output.
use fori_core::{Error, FileMode, Result, TempFile, child};
use fori_diff::{merge::DriverInput, text::merge::Outcome};
use rustix::fs::{Mode, OFlags, open};
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Debug)]
struct DriverFailure(std::process::ExitStatus);

impl std::fmt::Display for DriverFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "merge driver failed: {}", self.0)
    }
}
impl std::error::Error for DriverFailure {}

pub(crate) fn failed(error: &Error) -> bool {
    matches!(error.reason(), fori_core::Reason::Io { source, .. }
        if source.get_ref().is_some_and(|e| e.is::<DriverFailure>()))
}

#[test]
fn signal_failure_is_typed() {
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(15);
    assert!(failed(&Error::io("driver", ".", std::io::Error::other(DriverFailure(status)))));
    assert!(!failed(&Error::invalid("merge driver failed")));
}

fn input(root: &Path, bytes: &[u8]) -> Result<fori_core::ClosedTemp> {
    let mut temp = TempFile::new(root, FileMode::Private)?;
    temp.write_all(bytes).map_err(|e| Error::io("write merge input", temp.path(), e))?;
    temp.close()
}

fn quote(out: &mut Vec<u8>, value: &[u8]) {
    out.push(b'\'');
    for &b in value {
        if matches!(b, b'\'' | b'!') {
            out.extend_from_slice(&[b'\'', b'\\', b, b'\'']);
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
}

pub(crate) fn run(root: &Path, script: &[u8], request: DriverInput<'_>) -> Result<Outcome> {
    let [base, ours, theirs] = request.data;
    let files = [input(root, base)?, input(root, ours)?, input(root, theirs)?];
    let mut expanded = Vec::new();
    let mut bytes = script.iter().copied();
    while let Some(ch) = bytes.next() {
        if ch != b'%' {
            expanded.push(ch);
            continue;
        }
        let Some(key) = bytes.next() else {
            expanded.push(ch);
            break;
        };
        match key {
            b'%' => expanded.push(key),
            b'O' | b'A' | b'B' => {
                let slot = match key {
                    b'O' => 0,
                    b'A' => 1,
                    _ => 2,
                };
                let name = files[slot].path().file_name().ok_or_else(|| Error::invalid("missing merge input"))?;
                expanded.extend_from_slice(name.as_bytes());
            }
            b'L' => expanded.extend_from_slice(request.marker_size.to_string().as_bytes()),
            b'P' => quote(&mut expanded, request.path),
            b'S' => quote(&mut expanded, request.labels[0]),
            b'X' => quote(&mut expanded, request.labels[1]),
            b'Y' => quote(&mut expanded, request.labels[2]),
            _ => expanded.extend_from_slice(&[ch, key]),
        }
    }
    let program = OsStr::from_bytes(&expanded);
    let mut cmd = child::shell(program, false);
    cmd.current_dir(root);
    child::prepare_path(&mut cmd);
    let status = child::status(&mut cmd, "merge-driver").map_err(|e| Error::io("run merge driver", root, e))?;
    child::report_signal(program, status);
    if !matches!(status.code(), Some(0..=128)) {
        return Err(Error::io("run merge driver", root, std::io::Error::other(DriverFailure(status))));
    }
    let path = files[1].path();
    let file = File::from(
        open(path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())
            .map_err(|e| Error::invalid(format!("Could not stat '{}': {e}", path.display())))?,
    );
    if !file.metadata().map_err(|e| Error::io("stat", path, e))?.is_file() {
        return Err(Error::invalid("invalid merge driver result"));
    }
    let mut data = Vec::new();
    const LIMIT: u64 = 512 << 20;
    file.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read merge result", path, e))?;
    if data.len() as u64 > LIMIT {
        return Err(Error::invalid("merge driver output exceeds limit"));
    }
    Ok(Outcome { data, conflicts: usize::from(!status.success()), binary: false })
}
