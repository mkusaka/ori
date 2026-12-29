//! Prepare all local output before contacting the configured remote. A tag
//! matches by its peeled commit but must also have the same tag object.
use crate::{Context, ExitStatus, diff_tree::LogDiff, output_error, pretty, ranges, revision, shortlog, transfer};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

const RULE: &[u8] = b"----------------------------------------------------------------\n";

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    let mut patch = false;
    while let Some(option) = args.next_if(|a| a.starts_with(b"-")) {
        match option {
            b"--" => break,
            b"-p" => patch = true,
            _ => return Err(Error::refused_option("request-pull", option)),
        }
    }
    let (Some(base), Some(url)) = (args.next(), args.next()) else {
        eprintln!("usage: git request-pull [options] start url [end]");
        return Ok(ExitStatus::Usage);
    };
    let mut end = args.next().unwrap_or_default().splitn(2, |&b| b == b':');
    let name = end.next().unwrap_or_default();
    let remote = end.next().unwrap_or(name);
    if args.next().is_some() || remote.contains(&b':') || url.starts_with(b"-") || url.is_empty() || base.is_empty() {
        return Err(Error::refused("request-pull: expected start URL [end[:remote]]"));
    }
    let local = if name.is_empty() { b"HEAD" } else { name };
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, base, url, local, remote, patch),
        Format::Sha256 => render::<Sha256>(ctx, base, url, local, remote, patch),
    }
}

fn describe<H: HashKind>(
    store: &ObjectStore<H>,
    id: Id<H>,
    minimum: usize,
    output: &crate::log::Encoding,
    out: &mut Vec<u8>,
) -> Result<Id<H>> {
    let mut raw = Vec::new();
    if store.read(&id, &mut raw)? != ObjectKind::Commit {
        return Err(Error::corrupt("request-pull commit"));
    }
    let encoding = Commit::<H>::parse(&raw)?.encoding();
    let mut converted = Vec::new();
    let raw = output.convert(encoding, &raw, &mut converted)?;
    let commit = Commit::parse(raw)?;
    let tree = commit.tree;
    let fmt = pretty::Format { style: b"format:%H:%n%n  %s (%ci)%n%n".to_vec(), ..Default::default() };
    pretty::Entry { id, commit, raw, encoding, store, minimum, width: None, refs: b"", notes: b"" }
        .render(&fmt, out)?;
    Ok(tree)
}

fn tag_message(raw: &[u8], out: &mut Vec<u8>) {
    let mut lines = raw.split_inclusive(|&b| b == b'\n');
    lines.find(|line| *line == b"\n");
    for line in lines {
        if [b"-----BEGIN PGP ".as_slice(), b"-----BEGIN SSH ", b"-----BEGIN SIGNED "]
            .iter()
            .any(|s| line.starts_with(s))
        {
            break;
        }
        out.extend_from_slice(line);
    }
    out.push(b'\n');
    out.extend_from_slice(RULE);
}

fn render<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &[u8],
    url: &[u8],
    local: &[u8],
    remote: &[u8],
    patch: bool,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let start = ranges::commit(ctx, &store, base)?;
    let head = revision::resolve::<H>(ctx, local)?;
    let tip = ranges::commit(ctx, &store, head.id.hex().as_bytes())?;
    let bases = history.merge_bases(start, &[tip])?;
    let Some(&common) = bases.first() else { return Err(Error::invalid("no commits in common")) };
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let mut header = b"The following changes since commit ".to_vec();
    let output = crate::log::Encoding::configured(&ctx.repo.config)?;
    let old_tree = describe(&store, common, minimum, &output, &mut header)?;
    header.extend_from_slice(b"are available in the Git repository at:\n\n  ");
    let mut body = b"\n\nfor you to fetch changes up to ".to_vec();
    let new_tree = describe(&store, tip, minimum, &output, &mut body)?;
    body.extend_from_slice(RULE);
    let mut raw = Vec::new();
    if store.read(&head.id, &mut raw)? == ObjectKind::Tag {
        tag_message(&raw, &mut body);
    }
    if let Some(branch) = head.name.as_deref().and_then(|n| n.strip_prefix(b"refs/heads/")) {
        let key = [b"branch.".as_slice(), branch, b".description"].concat();
        if let Some(desc) = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v) {
            body.extend_from_slice(b"(from the branch description for ");
            body.extend_from_slice(branch);
            body.extend_from_slice(b" local branch)\n\n");
            body.extend_from_slice(desc);
            body.push(b'\n');
            body.extend_from_slice(RULE);
        }
    }
    shortlog::request(ctx, start, tip, &mut body)?;
    let mut diff = vec![OsString::from("-M"), OsString::from("--stat")];
    if patch {
        diff.push("-p".into());
    }
    LogDiff::parse(ctx, &diff)?.with_merge_summary().render(&store, minimum, Some(old_tree), new_tree, &mut body)?;
    let target = transfer::config::fetch_remote(&ctx.repo.config, Some(&ctx.repo.layout), Some(url))?;
    let peer = transfer::open_remote(&ctx.repo.config, &ctx.cwd, &target)?;
    let requested = if remote.is_empty() { b"HEAD".as_slice() } else { remote };
    let mut found = None;
    let mut pretty = remote.strip_prefix(b"refs/").unwrap_or(remote);
    pretty = pretty.strip_prefix(b"heads/").unwrap_or(pretty);
    let tag = [b"refs/tags/".as_slice(), pretty].concat();
    let session = peer
        .list::<H>(|item| {
            if let Some(id) = item.id
                && found.is_none()
            {
                let matched = item.name.strip_suffix(requested).is_some_and(|s| s.is_empty() || s.ends_with(b"/"));
                if requested == id.hex().as_bytes() || matched && (tip == id || item.peeled == Some(tip)) {
                    found = Some((id, item.name == tag));
                }
            }
            Ok(())
        })
        .map_err(transfer::transport_error)?;
    session.finish().map_err(transfer::transport_error)?;
    let location = String::from_utf8_lossy(url);
    let ok = match found {
        None => {
            eprintln!("warn: No match for commit {tip} found at {location}");
            false
        }
        Some((id, _)) if id != head.id => {
            eprintln!(
                "warn: {} found at {location} but points to a different object",
                String::from_utf8_lossy(head.name.as_deref().unwrap_or(local))
            );
            false
        }
        _ => true,
    };
    if !ok {
        eprintln!("warn: Are you sure you pushed '{}' there?", String::from_utf8_lossy(requested));
    }
    header.extend_from_slice(&target.url);
    header.push(b' ');
    if matches!(found, Some((_, true))) {
        header.extend_from_slice(b"tags/");
    }
    header.extend_from_slice(pretty);
    ctx.out.write_all(&header).and_then(|()| ctx.out.write_all(&body)).map_err(output_error)?;
    Ok(if ok { ExitStatus::Success } else { ExitStatus::Failure })
}
