//! Caller supplies already parsed endpoints, after checking protocol policy.
mod daemon;
mod external;
use crate::invalid;
pub use external::external_command;
use std::process::{Child, Command, Stdio};
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

#[derive(Clone, Copy, Default)]
pub enum Version {
    V0,
    V1,
    #[default]
    V2,
}
impl Version {
    fn apply(self, command: &mut Command) {
        match self {
            Self::V0 => command.env_remove("GIT_PROTOCOL"),
            Self::V1 => command.env("GIT_PROTOCOL", "version=1"),
            Self::V2 => command.env("GIT_PROTOCOL", "version=2"),
        };
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Service<'a> {
    Fetch(Version),
    Custom(Version, &'a OsStr),
    Push(Version),
}
impl<'a> Service<'a> {
    pub(crate) fn program(self) -> &'a OsStr {
        match self {
            Self::Fetch(_) => OsStr::new("git-upload-pack"),
            Self::Custom(_, program) => program,
            Self::Push(_) => OsStr::new("git-receive-pack"),
        }
    }
    pub(crate) fn version(self) -> Version {
        match self {
            Self::Fetch(version) | Self::Custom(version, _) | Self::Push(version) => version,
        }
    }
}

// A failed negotiation must not leave the helper running or unreaped.
struct Running(Child, Option<fori_core::trace::Child>, Option<OsString>);
impl Drop for Running {
    fn drop(&mut self) {
        let (status, cleanup) = match fori_core::child::try_wait(&mut self.0) {
            Ok(Some(status)) => (Some(status), false),
            _ => {
                let cleanup = self.0.kill().is_ok();
                (fori_core::child::wait(&mut self.0).ok(), cleanup)
            }
        };
        if let (Some(helper), Some(status)) = (&self.2, status) {
            fori_core::child::report_termination(helper, status, cleanup);
        }
        if let (Some(trace), Some(status)) = (self.1.take(), status) {
            trace.finish(Some(self.0.id()), fori_core::child::exit_code(status));
        }
    }
}

pub struct Upload {
    pub input: Box<dyn io::Write + Send>,
    pub output: Box<dyn io::Read + Send>,
    child: Option<Running>,
}
impl Upload {
    pub(crate) fn spawn(mut command: Command) -> io::Result<Self> {
        clean(&mut command);
        Self::spawn_inherited(command, None)
    }

