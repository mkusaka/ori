//! The remote side is an installed upload-archive server, never a local
//! archive command. Only pkt-lines cross this process boundary.
use crate::{ExitStatus, output_error, transfer};
use fori_core::{Error, Result};
use fori_net::{
    endpoint::Endpoint,
    packet::{self, Band, Packet, Reader},
    process::{Upload, Version},
};
use fori_repo::Config;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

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
pub(super) fn run(
    config: &Config,
    root: &Path,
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
    let mut format = false;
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
                s if s.starts_with(b"--format=") => format = true,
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
    if !format && let Some(path) = output {
        if path.ends_with(b".zip") {
            forwarded.insert(0, b"--format=zip");
        } else if path.ends_with(b".tgz") || path.ends_with(b".tar.gz") {
            forwarded.insert(0, b"--format=tar.gz");
        }
    }
    let name = remote.ok_or_else(|| Error::invalid("missing archive remote"))?;
    let urls = transfer::config::urls(config, name, false, true)?;
    let url = urls.first().ok_or_else(|| Error::invalid("missing archive URL"))?;
    let (endpoint, ssh) = transfer::connection(config, url)?;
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
    if matches!(endpoint, Endpoint::Http | Endpoint::Https) {
        if service.is_some_and(|s| s != "git-upload-archive") {
            return Err(Error::unsupported("custom HTTP archive service"));
        }
        if !matches!(transfer::version(config)?, Version::V2) {
            return Err(Error::invalid("can't connect to subservice git-upload-archive"));
        }
        let settings = transfer::http::authenticated(config, cwd, url)?;
        let target = output.map(|name| cwd.join(OsStr::from_bytes(name)));
        // Do not expose a partial archive or overwrite a file created during the transfer.
        if let Some(path) = &target
            && path.try_exists().map_err(|e| Error::io("check archive", path, e))?
        {
            return Err(Error::invalid("HTTP archive output already exists"));
        }
        let mut staged = None;
        let status = settings
            .archive(cwd, &transfer::anonymize(url), &request, |input| {
                let dest: &mut dyn Write = if let Some(path) = &target {
                    let dir = path.parent().ok_or_else(|| io::Error::other("missing archive directory"))?;
                    staged.insert(fori_core::TempFile::new(dir, fori_core::FileMode::Normal).map_err(io::Error::other)?)
                } else {
                    out
                };
                receive(input, dest, &mut io::stderr().lock())
            })
            .map_err(transfer::transport_error)?;
        if status == ExitStatus::Success
            && let (Some(file), Some(path)) = (staged, target)
        {
            file.persist_new(&path)?;
        }
        return Ok(status);
    }
    let mut child = match endpoint {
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
    child.input.write_all(&request).map_err(transfer::transport_error)?;
    let mut file = if let Some(name) = output {
        let target = cwd.join(OsStr::from_bytes(name));
        Some(std::fs::File::create(&target).map_err(|e| Error::io("write archive", target, e))?)
    } else {
        None
    };
    let dest: &mut dyn Write = match &mut file {
        Some(f) => f,
        None => out,
    };
    if receive(&mut child.output, dest, &mut io::stderr().lock())
        .map_err(|e| Error::io("receive archive", "remote", e))?
        == ExitStatus::Failure
    {
        return Ok(ExitStatus::Failure);
    }
    child.finish().map_err(|e| Error::io("finish upload-archive", "remote", e))?;
    if let (Some(file), Some(name)) = (file, output) {
        fori_core::close(file).map_err(|e| Error::io("close archive", cwd.join(OsStr::from_bytes(name)), e))?;
    }
    Ok(ExitStatus::Success)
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
