//! The remote side is an installed upload-archive server, never a local
//! archive command. Only pkt-lines cross this process boundary.
use crate::{
    ExitStatus,
    diff_tree::{Destination, OutputDirectory},
    output_error,
    prune_packed::Stamp,
    transfer,
};
use fori_core::{Error, FileDigest, HashKind, Result, Sha256, TempFile};
use fori_net::{
    endpoint::Endpoint,
    packet::{self, Band, Packet, Reader},
    process::{Upload, Version},
};
use fori_repo::{Config, Repository};
use std::{
    borrow::BorrowMut,
    ffi::{OsStr, OsString},
    io::{self, Read, Seek, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    process::Command,
};

// A helper can block after sending data. Inode identity alone misses edits during that wait.
struct Draft<F> {
    file: F,
    digest: <Sha256 as HashKind>::File,
    len: u64,
}

impl<F: Write> Write for Draft<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.digest.update(&bytes[..n]);
        self.len += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl<F: BorrowMut<TempFile>> Draft<F> {
    fn new(file: F) -> Self {
        Self { file, digest: Default::default(), len: 0 }
    }

    fn intact(&mut self) -> Result<bool> {
        let file = self.file.borrow_mut();
        file.flush().map_err(output_error)?;
        let meta = file.file().metadata().map_err(output_error)?;
        let stamp = Stamp::from_metadata(&meta);
        let mut digest = <Sha256 as HashKind>::File::default();
        let input = file.file_mut();
        input.rewind().map_err(output_error)?;
        let mut remaining = self.len;
        let mut buf = [0; 16384];
        while remaining != 0 {
            let n = input.read(&mut buf).map_err(output_error)?;
            if n == 0 || n as u64 > remaining {
                break;
            }
            remaining -= n as u64;
            digest.update(&buf[..n]);
        }
        Ok(remaining == 0
            && meta.nlink() == 1
            && meta.len() == self.len
            && digest.finish() == self.digest.clone().finish()
            && stamp.matches(file.path()))
    }
}

pub(super) fn requested(args: &[OsString]) -> bool {
    args.iter().take_while(|s| s.as_bytes() != b"--").any(|s| s == "--remote" || s.as_bytes().starts_with(b"--remote="))
}
fn receive(input: impl Read, out: &mut dyn Write, progress: &mut dyn Write) -> io::Result<ExitStatus> {
    let mut reader = Reader::new(input);
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid upload-archive response");
    if !matches!(reader.read_untraced()?, Packet::Data(b"ACK\n" | b"ACK")) || reader.read_untraced()? != Packet::Flush {
        return Err(bad());
    }
    loop {
        match reader.read_untraced()? {
            Packet::Flush => return Ok(ExitStatus::Success),
            Packet::Data(bytes) => match packet::sideband(bytes)? {
                Band::Pack(data) => out.write_all(data)?,
                Band::Progress(msg) => {
                    for line in msg.split_inclusive(|b| *b == b'\n') {
                        if let Some(text) = line.strip_suffix(b"\n") {
                            progress.write_all(b"remote: ")?;
                            progress.write_all(text)?;
                            progress.write_all(b"        \n")?;
                        } else {
                            progress.write_all(line)?;
                        }
                    }
                }
                Band::Fatal(msg) => {
                    writeln!(progress, "remote: {}", String::from_utf8_lossy(msg).trim_end())?;
                    return Ok(ExitStatus::Failure);
                }
            },
            _ => return Err(bad()),
        }
    }
}
fn exchange(
    mut child: Upload,
    request: &[u8],
    stateless: bool,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<ExitStatus>,
) -> io::Result<ExitStatus> {
    child.input.write_all(request)?;
    // One request per archive. Close stdin before checking the final EOF and exit status.
    drop(std::mem::replace(&mut child.input, Box::new(io::sink())));
    let status = consume(&mut child.output)?;
    if status == ExitStatus::Failure {
        return Ok(status);
    }
    if stateless && Reader::new(&mut child.output).read_untraced()? != Packet::ResponseEnd {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected archive response-end packet"));
    }
    if child.output.read(&mut [0])? != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "trailing archive data"));
    }
    child.finish()?;
    Ok(status)
}

