//! Git transports, packet-line framing, smart protocol services, and bundles.
//!
//! This module only implements protocol semantics. Network HTTP I/O is supplied
//! by callers through [`ByteStream`], and service processes are explicitly
//! selected by callers so ori never falls back to a Git executable.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::config::{Config, is_true};
use crate::fsync::{Component as FsyncComponent, Policy as FsyncPolicy};
use crate::hash::HashKind;
use crate::object::typed::{Commit, Tag, Tree};
use crate::object::{GitObject, ObjectKind};
use crate::packfile::{
    BaseObject, PackIndex, PackInputObject, PackParser, PackWriteOptions, PackWriter,
};
use crate::refs::{ExpectedValue, RefChange, RefValue, write_ref_lockfile_with_policy};
use crate::repo::Repository;
use crate::{Error, ObjectId, Result};

pub const MAX_PKT_LINE: usize = 65_520;
pub const MAX_PKT_PAYLOAD: usize = MAX_PKT_LINE - 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Data(Vec<u8>),
    Flush,
    Delim,
    ResponseEnd,
}

fn packet_length(bytes: &[u8]) -> Result<usize> {
    if bytes.len() != 4 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err("invalid pkt-line length".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid pkt-line length")?;
    usize::from_str_radix(text, 16).map_err(|_| "invalid pkt-line length".into())
}

pub fn encode_packet(packet: &Packet) -> Result<Vec<u8>> {
    let encoded = match packet {
        Packet::Flush => Ok(b"0000".to_vec()),
        Packet::Delim => Ok(b"0001".to_vec()),
        Packet::ResponseEnd => Ok(b"0002".to_vec()),
        Packet::Data(data) => {
            if data.is_empty() {
                return Err("empty pkt-line payload is discouraged".into());
            }
            if data.len() > MAX_PKT_PAYLOAD {
                return Err("pkt-line payload exceeds maximum length".into());
            }
            let length = data.len() + 4;
            let mut packet = format!("{length:04x}").into_bytes();
            packet.extend_from_slice(data);
            Ok(packet)
        }
    };
    if encoded.is_ok() {
        trace_packet(">", packet);
    }
    encoded
}

fn trace_packet(direction: &str, packet: &Packet) {
    let Some(trace) = env::var_os("GIT_TRACE_PACKET") else {
        return;
    };
    let payload = match packet {
        Packet::Flush => "0000".to_owned(),
        Packet::Delim => "0001".to_owned(),
        Packet::ResponseEnd => "0002".to_owned(),
        Packet::Data(data) => {
            let data = data.strip_suffix(b"\n").unwrap_or(data);
            if data
                .iter()
                .all(|byte| !byte.is_ascii_control() || *byte == b'\t')
            {
                String::from_utf8_lossy(data).into_owned()
            } else {
                "[binary packet]".to_owned()
            }
        }
    };
    let line = format!("packet: {direction} {payload}\n");
    if trace == std::ffi::OsStr::new("1") || trace == std::ffi::OsStr::new("2") {
        eprint!("{line}");
    } else if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(trace) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn encode_packets(packets: &[Packet]) -> Result<Vec<u8>> {
    let mut encoded = Vec::new();
    for packet in packets {
        encoded.extend_from_slice(&encode_packet(packet)?);
    }
    Ok(encoded)
}

/// Decode a complete pkt-line byte stream. A missing LF is valid; empty data
/// packets (0004) are retained as empty payloads for interoperability.
pub fn decode_packets(bytes: &[u8]) -> Result<Vec<Packet>> {
    let (packets, consumed) = decode_packet_prefix(bytes)?;
    if consumed != bytes.len() {
        return Err("trailing bytes after pkt-line stream".into());
    }
    Ok(packets)
}

fn decode_packet_prefix(bytes: &[u8]) -> Result<(Vec<Packet>, usize)> {
    let mut packets = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let end = position.checked_add(4).ok_or("pkt-line offset overflow")?;
        let length = packet_length(
            bytes
                .get(position..end)
                .ok_or("truncated pkt-line header")?,
        )?;
        position = end;
        match length {
            0 => packets.push(Packet::Flush),
            1 => packets.push(Packet::Delim),
            2 => packets.push(Packet::ResponseEnd),
            3 => return Err("invalid reserved pkt-line marker 0003".into()),
            4..=MAX_PKT_LINE => {
                let end = position
                    .checked_add(length - 4)
                    .ok_or("pkt-line offset overflow")?;
                packets.push(Packet::Data(
                    bytes
                        .get(position..end)
                        .ok_or("truncated pkt-line payload")?
                        .to_vec(),
                ));
                position = end;
            }
            _ => return Err("pkt-line length exceeds maximum".into()),
        }
    }
    for packet in &packets {
        trace_packet("<", packet);
    }
    Ok((packets, position))
}

pub fn read_packet<R: Read>(reader: &mut R) -> Result<Packet> {
    read_packet_or_eof(reader)?.ok_or_else(|| "the remote end hung up unexpectedly".into())
}

/// Reads a server's opening packets up to the first flush. EOF before the
/// first packet means the connection itself failed.
pub fn read_advertisement<R: Read>(reader: &mut R) -> Result<Vec<u8>> {
    let mut advertisement = Vec::new();
    let mut packet = read_packet_or_eof(reader)?.ok_or_else(|| {
        Error::fatal(
            "Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.",
        )
    })?;
    loop {
        advertisement.extend_from_slice(&encode_packet(&packet)?);
        if packet == Packet::Flush {
            return Ok(advertisement);
        }
        packet = read_packet(reader)?;
    }
}

pub fn read_packet_or_eof<R: Read>(reader: &mut R) -> Result<Option<Packet>> {
    let mut header = [0; 4];
    let first = reader.read(&mut header[..1])?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..])?;
    let length = packet_length(&header)?;
    let packet = match length {
        0 => Packet::Flush,
        1 => Packet::Delim,
        2 => Packet::ResponseEnd,
        3 => return Err("invalid reserved pkt-line marker 0003".into()),
        4..=MAX_PKT_LINE => {
            let mut payload = vec![0; length - 4];
            reader.read_exact(&mut payload)?;
            Packet::Data(payload)
        }
        _ => return Err("pkt-line length exceeds maximum".into()),
    };
    trace_packet("<", &packet);
    Ok(Some(packet))
}

