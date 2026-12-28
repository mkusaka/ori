use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{History, Peel, Tag, peel};
use fori_odb::ObjectStore;
use fori_repo::Pattern;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options<'a> {
    all: bool,
    tags: bool,
    long: bool,
    always: bool,
    first_parent: bool,
    candidates: usize,
    abbrev: Option<usize>,
    matches: Vec<Pattern>,
    excludes: Vec<Pattern>,
    commits: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut o = Options { candidates: 10, ..Default::default() };
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                o.commits.extend(args);
                break;
            }
            b"--all" => o.all = true,
            b"--tags" => o.tags = true,
            b"--long" => o.long = true,
            b"--always" => o.always = true,
            b"--first-parent" => o.first_parent = true,
            b"--exact-match" => o.candidates = 0,
            b"--no-exact-match" => o.candidates = 10,
            b"--no-match" => o.matches.clear(),
            b"--no-exclude" => o.excludes.clear(),
            b"--abbrev" => o.abbrev = None,
            b"--no-abbrev" => o.abbrev = Some(usize::MAX),
            _ if arg.starts_with(b"--abbrev=") => {
                o.abbrev = Some(revision::number(arg.strip_prefix(b"--abbrev=").unwrap_or_default())?)
            }
            _ if arg.starts_with(b"--candidates=") => {
                o.candidates = revision::number(arg.strip_prefix(b"--candidates=").unwrap_or_default())?.min(31)
            }
            _ if arg == b"--match"
                || arg.starts_with(b"--match=")
                || arg == b"--exclude"
                || arg.starts_with(b"--exclude=") =>
            {
                let pattern =
                    arg.strip_prefix(b"--match=").or_else(|| arg.strip_prefix(b"--exclude=")).or_else(|| args.next());
                let Some(pattern) = pattern else { return Ok(ExitStatus::Usage) };
                let list = if arg.starts_with(b"--match") { &mut o.matches } else { &mut o.excludes };
                list.push(Pattern::new(pattern, false, false));
            }
            [b'-', ..] => return Err(Error::unsupported("describe option")),
            _ => o.commits.push(arg),
        }
    }
    if o.abbrev == Some(0) && o.long {
        return Err(Error::invalid("--long conflicts with --abbrev=0"));
    }
    if o.commits.is_empty() {
        o.commits.push(b"HEAD");
    }
    match ctx.repo.layout.format {
        Format::Sha1 => describe::<Sha1>(ctx, o),
        Format::Sha256 => describe::<Sha256>(ctx, o),
    }
}

struct Name {
    text: Vec<u8>,
    rank: (u8, u64),
    renamed: bool,
}

fn names<H: HashKind>(ctx: &Context<'_>, o: &Options<'_>, store: &ObjectStore<H>) -> Result<HashMap<Id<H>, Name>> {
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let mut names = HashMap::<Id<H>, Name>::new();
    let mut buf = Vec::new();
    ranges::ref_pages(refs.as_ref(), if o.all { b"refs/" } else { b"refs/tags/" }, |page| {
        for row in page.rows() {
            let Some(path) = row.name.strip_prefix(b"refs/") else { continue };
            let tag = path.strip_prefix(b"tags/");
            if !o.matches.is_empty() || !o.excludes.is_empty() {
                let Some(short) =
                    tag.or_else(|| path.strip_prefix(b"heads/")).or_else(|| path.strip_prefix(b"remotes/"))
                else {
                    continue;
                };
                if !o.matches.is_empty() && !o.matches.iter().any(|p| p.matches(short))
                    || o.excludes.iter().any(|p| p.matches(short))
                {
                    continue;
                }
            }
            let (id, kind) = peel(store, row.id, Peel::Tags, &mut buf)?;
            if kind != ObjectKind::Commit {
                continue;
            }
            let annotated = id != row.id;
            if !annotated && !o.tags && !o.all {
                continue;
            }
            let name = if annotated {
                store.read(&row.id, &mut buf)?;
                let parsed = Tag::<H>::parse(&buf)?;
                let mut text = Vec::new();
                if o.all {
                    text.extend_from_slice(b"tags/");
                }
                text.extend_from_slice(parsed.name);
                Name { text, rank: (2, parsed.time), renamed: tag != Some(parsed.name) }
            } else {
                Name {
                    text: if o.all { path } else { tag.unwrap_or(path) }.to_vec(),
                    rank: (u8::from(tag.is_some()), 0),
                    renamed: false,
                }
            };
            if names.get(&id).is_none_or(|old| name.rank > old.rank) {
                names.insert(id, name);
            }
        }
        Ok(())
    })?;
    Ok(names)
}

fn nearest<'a, H: HashKind>(
    history: &mut History<'_, H>,
    map: &'a HashMap<Id<H>, Name>,
    tip: Id<H>,
    o: &Options<'_>,
) -> Result<Option<(&'a Name, usize)>> {
    if let Some(name) = map.get(&tip) {
        return Ok(Some((name, 0)));
    }
    if o.candidates == 0 {
        return Err(Error::invalid("no tag exactly matches this commit"));
    }
    if map.is_empty() {
        return Ok(None);
    }
    let walk = history.walk(&[tip], fori_history::Options { first_parent: o.first_parent, ..Default::default() })?;
    let mut candidates = Vec::new();
    for (depth, id) in walk.enumerate() {
        let id = id?;
        if let Some(name) = map.get(&id) {
            if o.first_parent {
                return Ok(Some((name, depth)));
            }
            candidates.push((id, name));
            if candidates.len() == o.candidates || candidates.len() == map.len() {
                break;
            }
        }
    }
    // Distance is the size of tag..tip, not the length of a shortest path.
    // Preserve date-walk order on ties.
    let mut best = None;
    for (base, name) in candidates {
        let depth = history.ahead_behind(tip, base)?.ahead;
        if best.is_none_or(|(_, previous)| depth < previous) {
            best = Some((name, depth));
        }
    }
    Ok(best)
}

fn describe<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let map = names(ctx, &o, &store)?;
    let mut history = ranges::history(ctx, &store)?;
    let width = match o.abbrev {
        Some(n) => n,
        None => revision::minimum(&ctx.repo.config, &store)?,
    };
    let mut line = Vec::new();
    for arg in &o.commits {
        let id = ranges::commit(ctx, &store, arg)?;
        let hex = id.hex();
        let abbrev = || revision::abbreviated(&store, id, &hex, width.clamp(4, H::LEN * 2));
        line.clear();
        if let Some((name, depth)) = nearest(&mut history, &map, id, &o)? {
            line.extend_from_slice(&name.text);
            if name.renamed || o.long || depth > 0 && width != 0 {
                write!(line, "-{depth}-g").map_err(output_error)?;
                line.extend_from_slice(abbrev()?);
            }
        } else if o.always {
            line.extend_from_slice(abbrev()?);
        } else {
            return Err(Error::invalid("no tags can describe this commit"));
        }
        ctx.line(&line)?;
    }
    Ok(ExitStatus::Success)
}