    // Unlike local and SSH services, remote-ext and git proxies inherit
    // the caller's environment (connect.c and transport-helper.c).
    pub fn spawn_inherited(mut command: Command, parameters: Option<&OsStr>) -> io::Result<Self> {
        if let Some(parameters) = parameters {
            command.env("GIT_CONFIG_PARAMETERS", parameters);
        }
        // A peer can refuse the pack before reading it. Suppress SIGPIPE
        // only on this channel so we can still read its rejection report.
        let (stdin, input) = fori_core::child::socket_input()?;
        let trace = fori_core::trace::Child::start(&mut command, "transport");
        let mut child = match command.stdin(stdin).stdout(Stdio::piped()).spawn() {
            Ok(child) => {
                let program = command.get_program();
                let helper = program.as_bytes().starts_with(b"git-remote-").then(|| program.to_owned());
                Running(child, Some(trace), helper)
            }
            Err(err) => {
                trace.finish(None, -1);
                return Err(err);
            }
        };
        let output = child.0.stdout.take().ok_or_else(|| invalid("no child stdout"))?;
        Ok(Self { input: Box::new(input), output: Box::new(output), child: Some(child) })
    }
    // A legacy listing helper may echo the client's final flush before exiting.
    pub(crate) fn drain_flush(&mut self) -> io::Result<()> {
        if self.child.is_some() {
            drop(std::mem::replace(&mut self.input, Box::new(io::sink())));
            io::copy(&mut io::Read::take(&mut self.output, 4), &mut io::sink())?;
        }
        Ok(())
    }
    /// End helper command mode after checking the response reader for buffered data.
    pub fn end_helper(&mut self) -> io::Result<()> {
        self.input.write_all(b"\n")?;
        // Some helpers wait for stdin EOF before closing their output.
        self.input = Box::new(io::sink());
        if io::copy(&mut io::Read::take(&mut self.output, 1), &mut io::sink())? != 0 {
            return Err(io::Error::other("trailing remote helper response"));
        }
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<()> {
        drop(self.input);
        drop(self.output);
        let Some(child) = &mut self.child else { return Ok(()) };
        let status = fori_core::child::wait(&mut child.0)?;
        if !status.success() {
            return Err(io::Error::other(format!("remote service: {status}")));
        }
        Ok(())
    }
    /// Pass `Command::new("git-upload-pack")` or the configured helper.
    /// Direct argv keeps non-UTF8 names intact without a local shell.
    pub fn local(command: Command, path: &Path) -> io::Result<Self> {
        Self::local_version(command, path, Version::V2)
    }
    /// Only the client-selected service is shell text; the repository stays a separate argument.
    pub fn custom_service(program: &OsStr) -> Command {
        // Git run-command.c:prepare_shell_cmd launches a single plain executable directly.
        if !program.as_bytes().iter().any(|b| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(b)) {
            return Command::new(program);
        }
        let mut script = program.to_owned();
        script.push(" \"$@\"");
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c").arg(script).arg(program);
        shell
    }
    pub fn local_version(mut command: Command, path: &Path, version: Version) -> io::Result<Self> {
        check(path.as_os_str())?;
        version.apply(command.arg(path));
        Self::spawn(command)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{packet::Packet, session::Negotiated};
    use fori_core::{Id, Sha1};
    use std::{
        io::Read,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    struct Responses {
        replies: std::vec::IntoIter<Vec<u8>>,
        current: io::Cursor<Vec<u8>>,
        reads: Arc<AtomicUsize>,
    }

    impl Read for Responses {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            if self.current.position() == self.current.get_ref().len() as u64 {
                let Some(next) = self.replies.next() else { return Ok(0) };
                self.current = io::Cursor::new(next);
            }
            self.current.read(out)
        }
    }

    #[test]
    fn direct_and_shell_service_commands() {
        for program in [b"ssh".as_slice(), b"bin/git-upload-pack", b"dir/ssh-\xff"] {
            let program = OsStr::from_bytes(program);
            let command = Upload::custom_service(program);
            assert_eq!(command.get_program(), program);
            assert_eq!(command.get_args().count(), 0);
        }
        for program in ["ssh -v", "'ssh'", "cmd=1 ssh", "~/bin/ssh", "$SSH", "echo;ssh", "ssh%foo", "ssh#1"] {
            let command = Upload::custom_service(OsStr::new(program));
            assert_eq!(command.get_program(), "/bin/sh");
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(args, ["-c", &format!("{program} \"$@\""), program]);
        }
    }

    #[test]
    fn stream_reads_each_small_response_once() -> io::Result<()> {
        let tip = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
        let mut discovery = Vec::new();
        for line in ["version 2\n", "agent=test\n", "ls-refs\n", "fetch=shallow\n", "object-format=sha1\n"] {
            Packet::Data(line.as_bytes()).encode(&mut discovery)?;
        }
        Packet::Flush.encode(&mut discovery)?;
        let mut refs = Vec::new();
        Packet::Data(format!("{tip} refs/heads/main\n").as_bytes()).encode(&mut refs)?;
        Packet::Flush.encode(&mut refs)?;
        let mut pack = Vec::new();
        for line in [b"packfile\n".as_slice(), b"\x01P", b"\x02", b"\x01ACK", b"\x01rest"] {
            Packet::Data(line).encode(&mut pack)?;
        }
        Packet::Flush.encode(&mut pack)?;
        let reads = Arc::new(AtomicUsize::new(0));
        let stream = Responses {
            replies: vec![discovery, refs, pack].into_iter(),
            current: io::Cursor::default(),
            reads: reads.clone(),
        };
        let upload = Upload { input: Box::new(io::sink()), output: Box::new(stream), child: None };
        let peer = Negotiated::start(upload)?;
        let mut listed = Vec::new();
        let session = peer.list::<Sha1>(|item| {
            listed.push(item.id);
            Ok(())
        })?;
        assert_eq!(listed, [Some(tip)]);
        let mut incoming = session.fetch_with(&[tip], &[], &[], None, None, |_, _| Ok(()))?;
        let mut data = Vec::new();
        incoming.read_to_end(&mut data)?;
        incoming.finish()?;
        assert_eq!(data, b"PACKrest");
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        Ok(())
    }
}

fn clean(c: &mut Command) {
    // Repository-local environment names from Git environment.c:local_repo_env.
    for name in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
    ] {
        c.env_remove(name);
    }
}
fn check(value: &OsStr) -> io::Result<()> {
    if value.is_empty() || value.as_bytes().starts_with(b"-") || value.as_bytes().contains(&0) {
        return Err(invalid("invalid upload-pack endpoint"));
    }
    Ok(())
}
fn remote(service: Service<'_>, path: &OsStr) -> OsString {
    let mut bytes = service.program().as_bytes().to_vec();
    bytes.extend_from_slice(b" '");
    for &c in path.as_bytes() {
        if matches!(c, b'\'' | b'!') {
            bytes.extend_from_slice(&[b'\'', b'\\', c, b'\'']);
        } else {
            bytes.push(c)
        }
    }
    bytes.push(b'\'');
    OsString::from_vec(bytes)
}
#[derive(Clone, Copy, PartialEq)]
enum Variant {
    Open,
    Plink,
    Tortoise,
    Simple,
    Auto,
}
#[derive(Clone, Copy)]
pub enum Family {
    V4,
    V6,
}

fn executable(command: &OsStr) -> Vec<u8> {
    let mut quote = None;
    let mut word = Vec::new();
    let mut bytes = command.as_bytes().trim_ascii_start().iter().copied();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' if quote != Some(b'\'') => {
                if let Some(next) = bytes.next() {
                    word.push(next)
                }
            }
            b'\'' | b'"' if quote.is_none() => quote = Some(b),
            _ if quote == Some(b) => quote = None,
            _ if quote.is_none() && b.is_ascii_whitespace() => break,
            _ => word.push(b),
        }
    }
    word
}

