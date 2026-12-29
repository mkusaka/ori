//! FETCH_HEAD is data: source descriptions are never resolved as paths or
//! executed. Only the object names in the first column select history.
mod shortlog;
mod tags;
use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
};

struct Options<'a> {
    message: Option<&'a [u8]>,
    dest: Option<&'a [u8]>,
    limit: usize,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let mut limit = 0;
    for key in ["merge.summary", "merge.log"] {
        if config.raw(key).is_some() {
            limit = match config.integer(key, 0) {
                Ok(n) => usize::try_from(n).map_err(|_| Error::invalid("negative merge log length"))?,
                Err(_) => {
                    if config.boolean(key, false)? {
                        20
                    } else {
                        0
                    }
                }
            };
        }
    }
    let mut opts = Options { message: None, dest: None, limit };
    let mut file = None;
    let mut iter = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = iter.next() {
        match arg {
            b"--no-log" | b"--no-summary" => opts.limit = 0,
            b"--log" | b"--summary" => opts.limit = 20,
            b"--message" | b"-m" | b"--file" | b"-F" | b"--into-name" => {
                let Some(next) = iter.next() else { return Ok(ExitStatus::Usage) };
                match arg {
                    b"-m" | b"--message" => opts.message = Some(next),
                    b"--into-name" => opts.dest = Some(next),
                    _ => file = Some(next),
                }
            }
            a if a.starts_with(b"--log=") || a.starts_with(b"--summary=") => {
                opts.limit = revision::number(a.split(|&b| b == b'=').nth(1).unwrap_or_default())?
            }
            a if a.starts_with(b"--message=") || a.starts_with(b"-m") => {
                opts.message = a.strip_prefix(b"--message=").or_else(|| a.strip_prefix(b"-m"))
            }
            a if a.starts_with(b"--file=") || a.starts_with(b"-F") => {
                file = a.strip_prefix(b"--file=").or_else(|| a.strip_prefix(b"-F"))
            }
            a if a.starts_with(b"--into-name=") => opts.dest = a.strip_prefix(b"--into-name="),
            _ => return Err(Error::unsupported("fmt-merge-msg option")),
        }
    }
    if opts.limit > 0 && config.boolean("merge.branchdesc", false)? {
        return Err(Error::unsupported("merge branch description"));
    }
    let mut data = Vec::new();
    match file {
        Some(name) if name != b"-" => {
            let path = ctx.cwd.join(OsStr::from_bytes(name));
            data = std::fs::read(&path).map_err(|e| Error::io("read", path, e))?;
        }
        _ => {
            io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
        }
    }
    let result = match ctx.repo.layout.format {
        Format::Sha1 => format::<Sha1>(ctx, &data, opts)?,
        Format::Sha256 => format::<Sha256>(ctx, &data, opts)?,
    };
    ctx.out.write_all(&result).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

#[derive(Default)]
struct Source<'a> {
    name: &'a [u8],
    head: bool,
    branches: Vec<&'a [u8]>,
    remote: Vec<&'a [u8]>,
    tags: Vec<&'a [u8]>,
    other: Vec<&'a [u8]>,
}

fn origin<'a>(sources: &mut Vec<Source<'a>>, description: &'a [u8]) -> Vec<u8> {
    let (label, name) = if let Some(pos) = description.windows(4).position(|w| w == b" of ") {
        let (left, right) = description.split_at(pos);
        (Some(left), right.strip_prefix(b" of ").unwrap_or_default())
    } else {
        (None, description)
    };
    if !sources.iter().any(|s| s.name == name) {
        sources.push(Source { name, ..Default::default() });
    }
    let Some(src) = sources.iter_mut().find(|s| s.name == name) else { return Vec::new() };
    let value = if let Some(label) = label {
        if let Some(v) = label.strip_prefix(b"branch ") {
            src.branches.push(v);
            v
        } else if let Some(v) = label.strip_prefix(b"remote-tracking branch ") {
            src.remote.push(v);
            v
        } else if let Some(v) = label.strip_prefix(b"tag ") {
            src.tags.push(v);
            label
        } else {
            src.other.push(label);
            name
        }
    } else {
        src.head = true;
        name
    };
    if name == b"." || value == name {
        value.strip_prefix(b"'").and_then(|v| v.strip_suffix(b"'")).unwrap_or(value).to_vec()
    } else {
        [value, b" of ", name].concat()
    }
}

