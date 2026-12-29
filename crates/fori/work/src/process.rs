use fori_core::{Error, Result};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Child, ChildStdout, Stdio},
};

const PAYLOAD: usize = 65516;
/// IDs are the hexadecimal bytes sent on the filter protocol.
#[derive(Default, Clone, Copy, Debug)]
pub struct FilterMeta<'a> {
    pub reference: Option<&'a [u8]>,
    pub treeish: Option<&'a [u8]>,
    pub blob: Option<&'a [u8]>,
}
#[derive(Clone, Copy)]
pub(crate) enum Direction<'a> {
    Clean,
    Smudge(FilterMeta<'a>),
}
impl Direction<'_> {
    fn capability(self) -> usize {
        match self {
            Self::Clean => 0,
            Self::Smudge(_) => 1,
        }
    }
}
fn field(out: &mut impl Write, key: &[u8], value: &[u8]) -> io::Result<()> {
    let len = key.len().saturating_add(value.len()).saturating_add(1);
    if len > PAYLOAD {
        return Err(protocol());
    }
    write!(out, "{:04x}", len + 4)?;
    out.write_all(key)?;
    out.write_all(value)?;
    out.write_all(b"\n")?;
    if fori_core::trace::packet_sink().is_some() {
        trace(true, &[key, value, b"\n"].concat());
    }
    Ok(())
}
fn trace(outgoing: bool, bytes: &[u8]) {
    if let Some(send) = fori_core::trace::packet_sink() {
        fori_core::trace::with_packet_identity("git", || send(outgoing, bytes));
    }
}
fn marker(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"0000")?;
    trace(true, b"0000");
    Ok(())
}
fn protocol() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid filter protocol")
}
fn send(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    if data.len() > PAYLOAD {
        return Err(protocol());
    }
    write!(out, "{:04x}", data.len() + 4)?;
    out.write_all(data)?;
    trace(true, data);
    Ok(())
}
fn packet(input: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<bool> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let len = header
        .iter()
        .try_fold(0usize, |n, &b| char::from(b).to_digit(16).map(|x| n * 16 + x as usize))
        .ok_or_else(protocol)?;
    if len == 0 {
        trace(false, b"0000");
        return Ok(false);
    }
    let size = len.checked_sub(4).filter(|n| *n <= PAYLOAD).ok_or_else(protocol)?;
    let start = buf.len();
    buf.try_reserve(size).map_err(io::Error::other)?;
    buf.resize(start + size, 0);
    input.read_exact(&mut buf[start..])?;
    trace(false, &buf[start..]);
    Ok(true)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Success,
    Error,
    Abort,
    Delayed,
    Unknown,
}
struct Process {
    program: std::ffi::OsString,
    cleanup: bool,
    child: Child,
    trace: Option<fori_core::trace::Child>,
    input: Option<fori_core::child::ChildInput>,
    output: BufReader<ChildStdout>,
    line: Vec<u8>,
    enabled: [bool; 2],
    delay: bool,
}
impl Drop for Process {
    fn drop(&mut self) {
        self.input.take();
        let status = fori_core::child::wait(&mut self.child);
        if let Ok(status) = status {
            fori_core::child::report_termination(&self.program, status, self.cleanup);
        }
        if let Some(trace) = self.trace.take() {
            trace.finish(Some(self.child.id()), status.map_or(-1, fori_core::child::exit_code));
        }
    }
}
impl Process {
    fn start(root: &Path, repo: &fori_repo::Repository, cmd: &[u8]) -> io::Result<Self> {
        let program = OsStr::from_bytes(cmd);
        let mut command = fori_core::child::shell(program, false);
        repo.child_env(&mut command);
        let (reader, writer) = fori_core::child::socket_input()?;
        command.current_dir(root).stdin(reader).stdout(Stdio::piped());
        let trace = fori_core::trace::Child::start(&mut command, "subprocess");
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                trace.finish(None, -1);
                return Err(err);
            }
        };
        let output = BufReader::new(child.stdout.take().ok_or_else(protocol)?);
        let mut p = Self {
            program: program.to_owned(),
            cleanup: false,
            child,
            trace: Some(trace),
            input: Some(writer),
            output,
            line: Vec::new(),
            enabled: [false; 2],
            delay: false,
        };
        if let Err(e) = p.handshake() {
            p.terminate();
            return Err(e);
        }
        Ok(p)
    }
    fn terminate(&mut self) {
        if matches!(fori_core::child::try_wait(&mut self.child), Ok(Some(_))) {
            return;
        }
        self.cleanup = self.child.kill().is_ok();
    }
    fn input(&mut self) -> io::Result<BufWriter<&mut fori_core::child::ChildInput>> {
        Ok(BufWriter::new(self.input.as_mut().ok_or_else(protocol)?))
    }
    fn next(&mut self) -> io::Result<Option<&[u8]>> {
        self.line.clear();
        if !packet(&mut self.output, &mut self.line)? {
            return Ok(None);
        }
        Ok(Some(self.line.strip_suffix(b"\n").unwrap_or(&self.line)))
    }
    fn handshake(&mut self) -> io::Result<()> {
        {
            let mut out = self.input()?;
            send(&mut out, b"git-filter-client\n")?;
            send(&mut out, b"version=2\n")?;
            marker(&mut out)?;
            out.flush()?
        }
        let hello = self.next()?.ok_or_else(protocol)?;
        if hello != b"git-filter-server" {
            let _ = writeln!(
                io::stderr(),
                "error: Unexpected line '{}', expected git-filter-server",
                String::from_utf8_lossy(hello)
            );
            return Err(protocol());
        }
        if self.next()? != Some(b"version=2") || self.next()?.is_some() {
            return Err(protocol());
        }
        {
            let mut out = self.input()?;
            for cap in [b"capability=clean\n".as_slice(), b"capability=smudge\n", b"capability=delay\n"] {
                send(&mut out, cap)?
            }
            marker(&mut out)?;
            out.flush()?
        }
        while let Some(line) = self.next()? {
            match line {
                b"capability=clean" => self.enabled[0] = true,
                b"capability=smudge" => self.enabled[1] = true,
                b"capability=delay" => self.delay = true,
                _ => (),
            }
        }
        Ok(())
    }
    fn status(&mut self, mut status: Status) -> io::Result<Status> {
        while let Some(line) = self.next()? {
            if let Some(s) = line.strip_prefix(b"status=") {
                status = match s {
                    b"success" => Status::Success,
                    b"error" => Status::Error,
                    b"abort" => Status::Abort,
                    b"delayed" => Status::Delayed,
                    _ => Status::Unknown,
                }
            }
        }
        if status == Status::Unknown {
            return Err(protocol());
        }
        Ok(status)
    }
    fn available(&mut self, limit: usize) -> io::Result<Vec<Vec<u8>>> {
        {
            let mut out = self.input()?;
            send(&mut out, b"command=list_available_blobs\n")?;
            marker(&mut out)?;
            out.flush()?;
        }
        let mut paths = Vec::new();
        while let Some(line) = self.next()? {
            if paths.len() >= limit {
                return Err(protocol());
            }
            paths.push(line.strip_prefix(b"pathname=").ok_or_else(protocol)?.to_vec());
        }
        if self.status(Status::Unknown)? != Status::Success {
            return Err(protocol());
        }
        Ok(paths)
    }
    fn request(
        &mut self,
        direction: Direction<'_>,
        name: &[u8],
        data: &[u8],
        result: &mut Vec<u8>,
        allow_delay: bool,
    ) -> io::Result<Status> {
        let can_delay = allow_delay && self.delay && matches!(direction, Direction::Smudge(_));
        {
            let mut out = self.input()?;
            send(
                &mut out,
                match direction {
                    Direction::Clean => b"command=clean\n",
                    Direction::Smudge(_) => b"command=smudge\n",
                },
            )?;
            field(&mut out, b"pathname=", name)?;
            if let Direction::Smudge(meta) = direction {
                for (key, value) in
                    [(b"ref=".as_slice(), meta.reference), (b"treeish=", meta.treeish), (b"blob=", meta.blob)]
                {
                    if let Some(value) = value {
                        field(&mut out, key, value)?
                    }
                }
            }
            if can_delay {
                send(&mut out, b"can-delay=1\n")?;
            }
            marker(&mut out)?;
            for chunk in data.chunks(PAYLOAD) {
                send(&mut out, chunk)?
            }
            marker(&mut out)?;
            out.flush()?
        }
        let status = self.status(Status::Unknown)?;
        if status == Status::Delayed && !can_delay {
            return Err(protocol());
        }
        if status != Status::Success {
            return Ok(status);
        }
        result.clear();
        while packet(&mut self.output, result)? {}
        match self.status(status)? {
            Status::Delayed => Err(protocol()),
            other => Ok(other),
        }
    }
}
#[derive(Default)]
pub(crate) struct Filters {
    running: BTreeMap<Vec<u8>, Process>,
    result: Vec<u8>,
    delay: bool,
    delayed: bool,
}
impl Filters {
    pub(crate) fn available(&mut self, cmd: &[u8], limit: usize) -> Result<Vec<Vec<u8>>> {
        let process = self.running.get_mut(cmd).ok_or_else(|| Error::invalid("missing delayed filter"))?;
        process.available(limit).map_err(|e| {
            process.terminate();
            Error::io("list available blobs", "filter", e)
        })
    }
    pub(crate) fn request_delay(&mut self, allow: bool) -> bool {
        self.delay = allow;
        std::mem::take(&mut self.delayed)
    }
    pub(crate) fn apply(
        &mut self,
        direction: Direction<'_>,
        repo: &fori_repo::Repository,
        cmd: &[u8],
        name: &[u8],
        data: &mut Vec<u8>,
        required: bool,
    ) -> Result<bool> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
        let failure =
            |e: io::Error| if required { Err(Error::io("required process filter", root, e)) } else { Ok(true) };
        if !self.running.contains_key(cmd) {
            match Process::start(root, repo, cmd) {
                Ok(p) => {
                    self.running.insert(cmd.into(), p);
                }
                Err(e) => return failure(e),
            }
        }
        let p = self.running.get_mut(cmd).ok_or_else(|| Error::invalid("missing filter process"))?;
        if !p.enabled[direction.capability()] {
            return if required { Err(Error::invalid("filter lacks required capability")) } else { Ok(false) };
        }
        match p.request(direction, name, data, &mut self.result, self.delay) {
            Ok(Status::Delayed) => {
                self.delayed = true;
                Ok(true)
            }
            Ok(Status::Success) => {
                std::mem::swap(data, &mut self.result);
                Ok(true)
            }
            Ok(status) => {
                if status == Status::Abort {
                    p.enabled[direction.capability()] = false
                }
                failure(io::Error::other("filter declined input"))
            }
            Err(e) => {
                // Unlike status=error or status=abort, a broken conversation
                // forces a restart. Even optional filters report that failure.
                let _ = writeln!(io::stderr(), "error: external filter '{}' failed", String::from_utf8_lossy(cmd));
                p.terminate();
                self.running.remove(cmd);
                failure(e)
            }
        }
    }
}
