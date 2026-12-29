//! Git remote-ext syntax (builtin/remote-ext.c). The command is an argv
//! template, not shell text. Callers must authorize the ext transport first.
use super::Upload;
use crate::{invalid, packet::Packet};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::Command,
};

/// Return the child and its optional initial git:// request packet.
pub fn external_command(command: &OsStr, service: &OsStr) -> io::Result<(Command, Vec<u8>)> {
    let full = service.as_bytes();
    let short = full.strip_prefix(b"git-").unwrap_or(full);
    let mut rest = command.as_bytes().iter().copied();
    let mut argv = Vec::new();
    let (mut repo, mut vhost) = (None, None);
    while rest.len() != 0 {
        let mut arg = Vec::new();
        let mut special = None;
        while let Some(b) = rest.next() {
            match b {
                b' ' => break,
                b'%' => match rest.next() {
                    Some(c @ (b'%' | b' ')) => arg.push(c),
                    Some(b's') => arg.extend_from_slice(short),
                    Some(b'S') => arg.extend_from_slice(full),
                    Some(c @ (b'G' | b'V')) if arg.is_empty() && special.is_none() => special = Some(c),
                    Some(_) => return Err(invalid("bad remote-ext placeholder")),
                    None => return Err(invalid("remote-ext command has incomplete placeholder")),
                },
                c => arg.push(c),
            }
        }
        match special {
            Some(b'G') => repo = Some(arg),
            Some(b'V') => vhost = Some(arg),
            _ => argv.push(OsString::from_vec(arg)),
        }
    }
    let (program, args) = argv.split_first().ok_or_else(|| invalid("empty remote-ext command"))?;
    let mut child = Command::new(program);
    child.args(args).env("GIT_EXT_SERVICE", service).env("GIT_EXT_SERVICE_NOPREFIX", OsStr::from_bytes(short));
    let mut request = Vec::new();
    if let Some(repo) = repo {
        let mut message = [full, b" ", &repo, b"\0"].concat();
        if let Some(host) = vhost {
            message.extend_from_slice(b"host=");
            message.extend_from_slice(&host);
            message.push(0);
        }
        Packet::Data(&message).encode(&mut request)?;
    }
    Ok((child, request))
}

impl Upload {
    pub fn external(cwd: &Path, command: &OsStr, service: &OsStr, parameters: Option<&OsStr>) -> io::Result<Self> {
        let (mut child, request) = external_command(command, service)?;
        child.current_dir(cwd);
        let mut upload = Self::spawn_inherited(child, parameters)?;
        upload.input.write_all(&request)?;
        Ok(upload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placeholders_and_request() -> io::Result<()> {
        let service = OsStr::new("git-upload-pack");
        let (cmd, request) = external_command(OsStr::new("client %S %s %% a% b %G/r %Vhost"), service)?;
        assert_eq!(cmd.get_program(), "client");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["git-upload-pack", "upload-pack", "%", "a b"]);
        assert_eq!(request.get(4..), Some(b"git-upload-pack /r\0host=host\0".as_slice()));
        for bad in ["client %", "client %X", "client x%G"] {
            assert!(external_command(OsStr::new(bad), service).is_err());
        }
        Ok(())
    }
}