fn title(ctx: &Context<'_>, sources: &[Source<'_>], dest: &[u8], out: &mut Vec<u8>) {
    if sources.is_empty() {
        return;
    }
    out.extend_from_slice(b"Merge ");
    for (i, s) in sources.iter().enumerate() {
        if i != 0 {
            out.extend_from_slice(b"; ");
        }
        if s.branches.is_empty() && s.remote.is_empty() && s.tags.is_empty() && s.other.is_empty() {
            out.extend_from_slice(s.name);
            continue;
        }
        if s.head {
            out.extend_from_slice(b"HEAD");
        }
        let mut separated = s.head;
        for (one, many, items) in [
            ("branch ", "branches ", &s.branches),
            ("remote-tracking branch ", "remote-tracking branches ", &s.remote),
            ("tag ", "tags ", &s.tags),
            ("commit ", "commits ", &s.other),
        ] {
            if items.is_empty() {
                continue;
            }
            if separated {
                out.extend_from_slice(b", ");
            }
            separated = true;
            out.extend_from_slice(if items.len() == 1 { one } else { many }.as_bytes());
            for (j, item) in items.iter().enumerate() {
                if j != 0 {
                    out.extend_from_slice(if j == items.len().saturating_sub(1) { b" and " } else { b", " });
                }
                out.extend_from_slice(item);
            }
        }
        if s.name != b"." {
            out.extend_from_slice(b" of ");
            out.extend_from_slice(s.name);
        }
    }
    let mut suppressed = None;
    for p in ctx.repo.config.all("merge.suppressdest") {
        suppressed = Some(match p {
            None => false,
            Some(p) => suppressed.unwrap_or(false) || fori_repo::Pattern::new(p, false, false).matches(dest),
        });
    }
    if !suppressed.unwrap_or(matches!(dest, b"main" | b"master")) {
        out.extend_from_slice(b" into ");
        out.extend_from_slice(dest);
    }
    out.push(b'\n');
}

fn format<H: HashKind>(ctx: &Context<'_>, data: &[u8], opts: Options<'_>) -> Result<Vec<u8>> {
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let current = head.id.ok_or_else(|| Error::invalid("No current branch"))?;
    let dest = opts.dest.unwrap_or_else(|| head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name));
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut tips = Vec::new();
    for (n, line) in data.split_inclusive(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let bad =
            || Error::invalid(format!("error in line {}: {}", n.saturating_add(1), String::from_utf8_lossy(line)));
        let mut fields = line.splitn(3, |&b| b == b'\t');
        let id = fields.next().and_then(Id::<H>::from_hex).ok_or_else(bad)?;
        match fields.next() {
            Some(b"not-for-merge") => continue,
            Some(b"") => (),
            _ => return Err(bad()),
        }
        let description = fields.next().filter(|s| !s.is_empty() && !s.contains(&0)).ok_or_else(bad)?;
        let (commit, kind) = fori_history::peel(&store, id, fori_history::Peel::Tags, &mut Vec::new())?;
        if kind != ObjectKind::Commit {
            continue;
        }
        if tips.len() >= 128 {
            return Err(Error::unsupported("many merge parents"));
        }
        tips.push((commit, id, description));
    }
    let mut sources = Vec::new();
    let mut origins = Vec::new();
    'candidate: for &(id, original, description) in &tips {
        if history.is_ancestor(id, current)? {
            continue;
        }
        for &(other, _, _) in &tips {
            if id != other && history.is_ancestor(id, other)? {
                continue 'candidate;
            }
        }
        origins.push((id, original, origin(&mut sources, description)));
    }
    let mut out = Vec::new();
    if let Some(message) = opts.message {
        out.extend_from_slice(message);
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
    } else {
        title(ctx, &sources, dest, &mut out);
    }
    tags::append(ctx, &store, &origins, &mut out)?;
    if opts.limit != 0 {
        for (id, _, name) in origins {
            shortlog::append(ctx, &mut history, current, id, &name, opts.limit, &mut out)?;
        }
    }
    Ok(out)
}