pub fn write_packet<W: Write>(writer: &mut W, packet: &Packet) -> Result<()> {
    writer.write_all(&encode_packet(packet)?)?;
    writer.flush()?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebandMode {
    SideBand,
    SideBand64k,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sideband {
    Pack(Vec<u8>),
    Progress(Vec<u8>),
    Error(Vec<u8>),
    KeepAlive,
    Flush,
}

pub fn encode_sideband(channel: u8, data: &[u8], mode: SidebandMode) -> Result<Vec<u8>> {
    if !(1..=3).contains(&channel) {
        return Err("invalid sideband channel".into());
    }
    let limit = match mode {
        SidebandMode::SideBand => 999,
        SidebandMode::SideBand64k => MAX_PKT_PAYLOAD - 1,
    };
    if data.len() > limit {
        return Err("sideband payload exceeds negotiated packet size".into());
    }
    let mut payload = Vec::with_capacity(data.len() + 1);
    payload.push(channel);
    payload.extend_from_slice(data);
    let mut bytes = format!("{:04x}", payload.len() + 4).into_bytes();
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

pub fn decode_sideband(bytes: &[u8]) -> Result<Vec<Sideband>> {
    decode_packets(bytes)?
        .into_iter()
        .map(|packet| match packet {
            Packet::Data(data) => match data.split_first() {
                Some((1, rest)) if !rest.is_empty() => Ok(Sideband::Pack(rest.to_vec())),
                Some((1, _)) => Err("empty sideband pack packet".into()),
                Some((2, [])) => Ok(Sideband::KeepAlive),
                Some((2, rest)) => Ok(Sideband::Progress(rest.to_vec())),
                Some((3, rest)) => Ok(Sideband::Error(rest.to_vec())),
                _ => Err("invalid sideband channel".into()),
            },
            Packet::Flush => Ok(Sideband::Flush),
            Packet::Delim | Packet::ResponseEnd => {
                Err("unexpected special packet in sideband".into())
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteUrl {
    Local(String),
    File(String),
    Ssh {
        user: Option<String>,
        host: String,
        port: Option<u16>,
        path: String,
    },
    Git {
        host: String,
        port: Option<u16>,
        path: String,
    },
    Http(String),
    Https(String),
}

impl RemoteUrl {
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() || input.contains('\0') {
            return Err("empty or invalid remote URL".into());
        }
        if input.starts_with("ext::") {
            return Err("external remote helpers (ext::) are disabled".into());
        }
        if let Some(value) = input.strip_prefix("file://") {
            let path = if let Some(rest) = value.strip_prefix("localhost/") {
                format!("/{rest}")
            } else if value.starts_with('/') {
                value.to_owned()
            } else {
                return Err("file URL must use an empty or localhost authority".into());
            };
            return Ok(Self::File(percent_decode(&path)?));
        }
        if let Some(rest) = ["ssh://", "git+ssh://", "ssh+git://"]
            .iter()
            .find_map(|scheme| input.strip_prefix(scheme))
        {
            let (authority, path) = rest
                .split_once('/')
                .ok_or("ssh URL is missing repository path")?;
            let (user, host, port) = split_ssh_authority(authority)?;
            if host.is_empty() {
                return Err("ssh URL is missing host".into());
            }
            return Ok(Self::Ssh {
                user: user.map(|user| percent_decode(&user)).transpose()?,
                host,
                port,
                path: ssh_path(&format!("/{path}")),
            });
        }
        if let Some(rest) = input.strip_prefix("git://") {
            let (authority, path) = rest.split_once('/').ok_or("git URL is missing path")?;
            let (host, port) = split_host_port(authority)?;
            if host.is_empty() {
                return Err("git URL is missing host".into());
            }
            return Ok(Self::Git {
                host,
                port,
                path: format!("/{path}"),
            });
        }
        for (scheme, https) in [("https://", true), ("http://", false)] {
            if input.starts_with(scheme) {
                return Ok(if https {
                    Self::Https(input.to_owned())
                } else {
                    Self::Http(input.to_owned())
                });
            }
        }
        if input.split_once("::").is_some_and(|(helper, _)| {
            !helper.is_empty()
                && helper
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        }) {
            return Err("unsupported remote helper syntax".into());
        }
        if let Some(colon) = scp_colon(input) {
            let (user, host, port) = split_ssh_authority(&input[..colon])?;
            if !host.is_empty() {
                return Ok(Self::Ssh {
                    user,
                    host,
                    port,
                    path: ssh_path(&input[colon + 1..]),
                });
            }
        }
        Ok(Self::Local(input.to_owned()))
    }

    pub fn local_path(&self) -> Option<&str> {
        match self {
            Self::Local(path) | Self::File(path) => Some(path),
            _ => None,
        }
    }
}

/// A remote `/~user/repo` path means `~user/repo` relative to that home.
fn ssh_path(path: &str) -> String {
    path.strip_prefix('/')
        .filter(|rest| rest.starts_with('~'))
        .unwrap_or(path)
        .to_owned()
}

/// The colon ending the host of an scp-like `[user@]host:path`, if `input`
/// has that shape: a bracketed host may contain colons, and no slash may come
/// before the separating colon.
fn scp_colon(input: &str) -> Option<usize> {
    if input.starts_with('/') || input.starts_with("./") || input.starts_with("../") {
        return None;
    }
    let host_start = input
        .find('@')
        .filter(|at| !input[..*at].contains(['/', '[', ':']))
        .map_or(0, |at| at + 1);
    let search_from = if input[host_start..].starts_with('[') {
        host_start + input[host_start..].find(']')? + 1
    } else {
        host_start
    };
    let colon = search_from + input[search_from..].find(':')?;
    let authority = &input[..colon];
    (!authority.is_empty() && !authority.contains('/') && !authority.contains(char::is_whitespace))
        .then_some(colon)
}

/// Splits `[user@]host[:port]` where the host, or `user@host:port` as a
/// whole, may be enclosed in brackets.
fn split_ssh_authority(authority: &str) -> Result<(Option<String>, String, Option<u16>)> {
    let parse_port = |port: &str| -> Result<Option<u16>> {
        if port.is_empty() {
            Ok(None)
        } else {
            port.parse()
                .map(Some)
                .map_err(|_| "invalid host port".into())
        }
    };
    let (inner, mut port) = match (authority.find('['), authority.find(']')) {
        (Some(open), Some(close)) if open < close => {
            let tail = &authority[close + 1..];
            let port = match tail.strip_prefix(':') {
                Some(port) => parse_port(port)?,
                None if tail.is_empty() => None,
                None => return Err("invalid host port".into()),
            };
            (
                format!("{}{}", &authority[..open], &authority[open + 1..close]),
                port,
            )
        }
        _ => (authority.to_owned(), None),
    };
    let (user, host) = match inner.rsplit_once('@') {
        Some((user, host)) if !user.is_empty() => (Some(user.to_owned()), host.to_owned()),
        _ => (None, inner),
    };
    let host = match host.split_once(':') {
        Some((name, rest)) if port.is_none() && rest.bytes().all(|b| b.is_ascii_digit()) => {
            port = parse_port(rest)?;
            name.to_owned()
        }
        _ => host,
    };
    Ok((user, host, port))
}

fn split_host_port(authority: &str) -> Result<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']').ok_or("unterminated IPv6 host")?;
        let host = rest[..end].to_owned();
        let tail = &rest[end + 1..];
        let port = if tail.is_empty() {
            None
        } else {
            Some(
                tail.strip_prefix(':')
                    .ok_or("invalid host port")?
                    .parse()
                    .map_err(|_| "invalid host port")?,
            )
        };
        return Ok((host, port));
    }
    match authority.rsplit_once(':') {
        Some((host, port))
            if !host.contains(':')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Ok((
                host.to_owned(),
                Some(port.parse().map_err(|_| "invalid host port")?),
            ))
        }
        _ => Ok((authority.to_owned(), None)),
    }
}

fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .ok_or("invalid percent escape in URL")?;
            let text = std::str::from_utf8(hex).map_err(|_| "invalid percent escape in URL")?;
            output.push(u8::from_str_radix(text, 16).map_err(|_| "invalid percent escape in URL")?);
            i += 3;
        } else {
            output.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(output).map_err(|_| "URL path is not valid UTF-8".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refspec {
    pub force: bool,
    pub negative: bool,
    pub source: String,
    pub destination: Option<String>,
}

impl Refspec {
    pub fn parse(value: &str) -> Result<Self> {
        if value.is_empty()
            || value.chars().any(char::is_whitespace)
            || value.chars().any(char::is_control)
            || value.matches(':').count() > 1
        {
            return Err("invalid refspec".into());
        }
        let (force, value) = if let Some(value) = value.strip_prefix('+') {
            (true, value)
        } else {
            (false, value)
        };
        let (negative, value) = if let Some(value) = value.strip_prefix('^') {
            (true, value)
        } else {
            (false, value)
        };
        if negative && force {
            return Err("negative refspec cannot be forced".into());
        }
        let (source, destination) = match value.split_once(':') {
            Some((source, destination)) => (source, Some(destination)),
            None => (value, None),
        };
        if source.matches('*').count() > 1
            || source.contains(['?', '['])
            || (negative && destination.is_some())
            || (negative && source.contains('*') && source.matches('*').count() != 1)
        {
            return Err("invalid refspec".into());
        }
        if let Some(dst) = destination
            && (dst.matches('*').count() > 1
                || dst.contains(['?', '['])
                || source.contains('*') != dst.contains('*')
                || (!dst.is_empty() && !crate::refs::valid_refname(dst, true, true)))
        {
            return Err("invalid refspec destination".into());
        }
        Ok(Self {
            force,
            negative,
            source: source.to_owned(),
            destination: destination.map(str::to_owned),
        })
    }

    pub fn parse_fetch(value: &str) -> Result<Self> {
        if value.is_empty() {
            return Ok(Self {
                force: false,
                negative: false,
                source: String::new(),
                destination: None,
            });
        }
        let spec = Self::parse(value)?;
        if spec.source.contains('~') || (spec.source.contains('^') && !spec.negative) {
            return Err("invalid fetch refspec source".into());
        }
        Ok(spec)
    }

    pub fn parse_push(value: &str) -> Result<Self> {
        if value.is_empty() {
            return Err("empty push refspec".into());
        }
        let spec = Self::parse(value)?;
        if !spec.source.is_empty() && spec.destination.as_deref() == Some("") {
            return Err("invalid push refspec destination".into());
        }
        Ok(spec)
    }

    pub fn matches_source(&self, value: &str) -> bool {
        wildcard_match(&self.source, value).is_some()
    }

    pub fn map_source(&self, value: &str) -> Option<String> {
        let capture = wildcard_match(&self.source, value)?;
        let destination = self.destination.as_ref()?;
        Some(destination.replace('*', capture))
    }

    pub fn map_destination(&self, value: &str) -> Option<String> {
        let capture = wildcard_match(self.destination.as_deref()?, value)?;
        Some(self.source.replace('*', capture))
    }
}

fn wildcard_match<'a>(pattern: &str, value: &'a str) -> Option<&'a str> {
    if let Some((before, after)) = pattern.split_once('*') {
        if value.starts_with(before)
            && value.ends_with(after)
            && value.len() >= before.len() + after.len()
        {
            Some(&value[before.len()..value.len() - after.len()])
        } else {
            None
        }
    } else if pattern == value {
        Some("")
    } else {
        None
    }
}

pub fn matches_refspecs(refspecs: &[Refspec], refname: &str) -> bool {
    let positives = refspecs.iter().filter(|r| !r.negative).collect::<Vec<_>>();
    let negatives = refspecs.iter().filter(|r| r.negative).collect::<Vec<_>>();
    (positives.is_empty() || positives.iter().any(|r| r.matches_source(refname)))
        && !negatives.iter().any(|r| r.matches_source(refname))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteConfig {
    pub name: String,
    pub urls: Vec<String>,
    pub push_urls: Vec<String>,
    pub fetch: Vec<Refspec>,
    pub push: Vec<Refspec>,
}

impl RemoteConfig {
    pub fn from_config(config: &Config, name: &str) -> Result<Self> {
        let values = |key: &str| {
            let mut values = Vec::new();
            for entry in config.get_all(&format!("remote.{name}.{key}")) {
                match entry.value.as_deref() {
                    Some("") if key == "url" || key == "pushurl" => values.clear(),
                    Some(value) => values.push(value.to_owned()),
                    None if entry.scope == "command" => values.clear(),
                    None => values.push("true".to_owned()),
                }
            }
            values
        };
        let parse_many = |key: &str| {
            values(key)
                .iter()
                .map(|value| match key {
                    "fetch" => Refspec::parse_fetch(value),
                    "push" => Refspec::parse_push(value),
                    _ => Refspec::parse(value),
                })
                .collect::<Result<Vec<_>>>()
        };
        Ok(Self {
            name: name.to_owned(),
            urls: values("url"),
            push_urls: values("pushurl"),
            fetch: parse_many("fetch")?,
            push: parse_many("push")?,
        })
    }
}

/// Apply the longest matching url.<base>.insteadOf / pushInsteadOf rule.
pub fn rewrite_remote_url(config: &Config, input: &str, for_push: bool) -> String {
    let mut best: Option<(usize, &str, &str)> = None;
    for entry in &config.entries {
        if !entry.section.eq_ignore_ascii_case("url") {
            continue;
        }
        let Some(base) = entry.subsection.as_deref() else {
            continue;
        };
        let key_matches = entry.key.eq_ignore_ascii_case("insteadOf")
            || (for_push && entry.key.eq_ignore_ascii_case("pushInsteadOf"));
        let Some(prefix) = entry.value.as_deref().filter(|_| key_matches) else {
            continue;
        };
        if input.starts_with(prefix) && best.is_none_or(|(length, _, _)| prefix.len() > length) {
            best = Some((prefix.len(), prefix, base));
        }
    }
    best.map(|(length, _prefix, base)| format!("{base}{}", &input[length..]))
        .unwrap_or_else(|| input.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshVariant {
    Ssh,
    Plink,
    Putty,
    TortoisePlink,
    Simple,
}

// ponytail: process-wide because -4/-6 apply to every connection of one
// fetch/push/clone; thread it through the transport calls if that changes.
static IP_FAMILY: std::sync::OnceLock<char> = std::sync::OnceLock::new();

/// Restrict SSH connections to IPv4 (`'4'`) or IPv6 (`'6'`).
pub fn set_ip_family(family: char) {
    let _ = IP_FAMILY.set(family);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshCommand {
    pub program: String,
    /// `GIT_SSH_COMMAND` and `core.sshCommand` are shell snippets; `GIT_SSH`
    /// names a program.
    pub use_shell: bool,
    /// `None` means the basename was not recognized: probe with `-G`.
    pub variant: Option<SshVariant>,
}

impl SshCommand {
    pub fn from_config(config: &Config) -> Result<Self> {
        let (program, use_shell) = match env::var("GIT_SSH_COMMAND")
            .ok()
            .or_else(|| config.value("core.sshCommand").map(str::to_owned))
        {
            Some(command) => (command, true),
            None => (env::var("GIT_SSH").unwrap_or_else(|_| "ssh".into()), false),
        };
        let variant_text = env::var("GIT_SSH_VARIANT")
            .ok()
            .or_else(|| config.value("ssh.variant").map(str::to_owned))
            .map(|value| value.to_ascii_lowercase());
        let variant = match variant_text.as_deref() {
            Some("plink") => Some(SshVariant::Plink),
            Some("putty") => Some(SshVariant::Putty),
            Some("tortoiseplink") => Some(SshVariant::TortoisePlink),
            Some("simple") => Some(SshVariant::Simple),
            Some("auto") | None => Self::variant_from_basename(&program, use_shell),
            Some(_) => Some(SshVariant::Ssh),
        };
        Ok(Self {
            program,
            use_shell,
            variant,
        })
    }

    fn variant_from_basename(program: &str, use_shell: bool) -> Option<SshVariant> {
        let first = if use_shell {
            match shell_split(program) {
                Ok(words) => words.into_iter().next().unwrap_or_default(),
                Err(_) => return Some(SshVariant::Ssh),
            }
        } else {
            program.to_owned()
        };
        let name = Path::new(&first)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "ssh" => Some(SshVariant::Ssh),
            "plink" => Some(SshVariant::Plink),
            "tortoiseplink" => Some(SshVariant::TortoisePlink),
            _ => None,
        }
    }

    fn base_command(&self) -> Command {
        let mut command = if self.use_shell {
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg(format!("{} \"$@\"", self.program))
                .arg(&self.program);
            command
        } else {
            Command::new(&self.program)
        };
        clear_local_repo_env(&mut command);
        command
    }

    /// Options before the host for `variant`, as documented for `ssh.variant`.
    fn options(
        variant: SshVariant,
        port: Option<u16>,
        ip_family: Option<char>,
        protocol_v2: bool,
    ) -> Result<Vec<String>> {
        let mut args = Vec::new();
        if variant == SshVariant::Ssh && protocol_v2 {
            args.extend(["-o".into(), "SendEnv=GIT_PROTOCOL".into()]);
        }
        if let Some(family) = ip_family {
            if variant == SshVariant::Simple {
                return Err(Error::fatal(format!(
                    "ssh variant 'simple' does not support -{family}"
                )));
            }
            args.push(format!("-{family}"));
        }
        if variant == SshVariant::TortoisePlink {
            args.push("-batch".into());
        }
        if let Some(port) = port {
            args.push(match variant {
                SshVariant::Ssh => "-p".into(),
                SshVariant::Simple => {
                    return Err(Error::fatal(
                        "ssh variant 'simple' does not support setting port",
                    ));
                }
                _ => "-P".into(),
            });
            args.push(port.to_string());
        }
        Ok(args)
    }

    /// Build the command that runs `service` on the remote end of `remote`.
    pub fn command_for(
        &self,
        remote: &RemoteUrl,
        service: &str,
        protocol_v2: bool,
    ) -> Result<Command> {
        let ip_family = IP_FAMILY.get().copied();
        let RemoteUrl::Ssh {
            user,
            host,
            port,
            path,
        } = remote
        else {
            return Err("SSH command requires an SSH remote".into());
        };
        let target = user
            .as_ref()
            .map(|u| format!("{u}@{host}"))
            .unwrap_or_else(|| host.clone());
        // Either would be read as an option by ssh or by the remote command.
        if target.starts_with('-') {
            return Err(Error::fatal(format!("strange hostname '{target}' blocked")));
        }
        if path.starts_with('-') {
            return Err(Error::fatal(format!("strange pathname '{path}' blocked")));
        }
        let variant = match self.variant {
            Some(variant) => variant,
            None => {
                let probe = self
                    .base_command()
                    .arg("-G")
                    .args(Self::options(
                        SshVariant::Ssh,
                        *port,
                        ip_family,
                        protocol_v2,
                    )?)
                    .arg(&target)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                if probe.is_ok_and(|status| status.success()) {
                    SshVariant::Ssh
                } else {
                    SshVariant::Simple
                }
            }
        };
        let mut command = self.base_command();
        command
            .args(Self::options(variant, *port, ip_family, protocol_v2)?)
            .arg(target)
            .arg(format!("{} '{}'", service, path.replace('\'', "'\\''")));
        Ok(command)
    }
}

fn shell_split(input: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            started = true;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            started = true;
        } else if ch.is_whitespace() {
            if started {
                words.push(std::mem::take(&mut current));
                started = false;
            }
        } else {
            current.push(ch);
            started = true;
        }
    }
    if quote.is_some() || escaped {
        return Err("unterminated quote in SSH command".into());
    }
    if started {
        words.push(current);
    }
    Ok(words)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    UploadPack,
    ReceivePack,
}

impl Service {
    fn executable_name(self) -> &'static str {
        match self {
            Self::UploadPack => "git-upload-pack",
            Self::ReceivePack => "git-receive-pack",
        }
    }
}

/// Environment variables that describe the local repository (Git's
/// `rev-parse --local-env-vars`). A transport must not hand them, or `-c`
/// settings, to the process serving the other repository.
pub const LOCAL_REPO_ENV: &[&str] = &[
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
];

fn clear_local_repo_env(command: &mut Command) {
    for name in LOCAL_REPO_ENV {
        command.env_remove(name);
    }
    // ori carries `-c` settings in ORI_CONFIG_CMD_* rather than GIT_CONFIG_PARAMETERS.
    for (name, _) in env::vars_os() {
        if name.to_string_lossy().starts_with("ORI_CONFIG_CMD_") {
            command.env_remove(name);
        }
    }
}

pub fn requests_protocol_v2(config: &Config) -> bool {
    config.value("protocol.version") == Some("2")
        || env::var("GIT_PROTOCOL").is_ok_and(|v| v.split(':').any(|s| s == "version=2"))
}

fn apply_protocol_config(command: &mut Command, config: &Config) {
    match config.value("protocol.version") {
        Some("2") => {
            command.env("GIT_PROTOCOL", "version=2");
        }
        Some(_) => {
            command.env_remove("GIT_PROTOCOL");
        }
        None => {}
    }
}

/// Spawn a selected remote service. The caller chooses the service executable;
/// no implicit `git` fallback is performed.
pub fn spawn_remote_service(
    url: &RemoteUrl,
    service: Service,
    service_program: &Path,
    config: &Config,
) -> Result<Child> {
    let program = service_program.as_os_str();
    let child = match url {
        RemoteUrl::Local(path) | RemoteUrl::File(path) => {
            let mut command = Command::new(program);
            clear_local_repo_env(&mut command);
            let invoked_program =
                fs::canonicalize(service_program).unwrap_or_else(|_| service_program.to_path_buf());
            let running_program = env::current_exe()
                .ok()
                .and_then(|path| fs::canonicalize(path).ok());
            if service_program
                .file_name()
                .is_some_and(|name| name == "ori" || name == "ori.exe")
                || running_program.as_ref() == Some(&invoked_program)
            {
                command.arg(match service {
                    Service::UploadPack => "upload-pack",
                    Service::ReceivePack => "receive-pack",
                });
            }
            apply_protocol_config(&mut command, config);
            command
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()?
        }
        RemoteUrl::Ssh { .. } => {
            let mut command = SshCommand::from_config(config)?.command_for(
                url,
                service.executable_name(),
                requests_protocol_v2(config),
            )?;
            apply_protocol_config(&mut command, config);
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()?
        }
        _ => return Err("this transport requires a network adapter".into()),
    };
    Ok(child)
}

/// An HTTP adapter only needs to provide a byte stream; HTTP headers, status,
/// authentication, and chunked transfer decoding belong to the adapter.
pub trait ByteStream: Read + Write {}
impl<T: Read + Write> ByteStream for T {}

pub struct SmartHttpTransport<S: ByteStream> {
    stream: S,
}
impl<S: ByteStream> SmartHttpTransport<S> {
    pub fn new(stream: S) -> Self {
        Self { stream }
    }
    pub fn exchange(&mut self, request: &[Packet]) -> Result<Vec<Packet>> {
        self.stream.write_all(&encode_packets(request)?)?;
        self.stream.flush()?;
        let mut response = Vec::new();
        self.stream.read_to_end(&mut response)?;
        decode_packets(&response)
    }
    pub fn into_inner(self) -> S {
        self.stream
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvertisedRef {
    pub name: String,
    pub oid: ObjectId,
    pub peeled: Option<ObjectId>,
    pub symref_target: Option<String>,
}

fn ref_symref(repo: &Repository, name: &str) -> Option<String> {
    match repo.read_ref_value(name).ok().flatten() {
        Some(RefValue::Symbolic(target)) => Some(target),
        _ => None,
    }
}

fn peeled_target(repo: &Repository, mut oid: ObjectId) -> Option<ObjectId> {
    let mut peeled = false;
    for _ in 0..64 {
        let object = repo.read_object(&oid).ok()?;
        if object.kind != ObjectKind::Tag {
            return peeled.then_some(oid);
        }
        oid = Tag::parse(&object.data, repo.hash).ok()?.object;
        peeled = true;
    }
    None
}

pub fn advertised_refs(repo: &Repository) -> Result<Vec<AdvertisedRef>> {
    let config = Config::read_all(Some(repo))?;
    let hidden = |name: &str| ref_is_hidden(&config, name);
    let mut refs = Vec::new();
    let head_target = ref_symref(repo, "HEAD");
    let hidden_head = hidden("HEAD") || head_target.as_deref().is_some_and(hidden);
    if !hidden_head && let Ok(oid) = repo.resolve_ref("HEAD") {
        refs.push(AdvertisedRef {
            name: "HEAD".into(),
            oid,
            peeled: peeled_target(repo, oid),
            symref_target: head_target,
        });
    }
    for (name, oid) in repo.enumerate_refs()? {
        if hidden(&name) {
            continue;
        }
        refs.push(AdvertisedRef {
            name,
            oid,
            peeled: peeled_target(repo, oid),
            symref_target: None,
        });
    }
    refs.sort_by(|a, b| match (a.name == "HEAD", b.name == "HEAD") {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.as_bytes().cmp(b.name.as_bytes()),
    });
    Ok(refs)
}

fn ref_is_hidden(config: &Config, name: &str) -> bool {
    ref_is_hidden_by(config, &["transfer.hiderefs", "uploadpack.hiderefs"], name)
}

fn ref_is_hidden_by(config: &Config, keys: &[&str], name: &str) -> bool {
    let rules = config
        .entries
        .iter()
        .filter(|entry| {
            keys.iter().any(|key| {
                entry
                    .section
                    .eq_ignore_ascii_case(key.split('.').next().unwrap_or_default())
                    && entry
                        .key
                        .eq_ignore_ascii_case(key.split('.').nth(1).unwrap_or_default())
            })
        })
        .filter_map(|entry| entry.value.as_deref())
        .collect::<Vec<_>>();
    let mut winning_rule = None;
    for (order, rule) in rules.iter().enumerate() {
        let (hidden, prefix) = rule
            .strip_prefix('!')
            .map_or((true, *rule), |prefix| (false, prefix));
        if prefix.is_empty() || !name.starts_with(prefix) {
            continue;
        }
        let specificity = prefix.len();
        if winning_rule.is_none_or(|(best, best_order, _)| {
            specificity > best || (specificity == best && order > best_order)
        }) {
            winning_rule = Some((specificity, order, hidden));
        }
    }
    winning_rule.is_some_and(|(_, _, hidden)| hidden)
}

pub fn advertise_upload_pack(repo: &Repository, protocol_v2: bool) -> Result<Vec<u8>> {
    if protocol_v2 {
        return encode_v2_capabilities(repo);
    }
    let refs = advertised_refs(repo)?;
    let symref = refs
        .iter()
        .find(|r| r.name == "HEAD")
        .and_then(|r| r.symref_target.as_ref())
        .map(|target| format!(" symref=HEAD:{target}"))
        .unwrap_or_default();
    let caps = format!(
        "side-band-64k ofs-delta shallow no-progress include-tag object-format={}{} agent=ori/0.1",
        hash_name(repo.hash),
        symref
    );
    let mut packets = Vec::new();
    if refs.is_empty() {
        packets.push(Packet::Data(
            format!(
                "{} capabilities^{{}}\0{}\n",
                "0".repeat(repo.hash.size() * 2),
                caps
            )
            .into_bytes(),
        ));
    } else {
        for (i, reference) in refs.iter().enumerate() {
            let mut line = format!("{} {}", reference.oid, reference.name).into_bytes();
            if i == 0 {
                line.push(0);
                line.extend_from_slice(caps.as_bytes());
            }
            line.push(b'\n');
            packets.push(Packet::Data(line));
            if let Some(peeled) = reference.peeled {
                packets.push(Packet::Data(
                    format!("{peeled} {}^{{}}\n", reference.name).into_bytes(),
                ));
            }
        }
        let mut shallow = repo.shallow_commits().iter().copied().collect::<Vec<_>>();
        shallow.sort();
        for oid in shallow {
            packets.push(Packet::Data(format!("shallow {oid}\n").into_bytes()));
        }
    }
    packets.push(Packet::Flush);
    encode_packets(&packets)
}

pub fn advertise_upload_pack_v1(repo: &Repository) -> Result<Vec<u8>> {
    let mut packets = vec![Packet::Data(b"version 1\n".to_vec())];
    packets.extend(decode_packets(&advertise_upload_pack(repo, false)?)?);
    encode_packets(&packets)
}

fn hash_name(hash: HashKind) -> &'static str {
    match hash {
        HashKind::Sha1 => "sha1",
        HashKind::Sha256 => "sha256",
    }
}

fn validate_advertised_hash(capabilities: &[String], hash: HashKind) -> Result<()> {
    let advertised = capabilities
        .iter()
        .find_map(|cap| cap.strip_prefix("object-format="));
    match advertised {
        Some(name) if name == hash_name(hash) => Ok(()),
        Some(_) => Err("remote object format does not match local repository".into()),
        None if hash == HashKind::Sha1 => Ok(()),
        None => Err("remote did not advertise the required object format".into()),
    }
}

fn encode_v2_capabilities(repo: &Repository) -> Result<Vec<u8>> {
    let mut packets = vec![
        Packet::Data(b"version 2\n".to_vec()),
        Packet::Data(b"agent=ori/0.1\n".to_vec()),
        Packet::Data(format!("object-format={}\n", hash_name(repo.hash)).into_bytes()),
        Packet::Data(b"ls-refs\n".to_vec()),
        Packet::Data(b"fetch=shallow wait-for-done include-tag no-progress ofs-delta\n".to_vec()),
        Packet::Data(b"object-info\n".to_vec()),
    ];
    if Config::read_all(Some(repo))?
        .value("uploadpack.advertiseBundleURIs")
        .is_some_and(is_true)
    {
        packets.push(Packet::Data(b"bundle-uri\n".to_vec()));
    }
    packets.push(Packet::Flush);
    encode_packets(&packets)
}

pub fn parse_ref_advertisement(
    bytes: &[u8],
    hash: HashKind,
) -> Result<(Vec<AdvertisedRef>, Vec<String>)> {
    let packets = decode_packets(bytes)?;
    let mut refs = Vec::new();
    let mut caps = Vec::new();
    for packet in packets {
        let Packet::Data(mut data) = packet else {
            continue;
        };
        if data.ends_with(b"\n") {
            data.pop();
        }
        if let Some(nul) = data.iter().position(|b| *b == 0) {
            caps = String::from_utf8_lossy(&data[nul + 1..])
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            data.truncate(nul);
        }
        if data.starts_with(b"version ")
            || data.starts_with(b"# service=")
            || data.starts_with(b"shallow ")
        {
            continue;
        }
        let Some(space) = data.iter().position(|b| *b == b' ') else {
            continue;
        };
        let oid_text =
            std::str::from_utf8(&data[..space]).map_err(|_| "invalid ref advertisement")?;
        if oid_text.bytes().all(|b| b == b'0') {
            continue;
        }
        let oid = ObjectId::from_hex(hash, oid_text)?;
        let fields = std::str::from_utf8(&data[space + 1..])
            .map_err(|_| "invalid ref name")?
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        let Some(name) = fields.first() else {
            continue;
        };
        if let Some(base) = name.strip_suffix("^{}") {
            if let Some(reference) = refs
                .iter_mut()
                .find(|r: &&mut AdvertisedRef| r.name == base)
            {
                reference.peeled = Some(oid);
            }
            continue;
        }
        let symref_target = fields
            .iter()
            .find_map(|field| field.strip_prefix("symref-target:"))
            .map(str::to_owned);
        let peeled = fields
            .iter()
            .find_map(|field| field.strip_prefix("peeled:"))
            .and_then(|value| ObjectId::from_hex(hash, value).ok());
        refs.push(AdvertisedRef {
            name: (*name).to_owned(),
            oid,
            peeled,
            symref_target,
        });
    }
    for capability in &caps {
        if let Some((name, target)) = capability
            .strip_prefix("symref=")
            .and_then(|value| value.split_once(':'))
            && let Some(reference) = refs.iter_mut().find(|reference| reference.name == name)
        {
            reference.symref_target = Some(target.to_owned());
        }
    }
    Ok((refs, caps))
}

/// The `shallow <oid>` lines a shallow server appends to its v0 advertisement.
fn advertised_shallow(bytes: &[u8], hash: HashKind) -> Result<Vec<ObjectId>> {
    decode_packets(bytes)?
        .into_iter()
        .filter_map(|packet| match packet {
            Packet::Data(data) => data
                .strip_prefix(b"shallow ")
                .map(|oid| String::from_utf8_lossy(oid).trim_end().to_owned()),
            _ => None,
        })
        .map(|oid| ObjectId::from_hex(hash, &oid))
        .collect()
}

fn parse_oid_text(text: &str, hash: HashKind) -> Result<ObjectId> {
    ObjectId::from_hex(hash, text)
}

fn upload_pack_reachable_objects(
    repo: &Repository,
    advertised: &HashSet<ObjectId>,
) -> Result<HashSet<ObjectId>> {
    let starts = advertised.iter().copied().collect::<Vec<_>>();
    Ok(collect_reachable_objects(repo, &starts, &HashSet::new())?
        .into_keys()
        .collect())
}

fn upload_pack_allows_want(
    repo: &Repository,
    want: ObjectId,
    advertised: &HashSet<ObjectId>,
    config: &Config,
    reachable_objects: &HashSet<ObjectId>,
) -> bool {
    if advertised.contains(&want) || repo.hash != HashKind::Sha1 {
        return advertised.contains(&want);
    }
    config
        .value("uploadpack.allowAnySHA1InWant")
        .is_some_and(is_true)
        && repo.read_object(&want).is_ok()
        || config
            .value("uploadpack.allowReachableSHA1InWant")
            .is_some_and(is_true)
            && reachable_objects.contains(&want)
}

fn object_references(
    repo: &Repository,
    oid: &ObjectId,
    object: &GitObject,
    shallow: &HashSet<ObjectId>,
) -> Result<Vec<ObjectId>> {
    match object.kind {
        ObjectKind::Blob => Ok(Vec::new()),
        ObjectKind::Commit => {
            let commit = Commit::parse(&object.data, repo.hash)?;
            let mut refs = vec![commit.tree];
            if !shallow.contains(oid) {
                refs.extend(commit.parents);
            }
            Ok(refs)
        }
        ObjectKind::Tree => Ok(Tree::parse(&object.data, repo.hash)?
            .entries
            .into_iter()
            .filter(|entry| entry.mode & 0o170000 != 0o160000)
            .map(|entry| entry.oid)
            .collect()),
        ObjectKind::Tag => Ok(vec![Tag::parse(&object.data, repo.hash)?.object]),
    }
}

fn collect_reachable_objects(
    repo: &Repository,
    starts: &[ObjectId],
    stop_commits: &HashSet<ObjectId>,
) -> Result<BTreeMap<ObjectId, GitObject>> {
    let shallow = repo.shallow_commits();
    let mut pending = starts.to_vec();
    let mut objects = BTreeMap::new();
    while let Some(oid) = pending.pop() {
        if objects.contains_key(&oid) {
            continue;
        }
        let object = repo.read_object(&oid)?;
        if object.kind == ObjectKind::Commit && stop_commits.contains(&oid) {
            continue;
        }
        pending.extend(object_references(repo, &oid, &object, &shallow)?);
        objects.insert(oid, object);
    }
    Ok(objects)
}

fn collect_reachable_limited(
    repo: &Repository,
    starts: &[ObjectId],
    stop_commits: &HashSet<ObjectId>,
    max_commit_depth: Option<usize>,
    shallow_since: Option<i64>,
    excluded_commits: &HashSet<ObjectId>,
) -> Result<(BTreeMap<ObjectId, GitObject>, Vec<ObjectId>)> {
    let mut pending = starts
        .iter()
        .map(|oid| (*oid, Some(1_usize)))
        .collect::<Vec<_>>();
    let mut objects = BTreeMap::new();
    let mut visited_depth = HashMap::<ObjectId, usize>::new();
    let mut shallow = BTreeSet::new();
    let server_shallow = repo.shallow_commits();
    while let Some((oid, depth)) = pending.pop() {
        let object = repo.read_object(&oid)?;
        if object.kind == ObjectKind::Commit {
            if stop_commits.contains(&oid) || excluded_commits.contains(&oid) {
                continue;
            }
            let depth = depth.unwrap_or(1);
            if visited_depth.get(&oid).is_some_and(|seen| *seen <= depth) {
                continue;
            }
            visited_depth.insert(oid, depth);
            // Reached again by a shorter path: decide its boundary afresh.
            shallow.remove(&oid);
            let commit = Commit::parse(&object.data, repo.hash)?;
            if shallow_since.is_some_and(|since| commit.committer.date.timestamp < since) {
                continue;
            }
            pending.push((commit.tree, None));
            let mut stopped = false;
            let parents = if server_shallow.contains(&oid) {
                Vec::new()
            } else {
                commit.parents
            };
            for parent in parents {
                let excluded = excluded_commits.contains(&parent);
                let before_since = if let Some(since) = shallow_since {
                    repo.read_object(&parent).is_ok_and(|parent| {
                        parent.kind == ObjectKind::Commit
                            && Commit::parse(&parent.data, repo.hash)
                                .is_ok_and(|commit| commit.committer.date.timestamp < since)
                    })
                } else {
                    false
                };
                if excluded || before_since || max_commit_depth.is_some_and(|limit| depth >= limit)
                {
                    stopped = true;
                } else {
                    pending.push((parent, Some(depth + 1)));
                }
            }
            if stopped || max_commit_depth.is_some_and(|limit| depth >= limit) {
                shallow.insert(oid);
            }
            objects.insert(oid, object);
        } else {
            if objects.contains_key(&oid) {
                continue;
            }
            let refs = object_references(repo, &oid, &object, &server_shallow)?;
            pending.extend(refs.into_iter().map(|reference| (reference, depth)));
            objects.insert(oid, object);
        }
    }
    Ok((objects, shallow.into_iter().collect()))
}

fn common_commits(repo: &Repository, haves: &[ObjectId]) -> Result<HashSet<ObjectId>> {
    let mut common = HashSet::new();
    for oid in haves {
        if let Ok(object) = repo.read_object(oid)
            && object.kind == ObjectKind::Commit
        {
            common.insert(*oid);
        }
    }
    Ok(common)
}

fn create_pack(
    repo: &Repository,
    wants: &[ObjectId],
    haves: &[ObjectId],
    include_tags: bool,
) -> Result<Vec<u8>> {
    create_pack_limited(
        repo,
        wants,
        haves,
        include_tags,
        None,
        None,
        &HashSet::new(),
    )
    .map(|(pack, _)| pack)
}

fn create_pack_limited(
    repo: &Repository,
    wants: &[ObjectId],
    haves: &[ObjectId],
    include_tags: bool,
    max_commit_depth: Option<usize>,
    shallow_since: Option<i64>,
    excluded_commits: &HashSet<ObjectId>,
) -> Result<(Vec<u8>, Vec<ObjectId>)> {
    let common = common_commits(repo, haves)?;
    let (mut objects, shallow) = collect_reachable_limited(
        repo,
        wants,
        &common,
        max_commit_depth,
        shallow_since,
        excluded_commits,
    )?;
    if include_tags {
        for reference in advertised_refs(repo)?
            .into_iter()
            .filter(|r| r.name.starts_with("refs/tags/"))
        {
            if let Some(target) = peeled_target(repo, reference.oid)
                && objects.contains_key(&target)
            {
                let mut oid = reference.oid;
                loop {
                    let object = repo.read_object(&oid)?;
                    if object.kind != ObjectKind::Tag {
                        break;
                    }
                    let tag = Tag::parse(&object.data, repo.hash)?;
                    objects.insert(oid, object);
                    oid = tag.object;
                }
            }
        }
    }
    let inputs = objects
        .into_values()
        .map(|object| PackInputObject::new(object.kind, object.data))
        .collect::<Vec<_>>();
    Ok((
        PackWriter::new(repo.hash, PackWriteOptions::default())
            .write(&inputs)?
            .bytes,
        shallow,
    ))
}

fn has_commit_since(repo: &Repository, starts: &[ObjectId], since: i64) -> Result<bool> {
    let mut pending = starts.to_vec();
    let mut visited = HashSet::new();
    while let Some(oid) = pending.pop() {
        if !visited.insert(oid) {
            continue;
        }
        let object = repo.read_object(&oid)?;
        if object.kind == ObjectKind::Tag {
            pending.push(Tag::parse(&object.data, repo.hash)?.object);
        } else if object.kind == ObjectKind::Commit {
            let commit = Commit::parse(&object.data, repo.hash)?;
            if commit.committer.date.timestamp >= since {
                return Ok(true);
            }
            pending.extend(commit.parents);
        }
    }
    Ok(false)
}

fn upload_pack_error(line: &[u8]) -> Error {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    let message = text.strip_prefix("ERR ").unwrap_or(text);
    if message == "no commits selected for shallow requests" {
        Error::Exit(
            128,
            "fatal: no commits selected for shallow requests\nfatal: the remote end hung up unexpectedly".into(),
        )
    } else {
        Error::fatal(message)
    }
}

fn negotiation_haves(repo: &Repository, options: &FetchPackOptions) -> Result<Vec<ObjectId>> {
    let mut tips = if options.restrict_negotiation
        || options.negotiation_algorithm.as_deref() == Some("noop")
    {
        Vec::new()
    } else {
        let config = Config::read_all(Some(repo))?;
        repo.enumerate_refs()?
            .into_iter()
            .filter(|(name, _)| {
                !ref_is_hidden_by(&config, &["fetch.hiderefs", "transfer.hiderefs"], name)
            })
            .map(|(_, oid)| oid)
            .collect()
    };
    if options.restrict_negotiation {
        tips.extend(options.negotiation_tips.iter().copied());
    }
    tips.extend(options.negotiation_include.iter().copied());
    let mut haves = reachable_commit_ids(repo, &tips)?
        .into_iter()
        .collect::<Vec<_>>();
    haves.sort_unstable();
    Ok(haves)
}

fn reachable_commit_ids(repo: &Repository, starts: &[ObjectId]) -> Result<HashSet<ObjectId>> {
    let mut ids = HashSet::new();
    let mut pending = starts.to_vec();
    while let Some(oid) = pending.pop() {
        let Ok(object) = repo.read_object(&oid) else {
            continue;
        };
        if object.kind == ObjectKind::Tag {
            pending.push(Tag::parse(&object.data, repo.hash)?.object);
            continue;
        }
        if object.kind != ObjectKind::Commit || !ids.insert(oid) {
            continue;
        }
        pending.extend(Commit::parse(&object.data, repo.hash)?.parents);
    }
    Ok(ids)
}

fn resolve_shallow_excludes(repo: &Repository, names: &[String]) -> Result<HashSet<ObjectId>> {
    let mut starts = Vec::new();
    for name in names {
        let oid = repo
            .resolve_ref(name)
            .or_else(|_| repo.resolve_ref(&format!("refs/heads/{name}")))
            .or_else(|_| repo.resolve_ref(&format!("refs/tags/{name}")))
            .map_err(|_| format!("no such ref '{name}'"))?;
        starts.push(oid);
    }
    reachable_commit_ids(repo, &starts)
}

#[derive(Clone, Debug, Default)]
pub struct UploadPackOptions {
    pub protocol_v2: bool,
    pub no_progress: bool,
}

/// Handle one v0/v1 upload-pack request body and return its response body.
pub fn serve_upload_pack(repo: &Repository, request: &[u8]) -> Result<Vec<u8>> {
    let (packets, consumed) = decode_packet_prefix(request)?;
    let mut wants = Vec::new();
    let mut haves = Vec::new();
    let mut capabilities = Vec::new();
    let mut filter_requested = false;
    let mut depth = None;
    let mut deepen_since = None;
    let mut shallow_excludes = Vec::new();
    let mut client_shallow = BTreeSet::new();
    for packet in packets {
        let Packet::Data(data) = packet else { continue };
        let (command, caps) = if let Some(nul) = data.iter().position(|b| *b == 0) {
            capabilities = String::from_utf8_lossy(&data[nul + 1..])
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            (&data[..nul], true)
        } else {
            (data.as_slice(), false)
        };
        let text = String::from_utf8_lossy(command);
        let text = text.trim_end_matches('\n');
        if let Some(value) = text.strip_prefix("want ") {
            let mut fields = value.split_whitespace();
            let oid = parse_oid_text(fields.next().ok_or("missing want object")?, repo.hash)?;
            if !caps {
                capabilities.extend(fields.map(str::to_owned));
            }
            wants.push(oid);
        } else if let Some(value) = text.strip_prefix("have ") {
            haves.push(parse_oid_text(value, repo.hash)?);
        } else if text.starts_with("filter ") {
            filter_requested = true;
        } else if let Some(value) = text.strip_prefix("deepen ") {
            let parsed = value.parse::<usize>().map_err(|_| "invalid deepen depth")?;
            if parsed > 0 {
                depth = Some(parsed);
            }
        } else if let Some(value) = text.strip_prefix("deepen-since ") {
            deepen_since = Some(
                value
                    .parse::<i64>()
                    .map_err(|_| "invalid deepen-since date")?,
            );
        } else if let Some(reference) = text.strip_prefix("deepen-not ") {
            shallow_excludes.push(reference.to_owned());
        } else if text.starts_with("deepen-") {
            return encode_packets(&[Packet::Data(
                b"ERR only depth-based shallow fetches are supported\n".to_vec(),
            )]);
        } else if let Some(oid) = text.strip_prefix("shallow ") {
            client_shallow.insert(parse_oid_text(oid, repo.hash)?);
        } else if text.starts_with("done") { /* complete negotiation */
        } else if caps && !command.starts_with(b"want ") {
            return Err("invalid capability request".into());
        }
    }
    if wants.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(unknown) = capabilities.iter().find(|cap| {
        !matches!(
            cap.as_str(),
            "side-band-64k" | "ofs-delta" | "shallow" | "no-progress" | "include-tag"
        ) && !cap.starts_with("object-format=")
            && !cap.starts_with("agent=")
    }) {
        return encode_packets(&[Packet::Data(
            format!("ERR unsupported capability '{unknown}'\n").into_bytes(),
        )]);
    }
    if filter_requested {
        return encode_packets(&[Packet::Data(
            b"ERR filter requests are not supported by this server\n".to_vec(),
        )]);
    }
    let advertised: HashSet<ObjectId> = advertised_refs(repo)?.into_iter().map(|r| r.oid).collect();
    let config = Config::read_all(Some(repo))?;
    let reachable_objects = if config
        .value("uploadpack.allowReachableSHA1InWant")
        .is_some_and(is_true)
    {
        upload_pack_reachable_objects(repo, &advertised)?
    } else {
        HashSet::new()
    };
    for want in &wants {
        if !upload_pack_allows_want(repo, *want, &advertised, &config, &reachable_objects) {
            return encode_packets(&[Packet::Data(
                format!("ERR want {want} not valid\n").into_bytes(),
            )]);
        }
    }
    // Keep negotiation bounded to server-side common commits. We deliberately
    // send a complete response in one round, which is a valid simple strategy.
    if capabilities.iter().any(|c| c == "side-band-64k")
        && capabilities.iter().any(|c| c == "side-band")
    {
        return encode_packets(&[Packet::Data(
            b"ERR cannot use both side-band and side-band-64k\n".to_vec(),
        )]);
    }
    let server_reachable =
        reachable_commit_ids(repo, &advertised.iter().copied().collect::<Vec<_>>())?;
    let valid_haves = if depth.is_some() || deepen_since.is_some() || !shallow_excludes.is_empty() {
        Vec::new()
    } else {
        haves
            .into_iter()
            .filter(|oid| server_reachable.contains(oid))
            .collect::<Vec<_>>()
    };
    let include_tags = capabilities.iter().any(|c| c == "include-tag");
    if let Some(since) = deepen_since
        && !has_commit_since(repo, &wants, since)?
    {
        return encode_packets(&[Packet::Data(
            b"ERR no commits selected for shallow requests\n".to_vec(),
        )]);
    }
    let excluded = resolve_shallow_excludes(repo, &shallow_excludes)?;
    let (pack, shallow) = create_pack_limited(
        repo,
        &wants,
        &valid_haves,
        include_tags,
        depth,
        deepen_since,
        &excluded,
    )?;
    let new_shallow = shallow.iter().copied().collect::<BTreeSet<_>>();
    let mut output = Vec::new();
    for oid in client_shallow.difference(&new_shallow) {
        output.extend_from_slice(&encode_packet(&Packet::Data(
            format!("unshallow {oid}\n").into_bytes(),
        ))?);
    }
    for oid in &shallow {
        output.extend_from_slice(&encode_packet(&Packet::Data(
            format!("shallow {oid}\n").into_bytes(),
        ))?);
    }
    if !shallow.is_empty() || client_shallow.iter().any(|oid| !new_shallow.contains(oid)) {
        output.extend_from_slice(b"0000");
    }
    if !capabilities
        .iter()
        .any(|c| c == "side-band-64k" || c == "side-band")
    {
        output.extend_from_slice(b"0008NAK\n");
        output.extend_from_slice(&pack);
        return Ok(output);
    }
    output.extend_from_slice(b"0008NAK\n");
    let mode = if capabilities.iter().any(|c| c == "side-band") {
        SidebandMode::SideBand
    } else {
        SidebandMode::SideBand64k
    };
    let cap = match mode {
        SidebandMode::SideBand => 999,
        SidebandMode::SideBand64k => MAX_PKT_PAYLOAD - 1,
    };
    for chunk in pack.chunks(cap) {
        output.extend_from_slice(&encode_sideband(1, chunk, mode)?);
    }
    output.extend_from_slice(b"0000");
    let _ = consumed;
    Ok(output)
}

/// Handle v2's stateless command requests (ls-refs, fetch, object-info).
pub fn serve_upload_pack_v2(repo: &Repository, request: &[u8]) -> Result<Vec<u8>> {
    let packets = decode_packets(request)?;
    let mut command = String::new();
    let mut args = Vec::new();
    let mut request_capabilities = Vec::new();
    let mut after_delim = false;
    for packet in packets {
        match packet {
            Packet::Delim => after_delim = true,
            Packet::Data(data) => {
                let line = String::from_utf8_lossy(&data)
                    .trim_end_matches('\n')
                    .to_owned();
                if after_delim {
                    args.push(line);
                } else if let Some(name) = line.strip_prefix("command=") {
                    command = name.to_owned();
                } else {
                    request_capabilities.push(line);
                }
            }
            Packet::Flush | Packet::ResponseEnd => {}
        }
    }
    match command.as_str() {
        "ls-refs" => serve_ls_refs(repo, &args),
        "object-info" => serve_object_info(repo, &args),
        "bundle-uri" => serve_bundle_uri(repo),
        "fetch" => {
            args.extend(request_capabilities);
            serve_v2_fetch(repo, &args)
        }
        _ => encode_packets(&[Packet::Data(
            format!("ERR unsupported command '{command}'\n").into_bytes(),
        )]),
    }
}

fn serve_bundle_uri(repo: &Repository) -> Result<Vec<u8>> {
    let config = Config::read_all(Some(repo))?;
    let mut packets = vec![
        Packet::Data(
            format!(
                "bundle.version={}\n",
                config.value("bundle.version").unwrap_or("1")
            )
            .into_bytes(),
        ),
        Packet::Data(
            format!(
                "bundle.mode={}\n",
                config.value("bundle.mode").unwrap_or("all")
            )
            .into_bytes(),
        ),
    ];
    if let Some(heuristic) = config.value("bundle.heuristic") {
        packets.push(Packet::Data(
            format!("bundle.heuristic={heuristic}\n").into_bytes(),
        ));
    }
    for entry in &config.entries {
        if !entry.section.eq_ignore_ascii_case("bundle") {
            continue;
        }
        let Some(id) = entry.subsection.as_deref() else {
            continue;
        };
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            continue;
        }
        let key = entry.key.to_ascii_lowercase();
        let wire_key = match key.as_str() {
            "uri" => "uri",
            "creationtoken" => "creationToken",
            "filter" => "filter",
            "location" => "location",
            _ => continue,
        };
        let Some(value) = entry.value.as_deref() else {
            continue;
        };
        if key == "uri" && value.is_empty() {
            continue;
        }
        packets.push(Packet::Data(
            format!("bundle.{id}.{wire_key}={value}\n").into_bytes(),
        ));
    }
    packets.push(Packet::Flush);
    encode_packets(&packets)
}

fn serve_ls_refs(repo: &Repository, args: &[String]) -> Result<Vec<u8>> {
    let symrefs = args.iter().any(|a| a == "symrefs");
    let peel = args.iter().any(|a| a == "peel");
    let prefixes = args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            (a == "ref-prefix")
                .then(|| args.get(i + 1).cloned())
                .flatten()
        })
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    for reference in advertised_refs(repo)? {
        if !prefixes.is_empty()
            && !prefixes
                .iter()
                .any(|prefix| reference.name.starts_with(prefix))
        {
            continue;
        }
        let mut line = format!("{} {}", reference.oid, reference.name);
        if symrefs && let Some(target) = reference.symref_target {
            line.push_str(&format!(" symref-target:{target}"));
        }
        if peel && let Some(peeled) = reference.peeled {
            line.push_str(&format!(" peeled:{peeled}"));
        }
        line.push('\n');
        out.extend_from_slice(&encode_packet(&Packet::Data(line.into_bytes()))?);
    }
    out.extend_from_slice(b"0000");
    Ok(out)
}

