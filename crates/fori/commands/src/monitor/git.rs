//! Git fsmonitor.c: v2 is the default; negotiate v1 only when a hook
//! refuses v2. The v1 clock is sampled before the query, never afterwards.
use fori_core::{Result, watch};
use fori_index::changes::{Changes, Coverage};
use fori_repo::Repository;
use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime},
};

const LIMIT: usize = 16 * 1024 * 1024;
const FAKE: &[u8] = b"builtin:fake";

type Answer = Coverage<Vec<u8>>;

pub(super) enum Git<'a> {
    Socket(&'a Path),
    Hook { repo: &'a Repository, path: PathBuf, version: Option<u8> },
}
impl<'a> Git<'a> {
    pub(super) fn configured(repo: &'a Repository) -> Result<Option<Self>> {
        let c = &repo.config;
        match c.boolean("core.fsmonitor", false) {
            Ok(false) => Ok(None),
            Ok(true) => Ok(Some(Self::Socket(&repo.layout.git_dir))),
            Err(_) => {
                let version = match c.integer("core.fsmonitorhookversion", -1)? {
                    1 => Some(1),
                    2 => Some(2),
                    _ => None,
                };
                Ok(c.path("core.fsmonitor")?.map(|path| Self::Hook { repo, path, version }))
            }
        }
    }
}

impl Changes for Git<'_> {
    type Token = [u8];
    fn since(self, root: &Path, from: Option<&[u8]>) -> Answer {
        let Ok(now) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) else {
            return Coverage::Full(None);
        };
        let timestamp = now.as_nanos().to_string().into_bytes();
        let old = from.unwrap_or(&timestamp);
        match self {
            Self::Socket(dir) => {
                socket(dir, old).ok().and_then(v2).unwrap_or_else(|| Coverage::Full(Some(FAKE.to_vec())))
            }
            Self::Hook { repo, path, version } => {
                let run = |v: &str| {
                    let name = path.as_os_str();
                    let mut cmd = if name.as_bytes().iter().any(|c| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(c)) {
                        let mut shell = Command::new("/bin/sh");
                        let mut script = name.to_owned();
                        script.push(" \"$@\"");
                        shell.arg("-c").arg(script).arg(name);
                        shell
                    } else {
                        Command::new(name)
                    };
                    cmd.current_dir(root).arg(v).arg(OsStr::from_bytes(old));
                    repo.child_env(&mut cmd);
                    let _query = fori_core::trace::region("fsm_hook", "query");
                    watch::hook(cmd, LIMIT)
                };
                if version != Some(1) {
                    match run("2") {
                        Ok(Some(data)) => return v2(data).unwrap_or(Coverage::Full(Some(Vec::new()))),
                        Ok(None) if version.is_none() => (),
                        _ => return Coverage::Full(Some(Vec::new())),
                    }
                }
                match run("1") {
                    Ok(Some(paths)) => Coverage::reported(timestamp, paths),
                    _ => Coverage::Full(Some(timestamp)),
                }
            }
        }
    }
}

fn v2(mut data: Vec<u8>) -> Option<Answer> {
    let end = memchr::memchr(0, &data)?;
    if !(1..=65535).contains(&end) {
        return None;
    }
    let token = data.get(..end)?.to_vec();
    data.drain(..=end);
    Some(Coverage::reported(token, data))
}

fn socket(dir: &Path, token: &[u8]) -> io::Result<Vec<u8>> {
    let path = dir.join("fsmonitor--daemon.ipc");
    let cwd = std::env::current_dir()?;
    let mut stream = watch::connect(path.strip_prefix(cwd).unwrap_or(&path))?;
    for chunk in token.chunks(65516) {
        write!(stream, "{:04x}", chunk.len() + 4)?;
        stream.write_all(chunk)?;
    }
    stream.write_all(b"0000")?;
    packets(watch::reader(&stream))
}

fn packets(mut input: impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut header = [0; 4];
        input.read_exact(&mut header)?;
        let n = std::str::from_utf8(&header)
            .ok()
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        if n == 0 {
            return Ok(data);
        }
        if !(5..=65520).contains(&n) || Instant::now() >= deadline {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let start = data.len();
        let end = start.checked_add(n - 4).filter(|&n| n <= LIMIT).ok_or(io::ErrorKind::InvalidData)?;
        data.resize(end, 0);
        input.read_exact(data.get_mut(start..).ok_or(io::ErrorKind::InvalidData)?)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_index::changes::Event;

    #[test]
    fn arbitrary_packet_splits_and_short_messages() -> io::Result<()> {
        let raw = b"0005t0007k\0d0007/\0x0000";
        let Some(Coverage::Delta { through, events }) = v2(packets(raw.as_slice())?) else { panic!() };
        assert_eq!(through, b"tk");
        assert_eq!(events.iter().collect::<Vec<_>>(), [Event::Directory(b"d"), Event::Path(b"x")]);
        for n in 0..raw.len() {
            assert!(packets(&raw[..n]).is_err());
        }
        assert_eq!(v2(b"token\0/\0".to_vec()), Some(Coverage::Full(Some(b"token".to_vec()))));
        assert!(v2(b"bad".to_vec()).is_none());
        Ok(())
    }
}
