//! The private watch socket. The wire format is not Git's FSMonitor protocol.
use std::{
    ffi::OsStr,
    fs::DirBuilder,
    io::{self, BufReader, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const VERSION: &[u8; 4] = b"FW01";
const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PATH: usize = 4096;
/// Also bounds each root's retained journal.
pub const MAX_EVENTS: usize = 256 * 1024;

/// Not controlled by the worktree, HOME or TMPDIR. Never repair a directory
/// left by somebody else, even if it seems to be empty.
pub fn private_dir() -> io::Result<PathBuf> {
    let uid = rustix::process::geteuid().as_raw();
    // Fault-injection jobs must never stop a developer's running daemon.
    let dir = match std::env::var("FORI_TEST_WATCH_ID") {
        Ok(id) if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) => {
            PathBuf::from(format!("/tmp/fori-watch-{uid}-test-{id}"))
        }
        Err(std::env::VarError::NotPresent) => PathBuf::from(format!("/tmp/fori-watch-{uid}")),
        _ => return Err(invalid()),
    };
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let m = dir.symlink_metadata()?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

/// A suspended daemon can fill the accept queue. A read timeout alone
/// would leave the next client blocked in connect before it could ask.
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketType};
    let addr = SocketAddrUnix::new(path)?;
    let fd = net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    net::connect(&stream, &addr)?;
    stream.set_nonblocking(false)?;
    check_peer(&stream)?;
    Ok(stream)
}

/// Required on *both* connect and accept, before sending even a root name.
pub fn check_peer(stream: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let uid = nix::unistd::getpeereid(stream)?.0.as_raw();
    #[cfg(target_os = "linux")]
    let uid = rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let uid = return Err(io::ErrorKind::Unsupported.into());
    if uid != rustix::process::geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_write_timeout(Some(TIMEOUT))
}

/// A timeout on individual reads lets a fragmented reply extend the
/// interval indefinitely. Spend one budget on the whole request or reply.
pub fn reader(stream: &UnixStream) -> impl Read + '_ {
    BufReader::new(Timed { stream, deadline: Instant::now() + TIMEOUT })
}

struct Timed<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}
impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = match self.stream.set_read_timeout(Some(left)) {
            Ok(()) => self.stream.read(buf)?,
            // Darwin rejects SO_RCVTIMEO after the peer closes, even if
            // the last pkt-line is queued. Never block without the timer.
            #[cfg(target_os = "macos")]
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                rustix::net::recv(self.stream, buf, rustix::net::RecvFlags::DONTWAIT)?.0
            }
            Err(e) => return Err(e),
        };
        if Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(n)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// Fresh for each subscription, even at the same absolute path.
    pub epoch: u128,
    pub position: u64,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn fixed<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}
fn bytes(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let len = u32::from_be_bytes(fixed(r)?) as usize;
    if len > max {
        return Err(invalid());
    }
    let mut b = vec![0; len];
    r.read_exact(&mut b)?;
    Ok(b)
}
fn put(w: &mut impl Write, b: &[u8], max: usize) -> io::Result<()> {
    if b.len() > max {
        return Err(invalid());
    }
    w.write_all(&(b.len() as u32).to_be_bytes())?;
    w.write_all(b)
}
impl Cursor {
    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        Ok(Self { epoch: u128::from_be_bytes(fixed(r)?), position: u64::from_be_bytes(fixed(r)?) })
    }
    pub fn write(self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&self.epoch.to_be_bytes())?;
        w.write_all(&self.position.to_be_bytes())
    }
}

pub struct Query {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub since: Option<Cursor>,
}

impl Query {
    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        if &fixed::<4>(r)? != VERSION {
            return Err(invalid());
        }
        let mut path = || {
            let b = bytes(r, MAX_PATH)?;
            let p = Path::new(OsStr::from_bytes(&b));
            if !p.is_absolute() || b.contains(&0) {
                return Err(invalid());
            }
            Ok(p.to_owned())
        };
        let (root, git_dir) = (path()?, path()?);
        let since = match fixed(r)? {
            [0] => None,
            [1] => Some(Cursor::read(r)?),
            _ => return Err(invalid()),
        };
        Ok(Self { root, git_dir, since })
    }
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(VERSION)?;
        for path in [&self.root, &self.git_dir] {
            put(w, path.as_os_str().as_bytes(), MAX_PATH)?;
        }
        w.write_all(&[u8::from(self.since.is_some())])?;
        if let Some(c) = self.since {
            c.write(w)?;
        }
        Ok(())
    }
}

