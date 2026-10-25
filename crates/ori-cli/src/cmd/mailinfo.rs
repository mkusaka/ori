use std::io::{self, Read, Write};
use std::path::Path;

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use ori_core::config::write_lockfile;
use ori_core::{Error, Result};

pub(super) const USAGE: &str = "usage: git mailinfo [<options>] <msg> <patch>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        None,
        "keep-cr",
        false,
        "do not strip CR at the end of lines",
    ),
    Opt::boolean(
        None,
        "scissors",
        false,
        "remove everything before a scissors line",
    ),
    Opt::boolean(None, "message-id", false, "copy Message-ID to the output"),
    Opt::boolean(
        None,
        "no-message-id",
        false,
        "do not copy Message-ID to the output",
    ),
    Opt::string(
        None,
        "encoding",
        "encoding",
        false,
        "re-code the commit message",
    ),
    Opt::boolean(None, "quoted-cr", false, "interpret quoted CR as CR"),
];
pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.arguments.len() != 2 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let lines = input.split_inclusive(|b| *b == b'\n').collect::<Vec<_>>();
    let mut headers = Vec::<(Vec<u8>, Vec<u8>)>::new();
    let mut body_start = None;
    let mut current: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let raw = line.strip_suffix(b"\n").unwrap_or(line);
        let raw = if parsed.is_set("keep-cr") {
            raw
        } else {
            raw.strip_suffix(b"\r").unwrap_or(raw)
        };
        if i == 0 && raw.starts_with(b"From ") {
            continue;
        }
        if raw.is_empty() {
            body_start = Some(i + 1);
            break;
        }
        if (raw.starts_with(b" ") || raw.starts_with(b"\t"))
            && let Some(index) = current
        {
            headers[index].1.push(b' ');
            headers[index].1.extend_from_slice(
                raw.iter()
                    .copied()
                    .skip_while(|b| b.is_ascii_whitespace())
                    .collect::<Vec<_>>()
                    .as_slice(),
            );
            continue;
        }
        if let Some(colon) = raw.iter().position(|b| *b == b':') {
            let name = raw[..colon].to_ascii_lowercase();
            let value = raw[colon + 1..]
                .iter()
                .copied()
                .skip_while(|b| b.is_ascii_whitespace())
                .collect::<Vec<_>>();
            headers.push((name, value));
            current = Some(headers.len() - 1);
        }
    }
    let get = |key: &[u8]| {
        headers
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_slice())
    };
    let from = get(b"from").unwrap_or_default();
    let (author, email) = parse_from(from);
    let mut subject = get(b"subject").unwrap_or_default().to_vec();
    for prefix in [b"[PATCH] ".as_slice(), b"[patch] ".as_slice()] {
        if subject.starts_with(prefix) {
            subject.drain(..prefix.len());
            break;
        }
    }
    let mut metadata = Vec::new();
    if !author.is_empty() {
        metadata.extend_from_slice(b"Author: ");
        metadata.extend_from_slice(&author);
        metadata.push(b'\n');
    }
    if !email.is_empty() {
        metadata.extend_from_slice(b"Email: ");
        metadata.extend_from_slice(&email);
        metadata.push(b'\n');
    }
    if !subject.is_empty() {
        metadata.extend_from_slice(b"Subject: ");
        metadata.extend_from_slice(&subject);
        metadata.push(b'\n');
    }
    if let Some(date) = get(b"date") {
        metadata.extend_from_slice(b"Date: ");
        metadata.extend_from_slice(date);
        metadata.push(b'\n');
    }
    if parsed.is_set("message-id")
        && !parsed.is_set("no-message-id")
        && let Some(id) = get(b"message-id")
    {
        metadata.extend_from_slice(b"Message-Id: ");
        metadata.extend_from_slice(id);
        metadata.push(b'\n');
    }
    for key in [b"to".as_slice(), b"cc".as_slice()] {
        if let Some(value) = get(key) {
            metadata.extend_from_slice(if key == b"to" { b"To: " } else { b"Cc: " });
            metadata.extend_from_slice(value);
            metadata.push(b'\n');
        }
    }
    metadata.push(b'\n');
    io::stdout().write_all(&metadata)?;
    let body = body_start.map(|i| lines[i..].concat()).unwrap_or_default();
    let patch_at = body
        .windows(11)
        .position(|w| w == b"diff --git ")
        .or_else(|| body.windows(4).position(|w| w == b"---\n").map(|p| p + 4));
    let (mut message, patch) = if let Some(at) = patch_at {
        (body[..at].to_vec(), body[at..].to_vec())
    } else {
        (body, Vec::new())
    };
    if !parsed.is_set("keep-cr") {
        message = strip_cr(&message);
    }
    write_lockfile(Path::new(&parsed.arguments[0]), &message)?;
    write_lockfile(Path::new(&parsed.arguments[1]), &patch)?;
    Ok(())
}
fn parse_from(raw: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if let Some(start) = raw.iter().position(|b| *b == b'<')
        && let Some(end) = raw[start + 1..].iter().position(|b| *b == b'>')
    {
        let name = raw[..start].to_vec();
        let name = trim(&name).to_vec();
        let email = raw[start + 1..start + 1 + end].to_vec();
        return (name, email);
    }
    (trim(raw).to_vec(), Vec::new())
}
fn trim(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &s[start..end]
}
fn strip_cr(input: &[u8]) -> Vec<u8> {
    input
        .split(|b| *b == b'\n')
        .enumerate()
        .flat_map(|(i, line)| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let mut out = line.to_vec();
            if i + 1 < input.split(|b| *b == b'\n').count() {
                out.push(b'\n');
            }
            out
        })
        .collect()
}