pub(super) fn run(
    config: &Config,
    repo: Option<&Repository>,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut args = args.iter();
    let mut remote = None;
    let mut service = None;
    let mut output = None;
    let mut end = false;
    let mut forwarded = Vec::new();
    let mut local_file = false;
    while let Some(arg) = args.next() {
        let s = arg.as_bytes();
        if !end {
            match s {
                b"--exec" => {
                    service = Some(args.next().ok_or_else(|| Error::invalid("missing archive service"))?.as_os_str());
                    continue;
                }
                s if let Some(value) = s.strip_prefix(b"--exec=") => {
                    service = Some(OsStr::from_bytes(value));
                    continue;
                }
                b"--remote" => {
                    remote = Some(args.next().ok_or_else(|| Error::invalid("missing archive remote"))?.as_bytes());
                    continue;
                }
                b"-o" | b"--output" => {
                    output = Some(args.next().ok_or_else(|| Error::invalid("missing archive output"))?.as_bytes());
                    continue;
                }
                s if let Some(value) = s.strip_prefix(b"--remote=") => {
                    remote = Some(value);
                    continue;
                }
                s if let Some(value) = s.strip_prefix(b"--output=") => {
                    output = Some(value);
                    continue;
                }
                s if s.starts_with(b"--format=") => (),
                b"--" | b"--end-of-options" => end = true,
                b"--add-file" => {
                    args.next().ok_or_else(|| Error::invalid("missing archive file"))?;
                    local_file = true;
                    continue;
                }
                s if s.starts_with(b"--add-file=") => {
                    local_file = true;
                    continue;
                }
                b"--no-add-file" | b"--no-add-virtual-file" => local_file = false,
                s if s.starts_with(b"--add-virtual-file=") => (),
                b"-v" | b"--verbose" | b"--list" | b"-l" | [b'-', b'0'..=b'9'] => (),
                s if s.starts_with(b"--prefix=") || s.starts_with(b"--mtime=") => (),
                [b'-', ..] => return Err(Error::unsupported("remote archive option")),
                _ => (),
            }
        }
        forwarded.push(s);
    }
    if local_file {
        eprintln!("remote: fatal: options '--add-file' and '--remote' cannot be used together");
        return Ok(ExitStatus::Failure);
    }
    // Git sends the filename hint first, even when a later explicit format overrides it.
    if let Some(path) = output {
        for (suffix, option) in [
            (".tar", "--format=tar"),
            (".zip", "--format=zip"),
            (".tgz", "--format=tgz"),
            (".tar.gz", "--format=tar.gz"),
        ] {
            if path.len() > suffix.len() && path.ends_with(suffix.as_bytes()) {
                forwarded.insert(0, option.as_bytes());
                break;
            }
        }
    }
    let name = remote.ok_or_else(|| Error::invalid("missing archive remote"))?;
    let url = transfer::config::fetch_url(config, repo.map(|r| &r.layout), Some(name))?;
    let vcs = transfer::config::vcs_url(config, name, &url)?;
    let (endpoint, ssh) = transfer::prepare_connection(config, vcs.as_deref().unwrap_or(&url))?;
    if service.is_some_and(OsStr::is_empty) {
        return Err(Error::invalid("empty archive service"));
    }
    let mut request = Vec::new();
    for arg in forwarded {
        if arg.len() > packet::MAX_DATA - 10 || arg.contains(&b'\n') {
            return Err(Error::invalid("invalid archive argument"));
        }
        Packet::Data(&[b"argument ", arg, b"\n"].concat()).encode(&mut request).map_err(output_error)?;
    }
    Packet::Flush.encode(&mut request).map_err(output_error)?;
    if matches!(endpoint, Endpoint::Http | Endpoint::Https | Endpoint::Helper { .. }) {
        if service.is_some_and(|s| s != "git-upload-archive") {
            return Err(Error::unsupported("custom archive helper service"));
        }
        let version = transfer::version(config)?;
        let target = output.map(|name| cwd.join(OsStr::from_bytes(name)));
        // Do not expose a partial archive or overwrite a file created during the transfer.
        let destination = if let Some(path) = &target {
            let parent = path.parent().ok_or_else(|| Error::invalid("missing archive directory"))?;
            let dir = OutputDirectory::bind(repo, parent)?;
            let name = path.file_name().ok_or_else(|| Error::invalid("missing archive filename"))?;
            if dir.initially_missing() || !path.as_os_str().as_bytes().ends_with(name.as_bytes()) {
                return Err(Error::invalid("invalid archive output path"));
            }
            match path.symlink_metadata() {
                Ok(_) => return Err(Error::invalid("archive output already exists")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("check archive", path, e)),
            }
            Some((dir, name))
        } else {
            None
        };
        let mut staged = None;
        let consume = |input: &mut dyn Read| {
            let dest: &mut dyn Write = if let Some((dir, _)) = &destination {
                let dir = dir.checked_root().map_err(io::Error::other)?;
                staged.insert(Draft::new(TempFile::new(dir, fori_core::FileMode::Normal).map_err(io::Error::other)?))
            } else {
                out
            };
            receive(input, dest, &mut io::stderr().lock())
        };
        let status = if let Endpoint::Helper { name: helper, address } = endpoint {
            let (child, stateless) = transfer::archive_helper(cwd, &helper, &address, name, version)?;
            exchange(child, &request, stateless, consume).map_err(transfer::transport_error)?
        } else {
            if !matches!(version, Version::V2) {
                return Err(Error::invalid("can't connect to subservice git-upload-archive"));
            }
            let settings = transfer::http::settings(config, &url, Some(name))?;
            transfer::http::with_credentials(config, cwd, &url, settings)?
                .archive(cwd, &transfer::anonymize(&url), &request, consume)
                .map_err(transfer::transport_error)?
        };
        if status == ExitStatus::Success
            && let (Some(mut draft), Some((dir, name))) = (staged, destination)
        {
            if !draft.intact()? {
                draft.file.into_closed_path()?;
                return Err(Error::invalid("archive draft changed during transfer"));
            }
            draft.file.persist_new(&dir.checked_root()?.join(name))?;
        }
        return Ok(status);
    }
    let destination = output.map(|name| Destination::for_repo(repo, cwd, name)).transpose()?;
    let root = repo.and_then(|repo| repo.layout.worktree.as_deref()).unwrap_or(cwd);
    let child = match endpoint {
        Endpoint::Local(path) | Endpoint::File(path) => {
            let mut server = service.map_or_else(|| Command::new("git-upload-archive"), Upload::custom_service);
            fori_core::child::prepare_path(&mut server);
            server.current_dir(root);
            Upload::local_version(server, &path, Version::V0)
        }
        Endpoint::Ssh { host, port, path } => {
            ssh.archive(root, &host, port.as_deref(), &path, service.unwrap_or(OsStr::new("git-upload-archive")))
        }
        _ => return Err(Error::unsupported("upload-archive transport")),
    }
    .map_err(transfer::transport_error)?;
    let stream = |dest: &mut dyn Write| {
        exchange(child, &request, false, |input| receive(input, dest, &mut io::stderr().lock()))
            .map_err(|e| Error::io("receive archive", "remote", e))
    };
    let Some(destination) = destination else { return stream(out) };
    let mut rejected = false;
    let result = destination.publish_with(|file| {
        let mut draft = Draft::new(&mut *file);
        let status = stream(&mut draft);
        if !draft.intact()? {
            // Leave the edited inode behind; the destination guard owns the replacement scratch file.
            let current = Stamp::from_metadata(&file.file().metadata().map_err(output_error)?);
            if current.matches(file.path()) {
                let dir = file.path().parent().ok_or_else(|| Error::invalid("missing archive directory"))?;
                let empty = TempFile::new(dir, fori_core::FileMode::Private)?;
                std::mem::replace(file, empty).into_closed_path()?;
            }
            return Err(Error::invalid("archive draft changed during transfer"));
        }
        rejected = status? == ExitStatus::Failure;
        if rejected {
            return Err(Error::invalid("remote rejected archive request"));
        }
        Ok(())
    });
    if rejected { Ok(ExitStatus::Failure) } else { result.map(|()| ExitStatus::Success) }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn damaged_responses() -> io::Result<()> {
        let mut response = Vec::new();
        for packet in [
            Packet::Data(b"ACK\n"),
            Packet::Flush,
            Packet::Data(b"\x02message"),
            Packet::Data(b"\x01bytes"),
            Packet::Flush,
        ] {
            packet.encode(&mut response)?;
        }
        let mut out = Vec::new();
        let mut progress = Vec::new();
        receive(response.as_slice(), &mut out, &mut progress)?;
        assert_eq!(out, b"bytes");
        assert_eq!(progress, b"message");
        for n in 0..4096usize {
            let mut data = response.clone();
            let width = data.len();
            if let Some(b) = data.get_mut(n % width) {
                *b ^= (n / width) as u8;
            }
            if n % 3 == 0 {
                data.truncate(n % width);
            }
            let _ = receive(data.as_slice(), &mut io::sink(), &mut io::sink());
        }
        Ok(())
    }
}
