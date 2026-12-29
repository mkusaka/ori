use super::{
    Notes, blob,
    conflict::{self, Conflicts},
    load,
};
use crate::{Context, ExitStatus, effects::refs, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use std::{collections::BTreeSet, io::Write};

#[derive(Clone, Copy)]
enum Strategy {
    Manual,
    Ours,
    Theirs,
    Union,
    Sorted,
}

fn strategy(ctx: &Context<'_>, local: &[u8], option: Option<&[u8]>) -> Result<Strategy> {
    let short = local.strip_prefix(b"refs/notes/").ok_or_else(|| Error::invalid("invalid notes ref"))?;
    let short = std::str::from_utf8(short).map_err(|_| Error::unsupported("non-UTF8 notes strategy key"))?;
    let config = &ctx.repo.config;
    let specific = format!("notes.{short}.mergestrategy");
    let key = if config.get(&specific).is_some() { specific.as_str() } else { "notes.mergestrategy" };
    let value = option.or_else(|| config.get(key)).unwrap_or(b"manual");
    match value {
        b"manual" => Ok(Strategy::Manual),
        b"ours" => Ok(Strategy::Ours),
        b"theirs" => Ok(Strategy::Theirs),
        b"union" => Ok(Strategy::Union),
        b"cat_sort_uniq" => Ok(Strategy::Sorted),
        _ if option.is_none() => {
            eprintln!("error: unknown notes merge strategy {}", String::from_utf8_lossy(value));
            let origin = config
                .entries()
                .rev()
                .find(|(_, k, _)| *k == key.as_bytes())
                .and_then(|(source, _, _)| source.file.as_ref())
                .map_or_else(|| "command-line config".to_owned(), |p| p.display().to_string());
            let key = key.replace(".mergestrategy", ".mergeStrategy");
            Err(Error::invalid(format!("unable to parse '{key}' from {origin}")))
        }
        _ => Err(Error::invalid(format!("unknown -s/--strategy: {}", String::from_utf8_lossy(value)))),
    }
}

fn remote<H: HashKind>(ctx: &Context<'_>, arg: &[u8]) -> Result<(Vec<u8>, Option<Id<H>>)> {
    let missing = |e: &Error| matches!(e.reason(), Reason::Invalid(s) if s == "Needed a single revision");
    match revision::resolve::<H>(ctx, arg) {
        Ok(rev) => return Ok((arg.to_vec(), Some(rev.id))),
        Err(e) if missing(&e) => (),
        Err(e) => return Err(e),
    }
    let full = if arg.starts_with(b"refs/notes/") {
        arg.to_vec()
    } else if arg.starts_with(b"notes/") {
        [b"refs/".as_slice(), arg].concat()
    } else {
        [b"refs/notes/".as_slice(), arg].concat()
    };
    let id = match revision::resolve::<H>(ctx, &full) {
        Ok(rev) => Some(rev.id),
        Err(e) if missing(&e) && RefName::new(&full).is_ok() => None,
        Err(e) => return Err(e),
    };
    Ok((full, id))
}

fn combine(mut left: Vec<u8>, right: Vec<u8>, sorted: bool) -> Vec<u8> {
    if sorted {
        let lines = [&left, &right]
            .into_iter()
            .flat_map(|data| data.split(|&b| b == 0).next().unwrap_or_default().split(|&b| b == b'\n'))
            .filter(|line| !line.is_empty())
            .collect::<BTreeSet<_>>();
        let mut result = Vec::new();
        for line in lines {
            result.extend_from_slice(line);
            result.push(b'\n');
        }
        return result;
    }
    if right.is_empty() {
        return left;
    }
    if left.is_empty() {
        return right;
    }
    if left.last() == Some(&b'\n') {
        left.pop();
    }
    left.extend_from_slice(b"\n\n");
    left.extend_from_slice(&right);
    left
}

// Keep synthesized contents in memory until every path has a supported resolution.
fn reconcile<H: HashKind>(
    objects: &ObjectStore<H>,
    mut ours: Notes<H>,
    base: Notes<H>,
    theirs: Notes<H>,
    strategy: Strategy,
    progress: &mut Vec<u8>,
    conflicts: &mut Conflicts<'_, H>,
) -> Result<Notes<H>> {
    let mut pending = Vec::new();
    for key in base.keys().chain(theirs.keys()).collect::<BTreeSet<_>>() {
        let old = base.get(key);
        let left = ours.get(key);
        let right = theirs.get(key);
        if old == right || left == right {
            continue;
        }
        if left != old {
            let action = match strategy {
                Strategy::Manual => {
                    conflicts.add(objects, *key, [old.copied(), left.copied(), right.copied()], progress)?;
                    ours.remove(key);
                    continue;
                }
                Strategy::Ours => "Using local notes",
                Strategy::Theirs => "Using remote notes",
                Strategy::Union => "Concatenating local and remote notes",
                Strategy::Sorted => "Concatenating unique lines in local and remote notes",
            };
            writeln!(progress, "{action} for {key}").map_err(crate::output_error)?;
            match strategy {
                Strategy::Manual | Strategy::Ours => continue,
                Strategy::Theirs => (),
                Strategy::Union | Strategy::Sorted => {
                    let (Some(&a), Some(&b)) = (left, right) else {
                        if let Some(&id) = right {
                            ours.insert(*key, id);
                        }
                        continue;
                    };
                    pending.push((
                        *key,
                        combine(blob(objects, a)?, blob(objects, b)?, matches!(strategy, Strategy::Sorted)),
                    ));
                    continue;
                }
            }
        }
        if let Some(&id) = right {
            ours.insert(*key, id);
        } else {
            ours.remove(key);
        }
    }
    for (key, bytes) in pending {
        ours.insert(key, objects.write(ObjectKind::Blob, &bytes)?);
    }
    Ok(ours)
}

pub(super) fn save<H: HashKind>(
    objects: &ObjectStore<H>,
    notes: Notes<H>,
    [head, tip]: [Id<H>; 2],
    author: &[u8],
    committer: &[u8],
    subject: &[u8],
) -> Result<Id<H>> {
    let tree = super::tree::write(objects, notes)?;
    let mut raw = Vec::new();
    write!(raw, "tree {tree}\nparent {head}\nparent {tip}\nauthor ").map_err(crate::output_error)?;
    for part in [author, b"\ncommitter ", committer, b"\n\n", subject] {
        raw.extend_from_slice(part);
    }
    objects.write(ObjectKind::Commit, &raw)
}

pub(super) fn run<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    local: &[u8],
    mut args: impl Iterator<Item = &'a [u8]>,
) -> Result<ExitStatus> {
    let mut finish = None;
    let mut option = None;
    let mut source = None;
    let mut verbosity = 2usize;
    while let Some(arg) = args.next() {
        match arg {
            b"-s" | b"--strategy" => option = Some(args.next().ok_or_else(|| Error::invalid("missing strategy"))?),
            b"--commit" | b"--abort" => {
                if finish.replace(arg == b"--commit").is_some() {
                    return Ok(ExitStatus::Usage);
                }
            }
            b"--quiet" | b"-q" => verbosity = verbosity.saturating_sub(1),
            b"--verbose" => verbosity = verbosity.saturating_add(1),
            [b'-', b'v', rest @ ..] if rest.iter().all(|&b| b == b'v') => {
                verbosity = verbosity.saturating_add(arg.len().saturating_sub(1));
            }
            _ if arg.starts_with(b"--strategy=") => option = arg.strip_prefix(b"--strategy="),
            _ if arg.starts_with(b"-s") => option = arg.strip_prefix(b"-s"),
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("notes merge option")),
            _ if source.replace(arg).is_some() => return Ok(ExitStatus::Usage),
            _ => (),
        }
    }
    if let Some(commit) = finish {
        if option.is_some() || source.is_some() {
            return Ok(ExitStatus::Usage);
        }
        if verbosity > 2 {
            return Err(Error::unsupported("verbose notes merge completion"));
        }
        return conflict::finish::<H>(ctx, commit);
    }
    let Some(arg) = source else { return Ok(ExitStatus::Usage) };
    let name = RefName::new(local)?;
    let store = refs::store::<H>(ctx)?;
    let parent = match store.read(name)? {
        Some(Target::Direct(id, _)) => Some(id),
        None => None,
        _ => return Err(Error::unsupported("symbolic notes ref")),
    };
    let strategy = strategy(ctx, local, option)?;
    let (remote, tip) = remote::<H>(ctx, arg)?;
    let Some(tip) = tip else {
        return if parent.is_some() {
            Ok(ExitStatus::Success)
        } else {
            Err(Error::invalid("cannot merge empty notes refs"))
        };
    };
    let objects = ctx.objects::<H>()?;
    if !matches!(objects.header(&tip)?, (ObjectKind::Commit, _)) {
        return Err(Error::invalid("expected notes commit"));
    }
    refs::log_policy(ctx)?;
    let committer = ctx.repo.config.committer()?;
    let mut subject = [b"Merged notes from ".as_slice(), &remote, b" into ", local].concat();
    let mut result = tip;
    if let Some(head) = parent {
        let bases = ranges::history(ctx, &objects)?.merge_bases(head, &[tip])?;
        if verbosity >= 4
            && let [base] = bases.as_slice()
        {
            let short = |id: Id<H>| id.to_string().chars().take(7).collect::<String>();
            if bases.contains(&tip) || bases.contains(&head) {
                writeln!(ctx.out, "One merge base found ({})", short(*base)).map_err(crate::output_error)?;
                writeln!(
                    ctx.out,
                    "Merging remote commit {} into local commit {} with merge-base {}",
                    short(tip),
                    short(head),
                    short(*base)
                )
                .map_err(crate::output_error)?;
            }
        }
        if bases.contains(&tip) {
            if verbosity >= 2 {
                ctx.line(b"Already up to date.")?;
            }
            return Ok(ExitStatus::Success);
        }
        if bases.contains(&head) {
            if verbosity >= 2 {
                ctx.line(b"Fast-forward")?;
            }
        } else {
            if verbosity > 2 {
                return Err(Error::unsupported("verbose three-way notes merge"));
            }
            if bases.len() > 1 {
                return Err(Error::unsupported("multiple notes merge bases"));
            }
            if ctx.repo.config.get("i18n.commitencoding").is_some_and(|e| !e.eq_ignore_ascii_case(b"UTF-8")) {
                return Err(Error::unsupported("notes commit encoding"));
            }
            let author = ctx.repo.config.author()?;
            let mut progress = Vec::new();
            let mut conflicts = Conflicts { local, remote: &remote, files: Vec::new() };
            let notes = reconcile(
                &objects,
                load(&objects, parent)?,
                load(&objects, bases.first().copied())?,
                load(&objects, Some(tip))?,
                strategy,
                &mut progress,
                &mut conflicts,
            )?;
            let guard = if conflicts.files.is_empty() { None } else { Some(conflicts.prepare(ctx, &mut subject)?) };
            if verbosity >= 2 {
                ctx.out.write_all(&progress).map_err(crate::output_error)?;
            }
            result = save(&objects, notes, [head, tip], &author, &committer, &subject)?;
            if let Some(lock) = guard {
                return conflicts.publish(ctx, result, lock);
            }
        }
    }
    let log = [b"notes: ".as_slice(), &subject].concat();
    let edit = Edit {
        name,
        expected: parent.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(result),
        follow: Follow::NoDeref,
        message: &log,
    };
    refs::publish_as(ctx, &*store, &[edit], &committer)?;
    Ok(ExitStatus::Success)
}
