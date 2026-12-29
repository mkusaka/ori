use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::net::{UnixDatagram, UnixStream},
    path::Path,
};

/// Keep each record in one write (including for shared append destinations).
/// No destination is opened until dispatch has ruled out a refusal.
pub fn publish(target: &str, sid: &str, limit: usize, records: &[String]) -> io::Result<()> {
    publish_with_discard(target, sid, limit, records, || None)
}

/// Only the process that actually creates the sentinel reports overflow.
/// Insert its diagnostic immediately after the version record.
pub fn publish_with_discard(
    target: &str,
    sid: &str,
    limit: usize,
    records: &[String],
    on_discard: impl FnOnce() -> Option<String>,
) -> io::Result<()> {
    let Some((first, rest)) = records.split_first() else { return Ok(()) };
    if let Some(spec) = target.strip_prefix("af_unix:") {
        let path = spec.strip_prefix("stream:").or_else(|| spec.strip_prefix("dgram:")).unwrap_or(spec);
        if !Path::new(path).is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if !spec.starts_with("dgram:") {
            match UnixStream::connect(path) {
                Ok(stream) => return write(stream, records),
                Err(e) if spec.starts_with("stream:") => return Err(e),
                Err(_) => (),
            }
        }
        let socket = UnixDatagram::unbound()?;
        socket.connect(path)?;
        for line in records {
            socket.send(line.as_bytes())?;
        }
        return Ok(());
    }
    if target == "1" || target == "2" || target.eq_ignore_ascii_case("true") {
        return write(io::stderr().lock(), records);
    }
    let fd;
    let path = if matches!(target.as_bytes(), [b'3'..=b'9']) {
        fd = format!("/dev/fd/{target}");
        Path::new(&fd)
    } else {
        Path::new(target)
    };
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !path.is_dir() {
        return write(OpenOptions::new().append(true).create(path.as_os_str() == target).open(path)?, records);
    }
    if limit > 0 {
        let sentinel = path.join("git-trace2-discard");
        if sentinel.exists() {
            return Ok(());
        }
        // readdir in Git counts '.' and '..' too.
        let remaining = limit.saturating_sub(2);
        if path.read_dir()?.take(remaining).count() == remaining {
            let mut file = File::create_new(sentinel)?;
            file.write_all(first.as_bytes())?;
            if let Some(diagnostic) = on_discard() {
                file.write_all(diagnostic.as_bytes())?;
            }
            return write(file, rest);
        }
    }
    let leaf = sid.rsplit('/').next().unwrap_or_default();
    for n in 0..10 {
        let name = if n == 0 { path.join(leaf) } else { path.join(format!("{leaf}.{n}")) };
        match File::create_new(name) {
            Ok(file) => return write(file, records),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The binary pack stream is a legacy target, not a Trace2 record stream.
pub fn publish_pack(target: &str, mut source: File) -> io::Result<()> {
    use io::Seek;
    source.rewind()?;
    if target == "1" || target == "2" || target.eq_ignore_ascii_case("true") {
        io::copy(&mut source, &mut io::stderr().lock())?;
    } else {
        let mut out = if matches!(target.as_bytes(), [b'3'..=b'9']) {
            OpenOptions::new().write(true).open(format!("/dev/fd/{target}"))?
        } else if Path::new(target).is_absolute() {
            OpenOptions::new().append(true).create(true).open(target)?
        } else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        io::copy(&mut source, &mut out)?;
    }
    Ok(())
}

fn write(mut out: impl Write, records: &[String]) -> io::Result<()> {
    for line in records {
        out.write_all(line.as_bytes())?;
    }
    Ok(())
}
