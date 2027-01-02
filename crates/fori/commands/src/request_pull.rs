//! Prepare all local output before contacting the configured remote. A tag
//! matches by its peeled commit but must also have the same tag object.
use crate::{Context, ExitStatus, diff_tree::LogDiff, output_error, pretty, ranges, revision, shortlog, transfer};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

const RULE: &[u8] = b"----------------------------------------------------------------\n";

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut literal = false;
    let mut patch = false;
    let mut operands = Vec::new();
    let usage = || crate::help::usage_error(b"request-pull");
    for arg in args {
        let word = arg.as_bytes();
        if literal {
            operands.push(word);
            continue;
        }
        match word {
            b"--" | b"--end-of-options" => literal = true,
            [b'-', flags @ ..] if !flags.is_empty() && flags.iter().all(|&b| b == b'p') => patch = true,
            [b'-', b'-', name @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(name));
                return usage();
            }
            [b'-', flag, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
                return usage();
            }
            _ => operands.push(word),
        }
    }
    let [base, url, rest @ ..] = operands.as_slice() else { return usage() };
    if base.is_empty() || url.is_empty() {
        return usage();
    }
    let end = rest.first().copied().unwrap_or_default();
    // The shell interface takes the last colon for the local name but the
    // first one for the remote spelling. Extra positional words are ignored.
    let name = end.rsplitn(2, |&b| b == b':').nth(1).unwrap_or(end);
    let remote = end.splitn(2, |&b| b == b':').nth(1).unwrap_or(end);
    let local = if name.is_empty() { b"HEAD" } else { name };
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, base, url, local, remote, patch),
        Format::Sha256 => render::<Sha256>(ctx, base, url, local, remote, patch),
    }
}

fn suffix_ref(name: &[u8], wanted: &[u8]) -> bool {
    name.strip_suffix(wanted).is_some_and(|p| p.is_empty() || p.ends_with(b"/"))
}

fn revision_failure(name: &[u8], ambiguous: bool) -> Result<ExitStatus> {
    let reason = if ambiguous { "Ambiguous revision" } else { "Not a valid revision" };
    eprintln!("fatal: {reason}: {}", String::from_utf8_lossy(name));
    Ok(ExitStatus::Failure)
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
    let invalid = |err: &Error| {
        revision::unresolved_operand(err)
            || crate::rev_parse::mark_failure(err)
            || matches!(err.reason(), fori_core::Reason::Invalid(msg) if msg == "expected commit")
    };
    let start = match ranges::display_commit(ctx, &store, base) {
        Ok(id) => id,
        Err(e) if invalid(&e) => return revision_failure(base, false),
        Err(e) => return Err(e),
    };
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let symbolic = if local == b"HEAD" {
        use fori_refs::{RefName, Target};
        match refs.read(RefName::new(b"HEAD")?)? {
            Some(Target::Symbolic(name)) => Some(name),
            _ => None,
        }
    } else if local.starts_with(b"refs/")
        && let Ok(name) = fori_refs::RefName::new(local)
    {
        match refs.read(name)? {
            Some(fori_refs::Target::Symbolic(name)) => Some(name),
            _ => None,
        }
    } else {
        None
    };
    let mut candidates = Vec::new();
    if symbolic.is_none() {
        for prefix in [b"refs/heads/".as_slice(), b"refs/tags/"] {
            ranges::ref_pages(&*refs, prefix, |page| {
                for row in page.rows() {
                    if candidates.len() < 2 && suffix_ref(row.name, local) {
                        candidates.push((row.name.to_vec(), row.id));
                    }
                }
                Ok(())
            })?;
        }
    }
    if candidates.len() > 1 {
        return revision_failure(local, true);
    }
    let (name, head_id) = if let Some(name) = symbolic {
        let Some(id) = refs.resolve(fori_refs::RefName::new(&name)?)?.id else {
            return revision_failure(local, true);
        };
        (Some(name), id)
    } else if let Some((name, id)) = candidates.pop() {
        (Some(name), id)
    } else {
        match local {
            [b'-', flag, ..] => eprintln!("error: unknown switch `{}'", char::from(*flag)),
            b"HEAD" => (), // A detached HEAD makes symbolic-ref -q fail silently.
            _ => eprintln!("fatal: No such ref: {}", String::from_utf8_lossy(local)),
        }
        match revision::show_object::<H>(ctx, local, &store) {
            Ok(rev) => (None, rev.id),
            Err(e) if invalid(&e) => {
                let complete =
                    |name: &[u8]| crate::rev_list::resolves(ctx, if name.is_empty() { b"HEAD" } else { name });
                let range = if !ranges::object_path(local)
                    && let Some((a, b, _)) = ranges::dots(local)
                {
                    complete(a)? && complete(b)?
                } else {
                    false
                };
                return revision_failure(local, range);
            }
            Err(e) => return Err(e),
        }
    };
    let fallback = head_id.hex();
    let head = name.as_deref().unwrap_or_else(|| fallback.as_bytes());
    let Some(tip) = ranges::peel(&store, head_id, &mut Vec::new())? else {
        return revision_failure(local, true);
    };
    let bases = history.merge_bases(start, &[tip])?;
    let Some(&common) = bases.first() else {
        eprintln!(
            "fatal: No commits in common between {} and {}",
            String::from_utf8_lossy(base),
            String::from_utf8_lossy(head)
        );
        return Ok(ExitStatus::Failure);
    };
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let mut header = b"The following changes since commit ".to_vec();
    let output = crate::log::Encoding::configured(&ctx.repo.config)?;
    let old_tree = describe(&store, common, minimum, &output, &mut header)?;
    header.extend_from_slice(b"are available in the Git repository at:\n\n  ");
    let mut body = b"\n\nfor you to fetch changes up to ".to_vec();
    let new_tree = describe(&store, tip, minimum, &output, &mut body)?;
    body.extend_from_slice(RULE);
    let mut raw = Vec::new();
    if store.read(&head_id, &mut raw)? == ObjectKind::Tag {
        tag_message(&raw, &mut body);
    }
    if let Some(branch) = name.as_deref().and_then(|n| n.strip_prefix(b"refs/heads/")) {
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
    let cwd = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd);
    let peer = transfer::open_remote(&ctx.repo.config, cwd, &target)?;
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
                let matched = suffix_ref(item.name, requested);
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
        Some((id, _)) if id != head_id => {
            eprintln!("warn: {} found at {location} but points to a different object", String::from_utf8_lossy(head));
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