#[derive(Default)]
pub struct Ssh {
    /// core.sshCommand, before environment overrides.
    pub command: Option<OsString>,
    /// ssh.variant, before environment overrides.
    pub variant: Option<OsString>,
    pub family: Option<Family>,
}
impl Ssh {
    pub fn connect(&self, host: &OsStr, port: Option<u16>, path: &OsStr) -> io::Result<Upload> {
        self.service(host, port.map(|p| p.to_string()).as_deref(), path, Service::Fetch(Version::V2), Path::new("."))
    }
    pub fn archive(
        &self,
        cwd: &Path,
        host: &OsStr,
        port: Option<&str>,
        path: &OsStr,
        program: &OsStr,
    ) -> io::Result<Upload> {
        self.service(host, port, path, Service::Custom(Version::V0, program), cwd)
    }
    pub(crate) fn service(
        &self,
        host: &OsStr,
        port: Option<&str>,
        path: &OsStr,
        service: Service<'_>,
        cwd: &Path,
    ) -> io::Result<Upload> {
        let version = service.version();
        check(host)?;
        check(path)?;
        let shell = env::var_os("GIT_SSH_COMMAND").or_else(|| self.command.clone());
        let program = shell.clone().or_else(|| env::var_os("GIT_SSH")).unwrap_or_else(|| "ssh".into());
        let variant = env::var_os("GIT_SSH_VARIANT").or_else(|| self.variant.clone()).unwrap_or_else(|| "auto".into());
        let mut kind = match variant.as_bytes().to_ascii_lowercase().as_slice() {
            b"auto" => {
                let word = if shell.is_some() { executable(&program) } else { program.as_bytes().to_vec() };
                match word.rsplit(|&b| b == b'/').next().unwrap_or_default().to_ascii_lowercase().as_slice() {
                    b"ssh" | b"ssh.exe" => Variant::Open,
                    b"plink" | b"plink.exe" => Variant::Plink,
                    b"tortoiseplink" | b"tortoiseplink.exe" => Variant::Tortoise,
                    _ => Variant::Auto,
                }
            }
            b"simple" => Variant::Simple,
            b"plink" | b"putty" => Variant::Plink,
            b"tortoiseplink" => Variant::Tortoise,
            _ => Variant::Open,
        };
        let make = |kind, probe| {
            let mut c = if shell.is_some() { Upload::custom_service(&program) } else { Command::new(&program) };
            if probe {
                c.arg("-G");
            }
            c.current_dir(cwd).env_remove("GIT_PROTOCOL");
            if kind == Variant::Open && !matches!(version, Version::V0) {
                version.apply(c.args(["-o", "SendEnv=GIT_PROTOCOL"]));
            }
            if let Some(family) = self.family {
                c.arg(match family {
                    Family::V4 => "-4",
                    Family::V6 => "-6",
                });
            }
            if kind == Variant::Tortoise {
                c.arg("-batch");
            }
            if let Some(p) = port {
                c.arg(if kind == Variant::Open { "-p" } else { "-P" }).arg(p);
            }
            c.arg(host);
            c
        };
        if kind == Variant::Auto {
            let mut probe = make(Variant::Open, true);
            clean(&mut probe);
            kind = if fori_core::child::status(
                probe.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()),
                "transport",
            )
            .is_ok_and(|s| s.success())
            {
                Variant::Open
            } else {
                Variant::Simple
            };
        }
        if kind == Variant::Simple && (port.is_some() || self.family.is_some()) {
            let feature = match self.family {
                Some(Family::V4) => "-4",
                Some(Family::V6) => "-6",
                None => "setting port",
            };
            // This is an incompatible option for the selected SSH variant,
            // not a missing feature of the client.
            let error = fori_core::Error::invalid(format!("ssh variant 'simple' does not support {feature}"));
            return Err(io::Error::new(io::ErrorKind::Unsupported, error));
        }
        let mut c = make(kind, false);
        c.arg(remote(service, path));
        Upload::spawn(c)
    }
}
