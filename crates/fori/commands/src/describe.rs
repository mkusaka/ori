use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{History, Peel, Tag, peel};
use fori_odb::ObjectStore;
use fori_repo::Pattern;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

mod pretty;
pub(crate) use pretty::Description;

#[derive(Default)]
struct Options<'a> {
    all: bool,
    tags: bool,
    long: bool,
    always: bool,
    debug: bool,
    first_parent: bool,
    candidates: usize,
    abbrev: Option<usize>,
    matches: Vec<Pattern>,
    excludes: Vec<Pattern>,
    commits: Vec<&'a [u8]>,
    suffix: &'a [u8],
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut o = Options { candidates: 10, ..Default::default() };
    let (mut includes, mut excludes) = (Vec::new(), Vec::new());
    let mut contains = false;
    let mut dirty = None;
    let mut broken = None;
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                o.commits.extend(args);
                break;
            }
            b"--all" => o.all = true,
            b"--tags" => o.tags = true,
            b"--long" => o.long = true,
            b"--no-long" => o.long = false,
            b"--contains" => contains = true,
            b"--no-contains" => contains = false,
            b"--dirty" => dirty = Some(b"-dirty".as_slice()),
            b"--broken" => broken = Some(b"-broken".as_slice()),
            b"--no-dirty" => dirty = None,
            b"--no-broken" => broken = None,
            _ if arg.starts_with(b"--dirty=") => dirty = arg.strip_prefix(b"--dirty="),
            _ if arg.starts_with(b"--broken=") => broken = arg.strip_prefix(b"--broken="),
            b"--always" => o.always = true,
            b"--debug" | b"--no-debug" => o.debug = arg == b"--debug",
            b"--first-parent" => o.first_parent = true,
            b"--exact-match" => o.candidates = 0,
            b"--no-exact-match" => o.candidates = 10,
            b"--no-match" => includes.clear(),
            b"--no-exclude" => excludes.clear(),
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
                let list = if arg.starts_with(b"--match") { &mut includes } else { &mut excludes };
                list.push(pattern);
            }
            [b'-', ..] => return Err(Error::unsupported("describe option")),
            _ => o.commits.push(arg),
        }
    }
    if o.abbrev == Some(0) && o.long {
        return Err(Error::invalid("--long conflicts with --abbrev=0"));
    }
    let implicit = o.commits.is_empty();
    if implicit {
        o.commits.push(b"HEAD");
    }
    if contains {
        // As in builtin/describe.c, restrict each pattern to the eligible
        // namespaces before asking the native name-rev walk for descendants.
        let mut args = vec![OsString::from("--peel-tag"), "--name-only".into(), "--no-undefined".into()];
        if o.always {
            args.push("--always".into());
        }
        if !o.all {
            args.push("--tags".into());
        }
        for prefix in
            [b"refs/tags/".as_slice(), b"refs/heads/", b"refs/remotes/"].into_iter().take(if o.all { 3 } else { 1 })
        {
            for (option, patterns) in [(b"--refs=".as_slice(), &includes), (b"--exclude=", &excludes)] {
                for &pattern in patterns {
                    args.push(OsString::from_vec([option, prefix, pattern].concat()));
                }
            }
        }
        args.push("--".into());
        args.extend(o.commits.into_iter().map(|c| OsString::from_vec(c.to_vec())));
        return crate::name_rev::run(ctx, &args);
    }
    if dirty.is_some() || broken.is_some() {
        if !implicit {
            let flag = if dirty.is_some() { "--dirty" } else { "--broken" };
            return Err(Error::invalid(format!("option '{flag}' and commit-ishes cannot be used together")));
        }
        let args = ["--quiet".into(), "HEAD".into(), "--".into()];
        o.suffix = match crate::diff_tree::capture_diff(ctx, &args, &mut Vec::new()) {
            Ok(ExitStatus::Success) => b"",
            Ok(ExitStatus::Failure) => dirty.unwrap_or(b"-dirty"),
            Ok(other) => return Ok(other),
            Err(e)
                if let Some(marker) = broken
                    && matches!(
                        e.reason(),
                        fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_) | fori_core::Reason::Corrupt(_)
                    ) =>
            {
                marker
            }
            Err(e) => return Err(e),
        };
    }
    o.matches = includes.into_iter().map(|p| Pattern::new(p, false, false)).collect();
    o.excludes = excludes.into_iter().map(|p| Pattern::new(p, false, false)).collect();
    match ctx.repo.layout.format {
        Format::Sha1 => describe::<Sha1>(ctx, o),
        Format::Sha256 => describe::<Sha256>(ctx, o),
    }
}