/// An absent suffix means full scan. EOF, including after a partial reply,
/// is an error, never an empty list of changes.
pub fn reply(w: &mut impl Write, through: Cursor, suffix: Option<&[u8]>) -> io::Result<()> {
    w.write_all(VERSION)?;
    through.write(w)?;
    w.write_all(&[u8::from(suffix.is_some())])?;
    if let Some(paths) = suffix {
        put(w, paths, MAX_EVENTS)?;
    }
    Ok(())
}

pub fn response(r: &mut impl Read) -> io::Result<(Cursor, Option<Vec<u8>>)> {
    if &fixed::<4>(r)? != VERSION {
        return Err(invalid());
    }
    let through = Cursor::read(r)?;
    let suffix = match fixed(r)? {
        [0] => None,
        [1] => {
            let paths = bytes(r, MAX_EVENTS)?;
            if !paths.is_empty() && !paths.ends_with(&[0]) {
                return Err(invalid());
            }
            Some(paths)
        }
        _ => return Err(invalid()),
    };
    Ok((through, suffix))
}

/// The hook can produce an arbitrarily long stream or leave a pipe open.
/// Failure of the executable is distinct from an incomplete observation:
/// only the former permits protocol negotiation.
pub fn hook(command: std::process::Command, limit: usize) -> io::Result<Option<Vec<u8>>> {
    use smol::{Timer, future, io::AsyncReadExt};
    use std::process::Stdio;
    let mut child = smol::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    smol::block_on(future::race(
        async {
            let mut buf = Vec::new();
            stdout.take(limit.saturating_add(1) as u64).read_to_end(&mut buf).await?;
            if buf.len() > limit {
                return Err(invalid());
            }
            Ok(crate::child::completed(child.status().await)?.success().then_some(buf))
        },
        async {
            Timer::after(Duration::from_secs(2)).await;
            Err(io::ErrorKind::TimedOut.into())
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_frame_survives_peer_close() -> io::Result<()> {
        let (mut a, b) = UnixStream::pair()?;
        a.write_all(b"FW01")?;
        let mut input = Timed { stream: &b, deadline: Instant::now() + Duration::from_secs(60) };
        assert_eq!(fixed::<2>(&mut input)?, *b"FW");
        drop(a);
        assert_eq!(fixed::<2>(&mut input)?, *b"01");
        assert_eq!(fixed::<1>(&mut input).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        Ok(())
    }

    #[test]
    fn late_fragment_is_not_coverage() -> io::Result<()> {
        let (mut a, b) = UnixStream::pair()?;
        a.write_all(b"FW01")?;
        let mut input = Timed { stream: &b, deadline: Instant::now() + Duration::from_secs(60) };
        assert_eq!(fixed::<2>(&mut input)?, *b"FW");
        // Even if the remaining bytes are already queued, expiry wins.
        input.deadline = Instant::now();
        assert_eq!(fixed::<2>(&mut input).err().map(|e| e.kind()), Some(io::ErrorKind::TimedOut));
        assert_eq!(fixed::<2>(&mut reader(&b))?, *b"01");
        Ok(())
    }

    #[test]
    fn short_frames_do_not_claim_coverage() -> io::Result<()> {
        let c = Cursor { epoch: 19, position: 33 };
        let q = Query { root: "/a".into(), git_dir: "/b".into(), since: Some(c) };
        let mut buf = Vec::new();
        q.write(&mut buf)?;
        assert_eq!(Query::read(&mut buf.as_slice())?.since, Some(c));
        for suffix in [None, Some(&b""[..]), Some(&b"a\0\xff/\0"[..])] {
            buf.clear();
            reply(&mut buf, c, suffix)?;
            for n in 0..buf.len() {
                assert!(response(&mut &buf[..n]).is_err());
            }
            assert_eq!(response(&mut buf.as_slice())?, (c, suffix.map(Vec::from)));
        }
        let (a, b) = UnixStream::pair()?;
        check_peer(&a)?;
        check_peer(&b)
    }
}