fn serve_object_info(repo: &Repository, args: &[String]) -> Result<Vec<u8>> {
    let mut attrs = Vec::new();
    let mut oids = Vec::new();
    for arg in args {
        match arg.as_str() {
            "size" | "type" => attrs.push(arg.as_str()),
            _ if arg.starts_with("oid ") => oids.push(parse_oid_text(&arg[4..], repo.hash)?),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for attr in &attrs {
        out.extend_from_slice(&encode_packet(&Packet::Data(
            format!("{attr}\n").into_bytes(),
        ))?);
    }
    for oid in oids {
        let line = match repo.read_object(&oid) {
            Ok(object) => {
                let mut fields = vec![oid.to_string()];
                for attr in &attrs {
                    fields.push(match *attr {
                        "size" => object.data.len().to_string(),
                        "type" => object.kind.as_str().to_owned(),
                        _ => String::new(),
                    });
                }
                fields.join(" ") + "\n"
            }
            Err(_) => format!("{oid} \n"),
        };
        out.extend_from_slice(&encode_packet(&Packet::Data(line.into_bytes()))?);
    }
    out.extend_from_slice(b"0000");
    Ok(out)
}

fn serve_v2_fetch(repo: &Repository, args: &[String]) -> Result<Vec<u8>> {
    let mut wants = Vec::new();
    let mut haves = Vec::new();
    let mut done = false;
    let mut wait_for_done = false;
    let mut include_tags = false;
    let mut no_progress = false;
    let mut depth = None;
    let mut deepen_since = None;
    let mut shallow_excludes = Vec::new();
    let mut client_shallow = BTreeSet::new();
    let mut unsupported_filter = None;
    let mut unsupported_deepen = None;
    for arg in args {
        if let Some(oid) = arg.strip_prefix("want ") {
            wants.push(parse_oid_text(oid, repo.hash)?);
        } else if let Some(oid) = arg.strip_prefix("have ") {
            haves.push(parse_oid_text(oid, repo.hash)?);
        } else if arg == "done" {
            done = true;
        } else if arg == "wait-for-done" {
            wait_for_done = true;
        } else if arg == "include-tag" {
            include_tags = true;
        } else if arg == "no-progress" {
            no_progress = true;
        } else if arg == "sideband-all" {
            // Pack data is always sideband-framed in protocol v2.
        } else if let Some(value) = arg.strip_prefix("deepen ") {
            let parsed = value.parse::<usize>().map_err(|_| "invalid deepen depth")?;
            if parsed > 0 {
                depth = Some(parsed);
            }
        } else if let Some(value) = arg.strip_prefix("deepen-since ") {
            deepen_since = Some(
                value
                    .parse::<i64>()
                    .map_err(|_| "invalid deepen-since date")?,
            );
        } else if let Some(oid) = arg.strip_prefix("shallow ") {
            client_shallow.insert(parse_oid_text(oid, repo.hash)?);
        } else if let Some(reference) = arg.strip_prefix("deepen-not ") {
            shallow_excludes.push(reference.to_owned());
        } else if let Some(filter) = arg.strip_prefix("filter ") {
            unsupported_filter = Some(filter.to_owned());
        } else if arg.starts_with("deepen-") {
            unsupported_deepen = Some(arg.clone());
        }
    }
    if let Some(mode) = unsupported_deepen {
        return encode_packets(&[Packet::Data(
            format!("ERR shallow mode '{mode}' is not supported by this server\n").into_bytes(),
        )]);
    }
    if let Some(filter) = unsupported_filter {
        return encode_packets(&[Packet::Data(
            format!("ERR filter '{filter}' is not supported by this server\n").into_bytes(),
        )]);
    }
    if wants.is_empty() {
        if wait_for_done && done {
            let advertised = advertised_refs(repo)?
                .into_iter()
                .map(|reference| reference.oid)
                .collect::<Vec<_>>();
            let reachable = reachable_commit_ids(repo, &advertised)?;
            let mut response = vec![Packet::Data(b"acknowledgments\n".to_vec())];
            for oid in haves.into_iter().filter(|oid| reachable.contains(oid)) {
                response.push(Packet::Data(format!("ACK {oid}\n").into_bytes()));
            }
            response.push(Packet::Flush);
            return encode_packets(&response);
        }
        return encode_packets(&[Packet::Flush]);
    }
    let advertised = advertised_refs(repo)?
        .into_iter()
        .map(|r| r.oid)
        .collect::<HashSet<_>>();
    let config = Config::read_all(Some(repo))?;
    let reachable_objects = if config
        .value("uploadpack.allowReachableSHA1InWant")
        .is_some_and(is_true)
    {
        upload_pack_reachable_objects(repo, &advertised)?
    } else {
        HashSet::new()
    };
    if wants
        .iter()
        .any(|want| !upload_pack_allows_want(repo, *want, &advertised, &config, &reachable_objects))
    {
        return encode_packets(&[Packet::Data(b"ERR want is not valid\n".to_vec())]);
    }
    let advertised = advertised.into_iter().collect::<Vec<_>>();
    let reachable = reachable_commit_ids(repo, &advertised)?;
    let valid_haves = if depth.is_some() || deepen_since.is_some() || !shallow_excludes.is_empty() {
        Vec::new()
    } else {
        haves
            .into_iter()
            .filter(|oid| reachable.contains(oid))
            .collect::<Vec<_>>()
    };
    if let Some(since) = deepen_since
        && !has_commit_since(repo, &wants, since)?
    {
        return encode_packets(&[Packet::Data(
            b"ERR no commits selected for shallow requests\n".to_vec(),
        )]);
    }
    let excluded = resolve_shallow_excludes(repo, &shallow_excludes)?;
    let (pack, shallow) = create_pack_limited(
        repo,
        &wants,
        &valid_haves,
        include_tags,
        depth,
        deepen_since,
        &excluded,
    )?;
    let new_shallow = shallow.iter().copied().collect::<BTreeSet<_>>();
    let mut out = Vec::new();
    if depth.is_some() || deepen_since.is_some() || !shallow_excludes.is_empty() {
        out.extend_from_slice(&encode_packet(&Packet::Data(b"shallow-info\n".to_vec()))?);
        for oid in client_shallow.difference(&new_shallow) {
            out.extend_from_slice(&encode_packet(&Packet::Data(
                format!("unshallow {oid}\n").into_bytes(),
            ))?);
        }
        for oid in shallow {
            out.extend_from_slice(&encode_packet(&Packet::Data(
                format!("shallow {oid}\n").into_bytes(),
            ))?);
        }
        out.extend_from_slice(b"0001");
    }
    out.extend_from_slice(&encode_packet(&Packet::Data(b"packfile\n".to_vec()))?);
    let cap = MAX_PKT_PAYLOAD - 1;
    for chunk in pack.chunks(cap) {
        out.extend_from_slice(&encode_sideband(1, chunk, SidebandMode::SideBand64k)?);
    }
    out.extend_from_slice(b"0000");
    let _ = (done, no_progress);
    Ok(out)
}

#[derive(Clone, Debug, Default)]
pub struct ReceivePackOptions {
    pub deny_current_branch: Option<String>,
}

pub fn advertise_receive_pack(repo: &Repository) -> Result<Vec<u8>> {
    let refs = advertised_refs(repo)?;
    let caps = format!(
        "report-status report-status-v2 delete-refs ofs-delta thin-pack atomic push-options object-format={} agent=ori/0.1",
        hash_name(repo.hash)
    );
    let mut packets = Vec::new();
    if refs.is_empty() {
        packets.push(Packet::Data(
            format!(
                "{} capabilities^{{}}\0{}\n",
                "0".repeat(repo.hash.size() * 2),
                caps
            )
            .into_bytes(),
        ));
    } else {
        for (i, reference) in refs.iter().enumerate() {
            let mut data = format!("{} {}", reference.oid, reference.name).into_bytes();
            if i == 0 {
                data.push(0);
                data.extend_from_slice(caps.as_bytes());
            }
            data.push(b'\n');
            packets.push(Packet::Data(data));
        }
    }
    packets.push(Packet::Flush);
    encode_packets(&packets)
}

#[derive(Clone, Debug)]
struct PushCommand {
    old: ObjectId,
    new: ObjectId,
    name: String,
}

/// Handle a receive-pack request. Incoming pack objects are validated and
/// installed as loose objects; ref transactions use ori's lockfile writer.
pub fn serve_receive_pack(
    repo: &Repository,
    request: &[u8],
    options: &ReceivePackOptions,
) -> Result<Vec<u8>> {
    let (packets, consumed) = decode_block_until_flush(request)?;
    let mut commands = Vec::new();
    let mut capabilities = Vec::new();
    let mut push_options = Vec::new();
    let mut found_flush = false;
    for (index, packet) in packets.iter().enumerate() {
        match packet {
            Packet::Flush => {
                found_flush = true;
                let _ = index;
                break;
            }
            Packet::Data(data) => {
                let (command, capbytes) = if let Some(nul) = data.iter().position(|b| *b == 0) {
                    (&data[..nul], Some(&data[nul + 1..]))
                } else {
                    (data.as_slice(), None)
                };
                if let Some(caps) = capbytes {
                    capabilities = String::from_utf8_lossy(caps)
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect();
                }
                let text = std::str::from_utf8(command)
                    .map_err(|_| "invalid receive-pack command")?
                    .trim_end();
                if text.is_empty() {
                    continue;
                }
                let fields = text.split_whitespace().collect::<Vec<_>>();
                if fields.len() != 3 {
                    return Err("malformed receive-pack command".into());
                }
                commands.push(PushCommand {
                    old: parse_oid_text(fields[0], repo.hash)?,
                    new: parse_oid_text(fields[1], repo.hash)?,
                    name: fields[2].to_owned(),
                });
            }
            _ => return Err("unexpected packet in receive-pack command list".into()),
        }
    }
    if !found_flush || commands.is_empty() {
        return Err("receive-pack request contains no commands".into());
    }
    let mut raw_pack = &request[consumed..];
    if capabilities.iter().any(|c| c == "push-options") {
        let (opts, used) = decode_block_until_flush(raw_pack)?;
        push_options = opts
            .into_iter()
            .filter_map(|p| {
                if let Packet::Data(d) = p {
                    Some(String::from_utf8_lossy(&d).trim_end().to_owned())
                } else {
                    None
                }
            })
            .collect();
        raw_pack = &raw_pack[used..];
    }
    let config = Config::read_all(Some(repo))?;
    let max_input_size = config
        .value("receive.maxInputSize")
        .or_else(|| config.value("transfer.maxInputSize"))
        .and_then(parse_transport_size);
    let has_update = commands.iter().any(|c| !c.new.is_null());
    let mut inserted_object_paths = Vec::new();
    let mut unpack_error = None;
    if has_update {
        let fsync_policy = FsyncPolicy::load_validated(Some(repo))?;
        if max_input_size.is_some_and(|limit| limit > 0 && raw_pack.len() > limit) {
            unpack_error = Some(format!(
                "pack exceeds maximum allowed size ({} bytes)",
                max_input_size.unwrap()
            ));
        } else {
            let parsed = PackParser::new(repo.hash).parse(Cursor::new(raw_pack), |oid| match repo
                .read_object(oid)
            {
                Ok(object) => Ok(Some(BaseObject {
                    kind: object.kind,
                    data: object.data,
                })),
                Err(_) => Ok(None),
            });
            match parsed {
                Ok(pack) => {
                    for object in pack.objects {
                        let hex = object.oid.to_string();
                        let path = repo.objects_dir().join(&hex[..2]).join(&hex[2..]);
                        let local_file_existed = path.exists();
                        crate::object::write_loose_with_policy(
                            &repo.objects_dir(),
                            &GitObject {
                                kind: object.kind,
                                data: object.data,
                            },
                            repo.hash,
                            &fsync_policy,
                        )?;
                        if !local_file_existed {
                            inserted_object_paths.push(path);
                        }
                    }
                    for command in commands.iter().filter(|command| !command.new.is_null()) {
                        if let Err(error) =
                            collect_reachable_objects(repo, &[command.new], &HashSet::new())
                        {
                            unpack_error = Some(format!("missing objects: {error}"));
                            break;
                        }
                    }
                }
                Err(error) => unpack_error = Some(error.to_string()),
            }
        }
    }
    let mut status = Vec::new();
    if let Some(error) = unpack_error {
        status.push(format!("unpack {error}\n"));
        for command in &commands {
            status.push(format!("ng {} unpacker error\n", command.name));
        }
    } else {
        status.push("unpack ok\n".to_owned());
        let deny_current = options
            .deny_current_branch
            .clone()
            .or_else(|| config.value("receive.denyCurrentBranch").map(str::to_owned))
            .unwrap_or_else(|| "refuse".into());
        let atomic = capabilities.iter().any(|c| c == "atomic");
        let mut outcomes = Vec::new();
        let head_branch = fs::read_to_string(repo.git_dir.join("HEAD"))
            .ok()
            .and_then(|h| h.trim().strip_prefix("ref: refs/heads/").map(str::to_owned));
        let deny_ff = config
            .value("receive.denyNonFastForwards")
            .is_some_and(is_true);
        let deny_delete = config.value("receive.denyDeletes").is_some_and(is_true);
        for cmd in &commands {
            let current = repo.read_ref_value(&cmd.name)?;
            let current_oid = match current {
                Some(RefValue::Oid(oid)) => Some(oid),
                _ => None,
            };
            // Git refuses names outside refs/ or with a single level below it.
            let funny = !cmd
                .name
                .strip_prefix("refs/")
                .is_some_and(|rest| crate::refs::valid_refname(rest, false, false));
            let err = if funny {
                Some("funny refname".to_owned())
            } else if current_oid != (!cmd.old.is_null()).then_some(cmd.old) {
                Some("stale info".to_owned())
            } else if cmd.new.is_null() && deny_delete {
                Some("deletion prohibited".into())
            } else if repo.worktree.is_some()
                && !cmd.new.is_null()
                && head_branch
                    .as_deref()
                    .is_some_and(|branch| cmd.name == format!("refs/heads/{branch}"))
                && deny_current == "refuse"
            {
                Some("branch is currently checked out".into())
            } else if repo.worktree.is_some()
                && !cmd.new.is_null()
                && head_branch
                    .as_deref()
                    .is_some_and(|branch| cmd.name == format!("refs/heads/{branch}"))
                && deny_current == "updateInstead"
            {
                Some("receive.denyCurrentBranch=updateInstead is not supported".into())
            } else if cmd.name.starts_with("refs/heads/")
                && !cmd.old.is_null()
                && !cmd.new.is_null()
                && deny_ff
                && !is_ancestor(repo, cmd.old, cmd.new).unwrap_or(false)
            {
                Some("non-fast-forward".into())
            } else if !cmd.new.is_null() && repo.read_object(&cmd.new).is_err() {
                Some("missing object".into())
            } else {
                None
            };
            if let Some(error) = err {
                outcomes.push(Err(error));
            } else {
                outcomes.push(Ok(()));
            }
        }
        let mut rejected_atomic = atomic && outcomes.iter().any(|outcome| outcome.is_err());
        let all_commands = commands.iter().collect::<Vec<_>>();
        if let Err(error) =
            run_receive_hook(repo, "pre-receive", &all_commands, &push_options, None)
        {
            for outcome in &mut outcomes {
                *outcome = Err(error.to_string());
            }
            rejected_atomic = true;
        }
        if !rejected_atomic {
            // Like Git, deletions are processed before other updates.
            let deletions_first = (0..commands.len())
                .filter(|i| commands[*i].new.is_null())
                .chain((0..commands.len()).filter(|i| !commands[*i].new.is_null()));
            for i in deletions_first {
                if outcomes[i].is_ok()
                    && let Err(error) = run_update_hook(repo, &commands[i])
                {
                    outcomes[i] = Err(error.to_string());
                }
            }
            if atomic && outcomes.iter().any(|outcome| outcome.is_err()) {
                rejected_atomic = true;
            }
            if !rejected_atomic {
                let accepted = commands
                    .iter()
                    .zip(&outcomes)
                    .filter_map(|(c, out)| out.is_ok().then_some(c))
                    .collect::<Vec<_>>();
                let tx = accepted
                    .iter()
                    .map(|cmd| RefChange {
                        name: cmd.name.clone(),
                        new_value: (!cmd.new.is_null()).then_some(RefValue::Oid(cmd.new)),
                        expected: if cmd.old.is_null() {
                            ExpectedValue::Missing
                        } else {
                            ExpectedValue::Oid(cmd.old)
                        },
                        verify_only: false,
                        no_deref: true,
                        create_reflog: !cmd.new.is_null(),
                    })
                    .collect::<Vec<_>>();
                if !tx.is_empty() {
                    repo.apply_ref_transaction(&tx, Some("push"))?;
                }
                // Deleting a ref that did not exist changed nothing to report.
                let changed = accepted
                    .iter()
                    .copied()
                    .filter(|cmd| !(cmd.old.is_null() && cmd.new.is_null()))
                    .collect::<Vec<_>>();
                if !changed.is_empty() {
                    let _ = run_receive_hook(repo, "post-receive", &changed, &push_options, None);
                    let names = changed
                        .iter()
                        .map(|cmd| cmd.name.clone())
                        .collect::<Vec<_>>();
                    let _ = run_receive_hook(repo, "post-update", &[], &[], Some(&names));
                }
            }
        }
        if rejected_atomic {
            for outcome in &mut outcomes {
                if outcome.is_ok() {
                    *outcome = Err("atomic push failed".into());
                }
            }
        }
        for (command, outcome) in commands.iter().zip(outcomes) {
            match outcome {
                Ok(()) => status.push(format!("ok {}\n", command.name)),
                Err(error) => status.push(format!("ng {} {error}\n", command.name)),
            }
        }
    }
    if status.iter().any(|line| line.starts_with("ng "))
        && !status.iter().any(|line| line.starts_with("ok "))
    {
        for path in inserted_object_paths {
            let _ = fs::remove_file(path);
        }
    }
    let mut out = Vec::new();
    for line in status {
        out.extend_from_slice(&encode_packet(&Packet::Data(line.into_bytes()))?);
    }
    out.extend_from_slice(b"0000");
    Ok(out)
}

fn parse_transport_size(value: &str) -> Option<usize> {
    let value = value.trim().to_ascii_lowercase();
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let number = value[..split].parse::<u128>().ok()?;
    let suffix = value[split..].trim();
    let multiplier = match suffix {
        "" | "b" => 1_u128,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024_u128.pow(2),
        "g" | "gb" | "gib" => 1024_u128.pow(3),
        "t" | "tb" | "tib" => 1024_u128.pow(4),
        _ => return None,
    };
    usize::try_from(number.checked_mul(multiplier)?).ok()
}

fn decode_block_until_flush(input: &[u8]) -> Result<(Vec<Packet>, usize)> {
    let mut packets = Vec::new();
    let mut position = 0_usize;
    loop {
        let header_end = position.checked_add(4).ok_or("pkt-line offset overflow")?;
        let length = packet_length(
            input
                .get(position..header_end)
                .ok_or("missing flush packet")?,
        )?;
        position = header_end;
        match length {
            0 => {
                packets.push(Packet::Flush);
                return Ok((packets, position));
            }
            1 => packets.push(Packet::Delim),
            2 => packets.push(Packet::ResponseEnd),
            3 => return Err("invalid reserved pkt-line marker 0003".into()),
            4..=MAX_PKT_LINE => {
                let end = position
                    .checked_add(length - 4)
                    .ok_or("pkt-line offset overflow")?;
                packets.push(Packet::Data(
                    input
                        .get(position..end)
                        .ok_or("truncated pkt-line payload")?
                        .to_vec(),
                ));
                position = end;
            }
            _ => return Err("pkt-line length exceeds maximum".into()),
        }
    }
}

pub fn is_ancestor(repo: &Repository, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
    let mut seen = HashSet::new();
    let mut pending = vec![descendant];
    while let Some(oid) = pending.pop() {
        if oid == ancestor {
            return Ok(true);
        }
        if !seen.insert(oid) {
            continue;
        }
        let object = repo.read_object(&oid)?;
        if object.kind == ObjectKind::Commit {
            pending.extend(Commit::parse(&object.data, repo.hash)?.parents);
        }
    }
    Ok(false)
}

fn hook_path(repo: &Repository, name: &str) -> PathBuf {
    let config = Config::read_all(Some(repo)).ok();
    config
        .and_then(|c| c.value("core.hooksPath").map(PathBuf::from))
        .unwrap_or_else(|| repo.common_dir.join("hooks"))
        .join(name)
}

fn hook_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn push_input(repo: &Repository, commands: &[&PushCommand]) -> Vec<u8> {
    let null = "0".repeat(repo.hash.size() * 2);
    let mut input = Vec::new();
    for command in commands {
        let old = if command.old.is_null() {
            null.clone()
        } else {
            command.old.to_string()
        };
        let new = if command.new.is_null() {
            null.clone()
        } else {
            command.new.to_string()
        };
        input.extend_from_slice(format!("{old} {new} {}\n", command.name).as_bytes());
    }
    input
}

fn run_receive_hook(
    repo: &Repository,
    name: &str,
    commands: &[&PushCommand],
    push_options: &[String],
    args: Option<&[String]>,
) -> Result<()> {
    let path = hook_path(repo, name);
    if !hook_executable(&path) {
        return Ok(());
    }
    let mut command = Command::new("/bin/sh");
    command.arg(&path);
    if let Some(args) = args {
        command.args(args);
    }
    // Hooks run by receive-pack always start in $GIT_DIR (githooks(5)).
    command
        .current_dir(&repo.git_dir)
        .env("GIT_DIR", &repo.git_dir)
        .env(
            "GIT_QUARANTINE_PATH",
            repo.objects_dir().join("incoming-quarantine"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !push_options.is_empty() {
        command.env("GIT_PUSH_OPTION_COUNT", push_options.len().to_string());
        for (i, option) in push_options.iter().enumerate() {
            command.env(format!("GIT_PUSH_OPTION_{i}"), option);
        }
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot run {name} hook: {e}"))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(&push_input(repo, commands))?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name} hook declined").into())
    }
}

fn run_update_hook(repo: &Repository, command: &PushCommand) -> Result<()> {
    let path = hook_path(repo, "update");
    if !hook_executable(&path) {
        return Ok(());
    }
    let mut child = Command::new("/bin/sh")
        .current_dir(&repo.git_dir)
        .arg(&path)
        .arg(&command.name)
        .arg(command.old.to_string())
        .arg(command.new.to_string())
        .env("GIT_DIR", &repo.git_dir)
        .env(
            "GIT_QUARANTINE_PATH",
            repo.objects_dir().join("incoming-quarantine"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if child.wait()?.success() {
        Ok(())
    } else {
        Err("update hook declined".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundlePrerequisite {
    pub oid: ObjectId,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub version: u8,
    pub capabilities: BTreeMap<String, Option<String>>,
    pub prerequisites: Vec<BundlePrerequisite>,
    pub references: BTreeMap<String, ObjectId>,
    pub pack: Vec<u8>,
}

impl Bundle {
    pub fn parse(bytes: &[u8], hash: HashKind) -> Result<Self> {
        let boundary = bytes
            .windows(2)
            .position(|w| w == b"\n\n")
            .ok_or("bundle header has no blank line")?;
        let header =
            std::str::from_utf8(&bytes[..boundary]).map_err(|_| "bundle header is not UTF-8")?;
        let mut lines = header.lines();
        let version = match lines.next() {
            Some("# v2 git bundle") => 2,
            Some("# v3 git bundle") => 3,
            _ => return Err("invalid bundle signature".into()),
        };
        let mut capabilities = BTreeMap::new();
        let mut prerequisites = Vec::new();
        let mut references = BTreeMap::new();
        let mut refs_started = false;
        for line in lines {
            if let Some(cap) = line.strip_prefix('@') {
                if version != 3 || refs_started {
                    return Err("invalid bundle capability placement".into());
                }
                let (key, value) = cap
                    .split_once('=')
                    .map_or((cap, None), |(k, v)| (k, Some(v.to_owned())));
                if !matches!(key, "object-format" | "filter") {
                    return Err(format!("unknown bundle capability '{key}'").into());
                }
                capabilities.insert(key.to_owned(), value);
            } else if let Some(prerequisite) = line.strip_prefix('-') {
                if refs_started {
                    return Err("bundle prerequisite follows reference".into());
                }
                let (oid, comment) = prerequisite.split_once(' ').unwrap_or((prerequisite, ""));
                prerequisites.push(BundlePrerequisite {
                    oid: ObjectId::from_hex(hash, oid)?,
                    comment: comment.to_owned(),
                });
            } else {
                let (oid, name) = line.split_once(' ').ok_or("malformed bundle reference")?;
                refs_started = true;
                references.insert(name.to_owned(), ObjectId::from_hex(hash, oid)?);
            }
        }
        if hash != HashKind::Sha1 && version != 3 {
            return Err("bundle v2 supports only SHA-1".into());
        }
        if version == 3 && hash != HashKind::Sha1 && !capabilities.contains_key("object-format") {
            return Err("bundle is missing required object-format capability".into());
        }
        if version == 3
            && capabilities
                .get("object-format")
                .is_some_and(|v| v.as_deref() != Some(hash_name(hash)))
        {
            return Err("bundle object format does not match repository".into());
        }
        Ok(Self {
            version,
            capabilities,
            prerequisites,
            references,
            pack: bytes[boundary + 2..].to_vec(),
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = if self.version == 2 {
            b"# v2 git bundle\n".to_vec()
        } else if self.version == 3 {
            b"# v3 git bundle\n".to_vec()
        } else {
            return Err("unsupported bundle version".into());
        };
        for (key, value) in &self.capabilities {
            out.push(b'@');
            out.extend_from_slice(key.as_bytes());
            if let Some(value) = value {
                out.push(b'=');
                out.extend_from_slice(value.as_bytes());
            }
            out.push(b'\n');
        }
        for prerequisite in &self.prerequisites {
            out.extend_from_slice(
                format!("-{} {}\n", prerequisite.oid, prerequisite.comment).as_bytes(),
            );
        }
        for (name, oid) in &self.references {
            out.extend_from_slice(format!("{oid} {name}\n").as_bytes());
        }
        out.push(b'\n');
        out.extend_from_slice(&self.pack);
        Ok(out)
    }

    pub fn verify(&self, repo: &Repository) -> Result<()> {
        for prerequisite in &self.prerequisites {
            let object = repo
                .read_object(&prerequisite.oid)
                .map_err(|_| format!("missing prerequisite commit {}", prerequisite.oid))?;
            if object.kind != ObjectKind::Commit {
                return Err(format!("prerequisite {} is not a commit", prerequisite.oid).into());
            }
        }
        if !self.pack.is_empty() {
            PackParser::new(repo.hash).parse(Cursor::new(&self.pack), |oid| {
                match repo.read_object(oid) {
                    Ok(object) => Ok(Some(BaseObject {
                        kind: object.kind,
                        data: object.data,
                    })),
                    Err(_) => Ok(None),
                }
            })?;
        }
        Ok(())
    }

    pub fn list_heads(&self, filters: &[String]) -> Vec<(String, ObjectId)> {
        self.references
            .iter()
            .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| f == *name))
            .map(|(n, o)| (n.clone(), *o))
            .collect()
    }

    pub fn unbundle(&self, repo: &Repository) -> Result<Vec<(String, ObjectId)>> {
        self.verify(repo)?;
        if !self.pack.is_empty() {
            let fsync_policy = FsyncPolicy::load_validated(Some(repo))?;
            let parsed =
                PackParser::new(repo.hash).parse(Cursor::new(&self.pack), |oid| {
                    match repo.read_object(oid) {
                        Ok(object) => Ok(Some(BaseObject {
                            kind: object.kind,
                            data: object.data,
                        })),
                        Err(_) => Ok(None),
                    }
                })?;
            for object in parsed.objects {
                crate::object::write_loose_with_policy(
                    &repo.objects_dir(),
                    &GitObject {
                        kind: object.kind,
                        data: object.data,
                    },
                    repo.hash,
                    &fsync_policy,
                )?;
            }
        }
        Ok(self.list_heads(&[]))
    }
}

pub fn create_bundle(
    repo: &Repository,
    references: &[(String, ObjectId)],
    prerequisites: &[ObjectId],
    version: u8,
) -> Result<Vec<u8>> {
    if references.is_empty() {
        return Err("Refusing to create empty bundle".into());
    }
    if version == 2 && repo.hash != HashKind::Sha1 {
        return Err("bundle v2 supports only SHA-1".into());
    }
    let excluded = prerequisites.iter().copied().collect::<HashSet<_>>();
    let objects = collect_reachable_objects(
        repo,
        &references.iter().map(|(_, oid)| *oid).collect::<Vec<_>>(),
        &excluded,
    )?;
    let inputs = objects
        .into_values()
        .map(|o| PackInputObject::new(o.kind, o.data))
        .collect::<Vec<_>>();
    let pack = PackWriter::new(repo.hash, PackWriteOptions::default())
        .write(&inputs)?
        .bytes;
    let capabilities = if version == 3 && repo.hash != HashKind::Sha1 {
        BTreeMap::from([("object-format".into(), Some(hash_name(repo.hash).into()))])
    } else {
        BTreeMap::new()
    };
    let bundle = Bundle {
        version,
        capabilities,
        prerequisites: prerequisites
            .iter()
            .map(|oid| BundlePrerequisite {
                oid: *oid,
                comment: "bundle prerequisite".into(),
            })
            .collect(),
        references: references.iter().cloned().collect(),
        pack,
    };
    bundle.encode()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushUpdate {
    pub name: String,
    pub new: Option<ObjectId>,
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushReport {
    pub unpack: String,
    pub references: Vec<(String, std::result::Result<(), String>)>,
}

/// Send ref updates and the required pack to a connected receive-pack child.
pub fn send_pack_to_child(
    repo: &Repository,
    child: &mut Child,
    updates: &[PushUpdate],
    atomic: bool,
    push_options: &[String],
) -> Result<PushReport> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or("remote service stdout is unavailable")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("remote service stdin is unavailable")?;
    let advertisement = read_advertisement(&mut stdout)?;
    let (refs, server_caps) = parse_ref_advertisement(&advertisement, repo.hash)?;
    validate_advertised_hash(&server_caps, repo.hash)?;
    let ref_map = refs
        .iter()
        .map(|r| (r.name.as_str(), r.oid))
        .collect::<BTreeMap<_, _>>();
    let can_push_options = server_caps.iter().any(|cap| cap == "push-options");
    if !push_options.is_empty() && !can_push_options {
        return Err("the receiving end does not support push options".into());
    }
    let mut caps = Vec::new();
    for candidate in ["report-status-v2", "ofs-delta"] {
        if server_caps.iter().any(|cap| cap == candidate) {
            caps.push(candidate);
        }
    }
    if atomic && server_caps.iter().any(|cap| cap == "atomic") {
        caps.push("atomic");
    }
    if can_push_options && !push_options.is_empty() {
        caps.push("push-options");
    }
    let mut packet_bytes = Vec::new();
    for (i, update) in updates.iter().enumerate() {
        let old = ref_map
            .get(update.name.as_str())
            .copied()
            .unwrap_or_else(|| ObjectId::null(repo.hash));
        let new = update.new.unwrap_or_else(|| ObjectId::null(repo.hash));
        let mut line = format!("{old} {new} {}", update.name).into_bytes();
        if i == 0 && !caps.is_empty() {
            line.push(0);
            line.extend_from_slice(caps.join(" ").as_bytes());
        }
        line.push(b'\n');
        packet_bytes.extend_from_slice(&encode_packet(&Packet::Data(line))?);
    }
    packet_bytes.extend_from_slice(b"0000");
    if can_push_options && !push_options.is_empty() {
        for option in push_options {
            packet_bytes.extend_from_slice(&encode_packet(&Packet::Data(
                format!("{option}\n").into_bytes(),
            ))?);
        }
        packet_bytes.extend_from_slice(b"0000");
    }
    let wants = updates.iter().filter_map(|u| u.new).collect::<Vec<_>>();
    let haves = refs.iter().map(|r| r.oid).collect::<Vec<_>>();
    if !wants.is_empty() {
        packet_bytes.extend_from_slice(&create_pack(repo, &wants, &haves, false)?);
    }
    stdin.write_all(&packet_bytes)?;
    stdin.flush()?;
    drop(stdin);
    let mut response = Vec::new();
    stdout.read_to_end(&mut response)?;
    let packets = decode_packets(&response)?;
    let mut unpack = String::new();
    let mut statuses = BTreeMap::new();
    for packet in packets {
        let Packet::Data(mut data) = packet else {
            continue;
        };
        if data.last() == Some(&b'\n') {
            data.pop();
        }
        let line = String::from_utf8_lossy(&data);
        if let Some(value) = line.strip_prefix("unpack ") {
            unpack = value.to_owned();
        } else if let Some(name) = line.strip_prefix("ok ") {
            statuses.insert(name.to_owned(), Ok(()));
        } else if let Some(rest) = line.strip_prefix("ng ") {
            let (name, error) = rest.split_once(' ').unwrap_or((rest, "rejected"));
            statuses.insert(name.to_owned(), Err(error.to_owned()));
        }
    }
    let report = PushReport {
        unpack,
        references: updates
            .iter()
            .map(|u| {
                (
                    u.name.clone(),
                    statuses
                        .remove(&u.name)
                        .unwrap_or_else(|| Err("no status received".into())),
                )
            })
            .collect(),
    };
    drop(stdout);
    if !child.wait()?.success() {
        return Err("remote receive-pack failed".into());
    }
    Ok(report)
}

fn strip_upload_acknowledgments(bytes: &[u8]) -> Result<(usize, Vec<Packet>)> {
    let mut position = 0_usize;
    let mut packets = Vec::new();
    loop {
        let Some(header) = bytes.get(position..position.saturating_add(4)) else {
            return Err("upload-pack response has no pack data".into());
        };
        if !header.iter().all(u8::is_ascii_hexdigit) {
            return Ok((position, packets));
        }
        let length = packet_length(header)?;
        if length == 0 {
            position += 4;
            continue;
        }
        if !(4..=MAX_PKT_LINE).contains(&length) {
            return Err("invalid upload-pack response packet".into());
        }
        let end = position
            .checked_add(length)
            .ok_or("upload-pack response offset overflow")?;
        let packet = Packet::Data(
            bytes
                .get(position + 4..end)
                .ok_or("truncated upload-pack response")?
                .to_vec(),
        );
        let done = match &packet {
            Packet::Data(line) if line.starts_with(b"NAK") => true,
            Packet::Data(line)
                if line.starts_with(b"ACK ") && !line.windows(8).any(|w| w == b"continue") =>
            {
                true
            }
            Packet::Data(line) if line.starts_with(b"ERR ") => true,
            _ => false,
        };
        packets.push(packet);
        position = end;
        if done {
            return Ok((position, packets));
        }
    }
}

fn fetch_depth(
    repo: &Repository,
    wants: &[ObjectId],
    shallow: &BTreeSet<ObjectId>,
    options: &FetchPackOptions,
) -> Result<Option<usize>> {
    if let Some(depth) = options.depth {
        return Ok(Some(depth));
    }
    let Some(increment) = options.deepen else {
        return Ok(None);
    };
    if shallow.is_empty() {
        return Ok(None);
    }
    let mut pending = wants.iter().map(|oid| (*oid, 1_usize)).collect::<Vec<_>>();
    let mut visited = HashMap::new();
    let mut boundary_depth = 0;
    while let Some((oid, depth)) = pending.pop() {
        if visited.get(&oid).is_some_and(|seen| *seen <= depth) {
            continue;
        }
        visited.insert(oid, depth);
        let object = repo.read_object(&oid)?;
        match object.kind {
            ObjectKind::Tag => pending.push((Tag::parse(&object.data, repo.hash)?.object, depth)),
            ObjectKind::Commit if shallow.contains(&oid) => {
                boundary_depth = boundary_depth.max(depth);
            }
            ObjectKind::Commit => pending.extend(
                Commit::parse(&object.data, repo.hash)?
                    .parents
                    .into_iter()
                    .map(|parent| (parent, depth.saturating_add(1))),
            ),
            _ => {}
        }
    }
    if boundary_depth == 0 {
        Ok(None)
    } else {
        Ok(Some(boundary_depth.saturating_add(increment)))
    }
}

#[derive(Clone, Debug, Default)]
pub struct FetchPackOptions {
    /// Ref names or `*` patterns (refspec sources) to download.
    pub wanted_refs: Vec<String>,
    pub wanted_oids: Vec<ObjectId>,
    pub negotiation_tips: Vec<ObjectId>,
    pub negotiation_include: Vec<ObjectId>,
    pub restrict_negotiation: bool,
    pub negotiation_algorithm: Option<String>,
    pub negotiate_only: bool,
    pub include_tags: bool,
    pub no_progress: bool,
    pub depth: Option<usize>,
    pub deepen: Option<usize>,
    pub shallow_since: Option<i64>,
    pub shallow_exclude: Vec<String>,
    /// Accept the server's shallow roots into `.git/shallow`.
    pub update_shallow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchPackResult {
    pub refs: Vec<AdvertisedRef>,
    pub shallow: Vec<ObjectId>,
    pub negotiated: Vec<ObjectId>,
    /// Server shallow roots the fetched history ends at, left out of
    /// `.git/shallow` because `update_shallow` was not set.
    pub new_shallow_roots: Vec<ObjectId>,
}

fn wants_ref(options: &FetchPackOptions, name: &str) -> bool {
    options
        .wanted_refs
        .iter()
        .any(|wanted| wildcard_match(wanted, name).is_some())
}

/// Fetch using one have round and a final `done` message.
pub fn fetch_from_child(
    repo: &Repository,
    child: &mut Child,
    wanted: &[String],
    include_tags: bool,
    no_progress: bool,
) -> Result<Vec<AdvertisedRef>> {
    fetch_from_child_with_options(
        repo,
        child,
        &FetchPackOptions {
            wanted_refs: wanted.to_vec(),
            include_tags,
            no_progress,
            ..FetchPackOptions::default()
        },
    )
    .map(|result| result.refs)
}

pub fn fetch_from_child_with_options(
    repo: &Repository,
    child: &mut Child,
    options: &FetchPackOptions,
) -> Result<FetchPackResult> {
    fetch_from_child_with_pack_retention(repo, child, options, None)
}

pub fn fetch_from_child_with_options_and_keep(
    repo: &Repository,
    child: &mut Child,
    options: &FetchPackOptions,
    keep_pack: bool,
) -> Result<FetchPackResult> {
    fetch_from_child_with_pack_retention(repo, child, options, Some(keep_pack))
}

fn fetch_from_child_with_pack_retention(
    repo: &Repository,
    child: &mut Child,
    options: &FetchPackOptions,
    keep_pack: Option<bool>,
) -> Result<FetchPackResult> {
    let fsync_policy = FsyncPolicy::load_validated(Some(repo))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("remote service stdout is unavailable")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("remote service stdin is unavailable")?;
    let advertisement = read_advertisement(&mut stdout)?;
    let (refs, caps) = parse_ref_advertisement(&advertisement, repo.hash)?;
    validate_advertised_hash(&caps, repo.hash)?;
    if (options.depth.is_some_and(|depth| depth > 0)
        || options.deepen.is_some()
        || options.shallow_since.is_some()
        || !options.shallow_exclude.is_empty())
        && !caps.iter().any(|cap| cap == "shallow")
    {
        return Err("remote does not support shallow fetches".into());
    }
    let mut wants = refs
        .iter()
        .filter(|r| {
            !options.negotiate_only
                && ((options.wanted_refs.is_empty() && options.wanted_oids.is_empty())
                    || wants_ref(options, &r.name))
        })
        .map(|r| r.oid)
        .collect::<Vec<_>>();
    wants.extend(options.wanted_oids.iter().copied());
    if wants.is_empty() {
        let _ = write_packet(&mut stdin, &Packet::Flush);
        drop(stdin);
        drop(stdout);
        let _ = child.wait();
        return Ok(FetchPackResult {
            refs,
            shallow: Vec::new(),
            negotiated: Vec::new(),
            new_shallow_roots: Vec::new(),
        });
    }
    let caps_to_request = [
        "multi_ack_detailed",
        "side-band-64k",
        "thin-pack",
        "ofs-delta",
    ];
    let selected = caps_to_request
        .iter()
        .filter(|c| caps.iter().any(|s| s == **c))
        .copied()
        .chain(
            (options.include_tags && caps.iter().any(|cap| cap == "include-tag"))
                .then_some("include-tag"),
        )
        .chain(
            (options.no_progress && caps.iter().any(|cap| cap == "no-progress"))
                .then_some("no-progress"),
        )
        .collect::<Vec<_>>();
    let mut request = Vec::new();
    for (i, oid) in wants.iter().enumerate() {
        let line = if i == 0 {
            format!("want {oid} {}\n", selected.join(" "))
        } else {
            format!("want {oid}\n")
        };
        request.extend_from_slice(&encode_packet(&Packet::Data(line.into_bytes()))?);
    }
    let existing_shallow = fs::read_to_string(repo.git_dir.join("shallow")).unwrap_or_default();
    let mut shallow = existing_shallow
        .lines()
        .filter_map(|line| ObjectId::from_hex(repo.hash, line).ok())
        .collect::<BTreeSet<_>>();
    let depth = fetch_depth(repo, &wants, &shallow, options)?;
    for oid in &shallow {
        request.extend_from_slice(&encode_packet(&Packet::Data(
            format!("shallow {oid}\n").into_bytes(),
        ))?);
    }
    if let Some(depth) = depth.filter(|depth| *depth > 0) {
        request.extend_from_slice(&encode_packet(&Packet::Data(
            format!("deepen {depth}\n").into_bytes(),
        ))?);
    }
    for reference in &options.shallow_exclude {
        request.extend_from_slice(&encode_packet(&Packet::Data(
            format!("deepen-not {reference}\n").into_bytes(),
        ))?);
    }
    if let Some(timestamp) = options.shallow_since {
        request.extend_from_slice(&encode_packet(&Packet::Data(
            format!("deepen-since {timestamp}\n").into_bytes(),
        ))?);
    }
    request.extend_from_slice(b"0000");
    let haves = if depth.is_some()
        || options.shallow_since.is_some()
        || !options.shallow_exclude.is_empty()
    {
        Vec::new()
    } else {
        negotiation_haves(repo, options)?
    };
    for oid in haves {
        request.extend_from_slice(&encode_packet(&Packet::Data(
            format!("have {oid}\n").into_bytes(),
        ))?);
    }
    request.extend_from_slice(&encode_packet(&Packet::Data(b"done\n".to_vec()))?);
    stdin.write_all(&request)?;
    stdin.flush()?;
    drop(stdin);
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest)?;
    let (ack_offset, ack_packets) = strip_upload_acknowledgments(&rest)?;
    for packet in ack_packets {
        if let Packet::Data(line) = packet {
            if line.starts_with(b"ERR ") {
                return Err(upload_pack_error(&line));
            }
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            if let Some(oid) = line.strip_prefix(b"shallow ") {
                let oid = ObjectId::from_hex(
                    repo.hash,
                    std::str::from_utf8(oid).map_err(|_| "invalid shallow object id")?,
                )?;
                shallow.insert(oid);
            } else if let Some(oid) = line.strip_prefix(b"unshallow ") {
                let oid = ObjectId::from_hex(
                    repo.hash,
                    std::str::from_utf8(oid).map_err(|_| "invalid shallow object id")?,
                )?;
                shallow.remove(&oid);
            }
        }
    }
    let mut data = Vec::new();
    let transfer = &rest[ack_offset..];
    if selected.contains(&"side-band-64k") || selected.contains(&"side-band") {
        for item in decode_sideband(transfer)? {
            match item {
                Sideband::Pack(bytes) => data.extend_from_slice(&bytes),
                Sideband::Progress(_) | Sideband::KeepAlive | Sideband::Flush => {}
                Sideband::Error(error) => {
                    return Err(String::from_utf8_lossy(&error).into_owned().into());
                }
            }
        }
    } else {
        data.extend_from_slice(transfer);
    }
    if data.starts_with(b"PACK") {
        let parsed = PackParser::new(repo.hash).parse(Cursor::new(&data), |oid| {
            match repo.read_object(oid) {
                Ok(object) => Ok(Some(BaseObject {
                    kind: object.kind,
                    data: object.data,
                })),
                Err(_) => Ok(None),
            }
        })?;
        let keep_pack = match keep_pack {
            Some(keep_pack) => keep_pack,
            None => {
                let config = Config::read_all(Some(repo))?;
                let unpack_limit = config
                    .value("transfer.unpackLimit")
                    .map(|value| value.parse::<usize>())
                    .transpose()
                    .map_err(|_| "invalid transfer.unpackLimit value")?
                    .unwrap_or(100);
                unpack_limit == 0 || parsed.objects.len() > unpack_limit
            }
        };
        if keep_pack {
            let index = PackIndex::from_pack(&parsed, repo.hash)?.write_v2()?;
            let pack_name = parsed.checksum.to_string();
            let pack_dir = repo.objects_dir().join("pack");
            fs::create_dir_all(&pack_dir)?;
            write_ref_lockfile_with_policy(
                &pack_dir.join(format!("pack-{pack_name}.pack")),
                &data,
                FsyncComponent::Pack,
                &fsync_policy,
            )?;
            write_ref_lockfile_with_policy(
                &pack_dir.join(format!("pack-{pack_name}.idx")),
                &index,
                FsyncComponent::PackMetadata,
                &fsync_policy,
            )?;
            repo.reprepare_packs();
        } else {
            for object in parsed.objects {
                crate::object::write_loose_with_policy(
                    &repo.objects_dir(),
                    &GitObject {
                        kind: object.kind,
                        data: object.data,
                    },
                    repo.hash,
                    &fsync_policy,
                )?;
            }
        }
    }
    let has_missing_parent = |oid: &ObjectId| {
        repo.read_object(oid).is_ok_and(|object| {
            Commit::parse(&object.data, repo.hash).is_ok_and(|commit| {
                commit
                    .parents
                    .iter()
                    .any(|parent| repo.read_object(parent).is_err())
            })
        })
    };
    let mut new_shallow_roots = advertised_shallow(&advertisement, repo.hash)?
        .into_iter()
        .filter(|oid| !shallow.contains(oid) && has_missing_parent(oid))
        .collect::<Vec<_>>();
    if options.update_shallow {
        shallow.extend(new_shallow_roots.drain(..));
    }
    let shallow_path = repo.git_dir.join("shallow");
    if shallow.is_empty() {
        match fs::remove_file(&shallow_path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    } else {
        let contents = shallow
            .iter()
            .map(|oid| format!("{oid}\n"))
            .collect::<String>();
        write_ref_lockfile_with_policy(
            &shallow_path,
            contents.as_bytes(),
            FsyncComponent::Other,
            &fsync_policy,
        )?;
    }
    repo.reload_shallow();
    let shallow = shallow.into_iter().collect();
    drop(stdout);
    let status = child.wait()?;
    if !status.success() {
        return Err("remote upload-pack failed".into());
    }
    Ok(FetchPackResult {
        refs,
        shallow,
        negotiated: Vec::new(),
        new_shallow_roots,
    })
}

/// Fetch from a protocol-v2 upload-pack child. The client uses the documented
/// want/have negotiation but sends one stateless fetch request ending in done.
pub fn fetch_from_v2_child(
    repo: &Repository,
    child: &mut Child,
    options: &FetchPackOptions,
) -> Result<FetchPackResult> {
    let fsync_policy = FsyncPolicy::load_validated(Some(repo))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("remote service stdout is unavailable")?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or("remote service stdin is unavailable")?;
    let mut capabilities = Vec::new();
    for packet in decode_packets(&read_advertisement(&mut stdout)?)? {
        match packet {
            Packet::Flush => break,
            Packet::Data(data) => {
                capabilities.push(String::from_utf8_lossy(&data).trim_end().to_owned())
            }
            _ => return Err("invalid protocol-v2 capability advertisement".into()),
        }
    }
    if !capabilities.iter().any(|cap| cap == "version 2") {
        return Err("remote does not support protocol version 2".into());
    }
    validate_advertised_hash(&capabilities, repo.hash)?;
    let mut ls_refs = vec![Packet::Data(b"command=ls-refs\n".to_vec())];
    if capabilities.iter().any(|cap| cap.starts_with("agent=")) {
        ls_refs.push(Packet::Data(b"agent=ori/0.1\n".to_vec()));
    }
    ls_refs.push(Packet::Delim);
    ls_refs.push(Packet::Data(b"symrefs\n".to_vec()));
    ls_refs.push(Packet::Data(b"peel\n".to_vec()));
    ls_refs.push(Packet::Flush);
    stdin.write_all(&encode_packets(&ls_refs)?)?;
    stdin.flush()?;
    let mut ls_response = Vec::new();
    loop {
        let packet = read_packet(&mut stdout)?;
        let flush = packet == Packet::Flush;
        ls_response.push(packet);
        if flush {
            break;
        }
    }
    let refs = parse_v2_ref_list(&ls_response, repo.hash)?;
    let mut wants = refs
        .iter()
        .filter(|reference| {
            !options.negotiate_only
                && ((options.wanted_refs.is_empty() && options.wanted_oids.is_empty())
                    || wants_ref(options, &reference.name))
        })
        .map(|reference| reference.oid)
        .filter(|oid| !oid.is_null())
        .collect::<Vec<_>>();
    wants.extend(options.wanted_oids.iter().copied());
    let shallow_path = repo.git_dir.join("shallow");
    let mut shallow = fs::read_to_string(&shallow_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| ObjectId::from_hex(repo.hash, line).ok())
        .collect::<BTreeSet<_>>();
    let mut negotiated = Vec::new();
    if !wants.is_empty() || options.negotiate_only {
        let depth = fetch_depth(repo, &wants, &shallow, options)?;
        let fetch_capabilities = capabilities
            .iter()
            .find_map(|cap| cap.strip_prefix("fetch="))
            .unwrap_or("")
            .split_whitespace()
            .collect::<HashSet<_>>();
        if (options.depth.is_some_and(|depth| depth > 0) || options.shallow_since.is_some())
            && !fetch_capabilities.contains("shallow")
        {
            return Err("remote does not support shallow fetches".into());
        }
        let available = [
            "ofs-delta",
            "sideband-all",
            "include-tag",
            "no-progress",
            "thin-pack",
            "wait-for-done",
        ];
        let selected = available
            .into_iter()
            .filter(|cap| fetch_capabilities.contains(cap))
            .filter(|cap| match *cap {
                "include-tag" => options.include_tags,
                "no-progress" => options.no_progress,
                _ => true,
            })
            .collect::<Vec<_>>();
        let mut request = vec![Packet::Data(b"command=fetch\n".to_vec())];
        if capabilities.iter().any(|cap| cap.starts_with("agent=")) {
            request.push(Packet::Data(b"agent=ori/0.1\n".to_vec()));
        }
        request.push(Packet::Delim);
        request.extend(
            selected
                .iter()
                .map(|cap| Packet::Data(format!("{cap}\n").into_bytes())),
        );
        for oid in &wants {
            request.push(Packet::Data(format!("want {oid}\n").into_bytes()));
        }
        let haves = negotiation_haves(repo, options)?;
        for oid in &shallow {
            request.push(Packet::Data(format!("shallow {oid}\n").into_bytes()));
        }
        for reference in &options.shallow_exclude {
            request.push(Packet::Data(
                format!("deepen-not {reference}\n").into_bytes(),
            ));
        }
        let haves = if depth.is_some()
            || options.shallow_since.is_some()
            || !options.shallow_exclude.is_empty()
        {
            Vec::new()
        } else {
            haves
        };
        for oid in haves {
            request.push(Packet::Data(format!("have {oid}\n").into_bytes()));
        }
        if let Some(depth) = depth.filter(|depth| *depth > 0) {
            request.push(Packet::Data(format!("deepen {depth}\n").into_bytes()));
        }
        if let Some(timestamp) = options.shallow_since {
            request.push(Packet::Data(
                format!("deepen-since {timestamp}\n").into_bytes(),
            ));
        }
        request.push(Packet::Data(b"done\n".to_vec()));
        request.push(Packet::Flush);
        stdin.write_all(&encode_packets(&request)?)?;
        stdin.flush()?;
        let mut response = Vec::new();
        loop {
            let packet = read_packet(&mut stdout)?;
            let flush = packet == Packet::Flush;
            response.push(packet);
            if flush {
                break;
            }
        }
        let mut in_pack = false;
        let mut pack = Vec::new();
        for packet in response {
            match packet {
                Packet::Data(data) => {
                    if data == b"packfile\n" || data == b"packfile" {
                        in_pack = true;
                        continue;
                    }
                    let line = data.strip_suffix(b"\n").unwrap_or(&data);
                    if options.negotiate_only
                        && let Some(oid) = line.strip_prefix(b"ACK ")
                    {
                        negotiated.push(ObjectId::from_hex(
                            repo.hash,
                            std::str::from_utf8(oid)
                                .map_err(|_| "invalid acknowledged object id")?,
                        )?);
                        continue;
                    }
                    if !in_pack && line.starts_with(b"ERR ") {
                        return Err(upload_pack_error(line));
                    }
                    if let Some(oid) = line.strip_prefix(b"shallow ") {
                        shallow.insert(ObjectId::from_hex(
                            repo.hash,
                            std::str::from_utf8(oid).map_err(|_| "invalid shallow object id")?,
                        )?);
                        continue;
                    }
                    if let Some(oid) = line.strip_prefix(b"unshallow ") {
                        shallow.remove(&ObjectId::from_hex(
                            repo.hash,
                            std::str::from_utf8(oid).map_err(|_| "invalid shallow object id")?,
                        )?);
                        continue;
                    }
                    if in_pack {
                        match data.split_first() {
                            Some((1, payload)) => pack.extend_from_slice(payload),
                            Some((2, _)) => {}
                            Some((3, message)) => {
                                return Err(String::from_utf8_lossy(message).into_owned().into());
                            }
                            _ => return Err("invalid sideband packet in protocol-v2 fetch".into()),
                        }
                    }
                }
                Packet::Delim | Packet::ResponseEnd | Packet::Flush => {}
            }
        }
        if pack.starts_with(b"PACK") {
            let parsed = PackParser::new(repo.hash).parse(Cursor::new(&pack), |oid| match repo
                .read_object(oid)
            {
                Ok(object) => Ok(Some(BaseObject {
                    kind: object.kind,
                    data: object.data,
                })),
                Err(_) => Ok(None),
            })?;
            for object in parsed.objects {
                crate::object::write_loose_with_policy(
                    &repo.objects_dir(),
                    &GitObject {
                        kind: object.kind,
                        data: object.data,
                    },
                    repo.hash,
                    &fsync_policy,
                )?;
            }
        }
    }
    stdin.write_all(b"0000")?;
    stdin.flush()?;
    drop(stdin);
    let mut trailing = Vec::new();
    stdout.read_to_end(&mut trailing)?;
    if !trailing.is_empty() {
        return Err("unexpected trailing protocol-v2 data".into());
    }
    if !options.negotiate_only {
        if shallow.is_empty() {
            match fs::remove_file(&shallow_path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        } else {
            let contents = shallow
                .iter()
                .map(|oid| format!("{oid}\n"))
                .collect::<String>();
            write_ref_lockfile_with_policy(
                &shallow_path,
                contents.as_bytes(),
                FsyncComponent::Other,
                &fsync_policy,
            )?;
        }
        repo.reload_shallow();
    }
    let status = child.wait()?;
    if !status.success() {
        return Err("remote upload-pack failed".into());
    }
    Ok(FetchPackResult {
        refs,
        shallow: shallow.into_iter().collect(),
        negotiated,
        new_shallow_roots: Vec::new(),
    })
}

fn parse_v2_ref_list(packets: &[Packet], hash: HashKind) -> Result<Vec<AdvertisedRef>> {
    let mut refs = Vec::new();
    for packet in packets {
        let Packet::Data(data) = packet else { continue };
        let text = std::str::from_utf8(data)
            .map_err(|_| "invalid protocol-v2 ref listing")?
            .trim_end_matches('\n');
        let fields = text.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 2 {
            return Err("malformed protocol-v2 ref listing".into());
        }
        let oid = if fields[0] == "unborn" {
            ObjectId::null(hash)
        } else {
            ObjectId::from_hex(hash, fields[0])?
        };
        let mut reference = AdvertisedRef {
            name: fields[1].to_owned(),
            oid,
            peeled: None,
            symref_target: None,
        };
        for attr in fields.iter().skip(2) {
            if let Some(target) = attr.strip_prefix("symref-target:") {
                reference.symref_target = Some(target.to_owned());
            } else if let Some(peeled) = attr.strip_prefix("peeled:") {
                reference.peeled = Some(ObjectId::from_hex(hash, peeled)?);
            }
        }
        refs.push(reference);
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkt_lines_round_trip_binary_payload_and_all_markers() {
        let packets = vec![
            Packet::Data(vec![0, b'x', b'\n']),
            Packet::Flush,
            Packet::Delim,
            Packet::ResponseEnd,
        ];
        let encoded = encode_packets(&packets).unwrap();
        assert_eq!(decode_packets(&encoded).unwrap(), packets);
        assert_eq!(&encoded[..7], b"0007\0x\n");
        assert_eq!(&encoded[7..], b"000000010002");
    }

    #[test]
    fn pkt_line_rejects_truncation_reserved_marker_and_oversize() {
        assert!(decode_packets(b"0006a").is_err());
        assert!(decode_packets(b"0003").is_err());
        assert!(encode_packet(&Packet::Data(vec![0; MAX_PKT_PAYLOAD + 1])).is_err());
    }

    #[test]
    fn sideband_keeps_channels_and_zero_length_keepalive() {
        let framed = encode_sideband(2, b"", SidebandMode::SideBand64k).unwrap();
        assert_eq!(framed, b"0005\x02");
        assert_eq!(decode_sideband(&framed).unwrap(), vec![Sideband::KeepAlive]);
        let framed = encode_sideband(3, b"fatal", SidebandMode::SideBand).unwrap();
        assert_eq!(
            decode_sideband(&framed).unwrap(),
            vec![Sideband::Error(b"fatal".to_vec())]
        );
    }

    #[test]
    fn url_parser_distinguishes_local_colon_paths_and_ssh_paths() {
        assert!(matches!(
            RemoteUrl::parse("foo:bar").unwrap(),
            RemoteUrl::Ssh { .. }
        ));
        assert_eq!(
            RemoteUrl::parse("./foo:bar").unwrap(),
            RemoteUrl::Local("./foo:bar".into())
        );
        assert_eq!(
            RemoteUrl::parse("alice@example.org:~/repo").unwrap(),
            RemoteUrl::Ssh {
                user: Some("alice".into()),
                host: "example.org".into(),
                port: None,
                path: "~/repo".into(),
            }
        );
        assert!(RemoteUrl::parse("ext::sh -c evil").is_err());
    }

    #[test]
    fn refspec_force_and_negative_matching_are_explicit() {
        let positive = Refspec::parse("+refs/heads/*:refs/remotes/origin/*").unwrap();
        assert!(positive.force);
        assert_eq!(
            positive.map_source("refs/heads/topic"),
            Some("refs/remotes/origin/topic".into())
        );
        assert_eq!(
            positive.map_destination("refs/remotes/origin/topic"),
            Some("refs/heads/topic".into())
        );
        let negative = Refspec::parse("^refs/heads/private").unwrap();
        assert!(negative.matches_source("refs/heads/private"));
        assert!(!matches_refspecs(
            &[positive, negative],
            "refs/heads/private"
        ));
        assert!(
            !Refspec::parse("refs/heads/main:refs/remotes/origin/main")
                .unwrap()
                .force
        );
    }

    #[test]
    fn remote_config_refspecs_and_url_rewrites_use_config_multivars() {
        let config = Config::parse(
            "[remote \"origin\"]\nurl = work:project\nfetch = +refs/heads/*:refs/remotes/origin/*\npush = refs/heads/main:refs/heads/main\n[url \"ssh://git.example/\"]\ninsteadOf = work:\npushInsteadOf = publish:\n",
            "test",
            "local",
        )
        .unwrap();
        let remote = RemoteConfig::from_config(&config, "origin").unwrap();
        assert_eq!(remote.urls, vec!["work:project"]);
        assert!(remote.fetch[0].force);
        assert_eq!(remote.push.len(), 1);
        assert_eq!(
            rewrite_remote_url(&config, "work:repo", false),
            "ssh://git.example/repo"
        );
        assert_eq!(
            rewrite_remote_url(&config, "publish:repo", true),
            "ssh://git.example/repo"
        );
    }

    #[test]
    fn ssh_options_respect_variant_port_and_path_rules() {
        let ssh = SshCommand {
            program: "plink".into(),
            use_shell: false,
            variant: Some(SshVariant::Plink),
        };
        let url = RemoteUrl::parse("ssh://u@h:2222/~repo").unwrap();
        let command = ssh.command_for(&url, "git-upload-pack", true).unwrap();
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec!["-P", "2222", "u@h", "git-upload-pack '~repo'"]
        );
    }

    #[test]
    fn v3_bundle_roundtrip_preserves_refs_and_capability() {
        let oid = ObjectId::from_bytes(HashKind::Sha256, &[7; 32]).unwrap();
        let bundle = Bundle {
            version: 3,
            capabilities: BTreeMap::from([("object-format".into(), Some("sha256".into()))]),
            prerequisites: vec![],
            references: BTreeMap::from([("refs/heads/main".into(), oid)]),
            pack: vec![],
        };
        let encoded = bundle.encode().unwrap();
        assert_eq!(Bundle::parse(&encoded, HashKind::Sha256).unwrap(), bundle);
    }
}