struct Name {
    text: Vec<u8>,
    rank: (u8, u64),
    renamed: Option<Vec<u8>>,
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
            let name = if annotated {
                store.read(&row.id, &mut buf)?;
                let parsed = Tag::<H>::parse(&buf)?;
                let mut text = Vec::new();
                if o.all {
                    text.extend_from_slice(b"tags/");
                }
                text.extend_from_slice(parsed.name);
                Name {
                    text,
                    rank: (2, parsed.time),
                    renamed: tag.filter(|name| *name != parsed.name).map(<[u8]>::to_vec),
                }
            } else {
                Name {
                    text: if o.all { path } else { tag.unwrap_or(path) }.to_vec(),
                    rank: (u8::from(tag.is_some()), 0),
                    renamed: None,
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
    let eligible = |name: &&Name| o.tags || o.all || name.rank.0 == 2;
    if let Some(name) = map.get(&tip).filter(eligible) {
        return Ok(Some((name, 0)));
    }
    if o.candidates == 0 {
        return Err(Error::invalid(format!("no tag exactly matches '{tip}'")));
    }
    if map.is_empty() {
        return if o.always { Ok(None) } else { Err(Error::invalid("No names found, cannot describe anything.")) };
    }
    if o.always && map.values().all(|name| !eligible(&name)) {
        return Ok(None);
    }
    let start = history.position(tip)?;
    let mut marks = HashMap::from([(start, 0u32)]);
    let mut queue = BinaryHeap::from([(history.get(start)?.time, Reverse(0), start)]);
    let mut candidates = Vec::<(&Name, usize)>::new();
    let mut unannotated = false;
    let mut annotated = false;
    let mut visited = 0;
    let mut chosen = None;
    let mut unpainted = HashSet::new();
    let mut parents = Vec::new();
    let limit = o.candidates.min(map.len());
    while let Some((_, _, pos)) = queue.pop() {
        let mut flags = marks[&pos];
        if chosen.is_none() && candidates.len() == limit {
            // Rank at the cutoff, then finish only the winning candidate's depth.
            let best = (0..limit).min_by_key(|&i| candidates[i].1).unwrap_or_default();
            chosen = Some(best);
            unpainted.extend(queue.iter().filter_map(|&(_, _, p)| (marks[&p] & (1 << best) == 0).then_some(p)));
        }
        if let Some(best) = chosen {
            if flags & (1 << best) == 0 {
                candidates[best].1 += 1;
                unpainted.remove(&pos);
            } else if unpainted.is_empty() {
                break;
            }
        } else {
            if let Some(name) = map.get(&history.id(pos)?) {
                if eligible(&name) {
                    if o.first_parent {
                        return Ok(Some((name, visited)));
                    }
                    flags |= 1 << candidates.len();
                    marks.insert(pos, flags);
                    candidates.push((name, visited));
                    annotated |= name.rank.0 == 2;
                } else {
                    unannotated = true;
                }
            }
            for (i, (_, depth)) in candidates.iter_mut().enumerate() {
                *depth += usize::from(flags & (1 << i) == 0);
            }
            if annotated
                && queue.is_empty()
                && let Some(depth) = candidates.iter().map(|c| c.1).min()
                && candidates.iter().enumerate().all(|(i, c)| c.1 != depth || flags & (1 << i) != 0)
            {
                break;
            }
        }
        visited += 1;
        parents.clear();
        parents.extend(history.get(pos)?.parents.iter().take(if o.first_parent { 1 } else { usize::MAX }).copied());
        for &parent in &parents {
            let order = marks.len();
            let before = marks.entry(parent);
            let new = matches!(before, std::collections::hash_map::Entry::Vacant(_));
            let paint = before.or_default();
            *paint |= flags;
            if new {
                queue.push((history.get(parent)?.time, Reverse(order), parent));
            }
            if let Some(best) = chosen {
                if *paint & (1 << best) != 0 {
                    unpainted.remove(&parent);
                } else if new {
                    unpainted.insert(parent);
                }
            }
        }
    }
    let best = chosen.map(|i| candidates[i]).or_else(|| candidates.into_iter().min_by_key(|c| c.1));
    if best.is_none() && !o.always {
        return Err(Error::invalid(if unannotated {
            format!("No annotated tags can describe '{tip}'.\nHowever, there were unannotated tags: try --tags.")
        } else {
            format!("No tags can describe '{tip}'.\nTry --always, or create some tags.")
        }));
    }
    Ok(best)
}

// The first reverse-walk occurrence must be in the delta from the
// preceding snapshot. This skips identical subtrees even across merges.
fn introduction<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    blob: Id<H>,
) -> Result<(Id<H>, Vec<u8>)> {
    let Some(head) = revision::head::<H>(&ctx.repo.layout)?.id else {
        return Err(Error::invalid(format!("cannot search for blob '{blob}' on an unborn branch")));
    };
    let mut buf = Vec::new();
    let (tip, kind) = peel(store, head, Peel::Tags, &mut buf)?;
    if kind == ObjectKind::Commit {
        let mut previous = None;
        let mut path = Vec::new();
        for commit in history.walk(&[tip], fori_history::Options { reverse: true, ..Default::default() })? {
            let commit = commit?;
            let tree = revision::tree(store, commit, &mut buf)?;
            fori_diff::tree_to_tree(&crate::stage::Store(store), previous, Some(tree), |change| {
                if path.is_empty() && change.after.is_some_and(|item| item.id == blob && item.mode != 0o160000) {
                    path.extend_from_slice(change.path);
                }
                Ok(())
            })?;
            if !path.is_empty() {
                return Ok((commit, path));
            }
            previous = Some(tree);
        }
    }
    Err(Error::invalid(format!("blob '{blob}' not reachable from HEAD")))
}

fn describe<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let map = names(ctx, &o, &store)?;
    if o.debug && !map.is_empty() {
        return Err(Error::unsupported("describe debug candidate tracing"));
    }
    let mut history = ranges::history(ctx, &store)?;
    let width = match o.abbrev {
        Some(n) => n,
        None => revision::minimum(&ctx.repo.config, &store)?,
    };
    let mut line = Vec::new();
    for arg in &o.commits {
        let (id, path) = match ranges::commit(ctx, &store, arg) {
            Ok(id) => (id, Vec::new()),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                let id = revision::resolve::<H>(ctx, arg)?.id;
                if store.header(&id)?.0 != ObjectKind::Blob {
                    return Err(Error::invalid(format!(
                        "{} is neither a commit nor blob",
                        String::from_utf8_lossy(arg)
                    )));
                }
                introduction(ctx, &store, &mut history, id)?
            }
            Err(e) => return Err(e),
        };
        if o.debug && o.always {
            eprintln!("describe {}", String::from_utf8_lossy(arg));
            if o.candidates != 0 {
                eprintln!("No exact match on refs or tags, searching to describe");
            }
        }
        let hex = id.hex();
        let abbrev = || revision::abbreviated(&store, id, &hex, width.clamp(4, H::LEN * 2));
        line.clear();
        if let Some((name, depth)) = nearest(&mut history, &map, id, &o)? {
            line.extend_from_slice(&name.text);
            if let Some(external) = &name.renamed {
                let internal = if o.all { name.text.strip_prefix(b"tags/").unwrap_or(&name.text) } else { &name.text };
                eprintln!(
                    "warning: tag '{}' is externally known as '{}'",
                    String::from_utf8_lossy(external),
                    String::from_utf8_lossy(internal)
                );
            }
            if name.renamed.is_some() || o.long || depth > 0 && width != 0 {
                write!(line, "-{depth}-g").map_err(output_error)?;
                line.extend_from_slice(abbrev()?);
            }
        } else {
            // With --abbrev=0 the bare name is the whole one.
            line.extend_from_slice(if width == 0 { hex.as_bytes() } else { abbrev()? });
        }
        if !path.is_empty() {
            line.push(b':');
            line.extend_from_slice(&path);
        }
        line.extend_from_slice(o.suffix);
        ctx.line(&line)?;
    }
    Ok(ExitStatus::Success)
}
