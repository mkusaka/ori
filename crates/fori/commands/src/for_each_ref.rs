mod format;
mod object;
mod tracking;

use crate::{Context, ExitStatus, rev_list::ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_refs::{RefName, References, Target};
use fori_repo::Pattern;
use format::Atom;
use object::Objects;
use std::{cmp::Ordering, ffi::OsString, os::unix::ffi::OsStrExt};

struct Sort<'a> {
    atom: Atom<'a>,
    reverse: bool,
    numeric: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Test {
    Point,
    Merged,
    Unmerged,
    Contains,
    Missing,
}

struct Query<'a> {
    format: format::Format<'a>,
    sorts: Vec<Sort<'a>>,
    count: usize,
    tests: Vec<(Test, &'a [u8])>,
    patterns: Vec<(&'a [u8], Pattern)>,
    omit_empty: bool,
}

impl<'a> Query<'a> {
    fn parse(args: &'a [OsString]) -> Result<Self> {
        let mut template = b"%(objectname) %(objecttype)\t%(refname)".as_slice();
        let mut sorts = Vec::new();
        let mut count = 0;
        let mut tests = Vec::new();
        let mut patterns = Vec::new();
        let mut omit_empty = false;
        let mut args = args.iter().map(|v| v.as_bytes()).peekable();
        let mut options = true;
        while let Some(arg) = args.next() {
            if !options || !arg.starts_with(b"-") {
                patterns.push((arg, Pattern::new(arg, true, false)));
                continue;
            }
            let mut parts = arg.splitn(2, |&b| b == b'=');
            let key = parts.next().unwrap_or_default();
            let value = parts.next();
            let mut required =
                || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing ref option argument"));
            match key {
                b"--" if value.is_none() => options = false,
                b"--format" => template = required()?,
                b"--count" => count = revision::number(required()?)?,
                b"--omit-empty" if value.is_none() => omit_empty = true,
                b"--sort" => {
                    let spec = required()?;
                    let reverse = spec.starts_with(b"-");
                    let mut atom = Atom::parse(spec.strip_prefix(b"-").unwrap_or(spec))?;
                    let numeric = atom.key == b"objectsize" || atom.key.ends_with(b"date") && atom.arg.is_empty();
                    if numeric && atom.key != b"objectsize" {
                        atom.arg = b"unix";
                    }
                    sorts.push(Sort { atom, reverse, numeric });
                }
                b"--points-at" => tests.push((Test::Point, required()?)),
                b"--merged" | b"--no-merged" | b"--contains" | b"--no-contains" => {
                    let test = match key {
                        b"--merged" => Test::Merged,
                        b"--no-merged" => Test::Unmerged,
                        b"--contains" => Test::Contains,
                        _ => Test::Missing,
                    };
                    let target = value.or_else(|| args.next_if(|v| !v.starts_with(b"-"))).unwrap_or(b"HEAD");
                    tests.push((test, target));
                }
                _ => return Err(Error::unsupported("for-each-ref option")),
            }
        }
        sorts.reverse();
        Ok(Self { format: format::Format::parse(template)?, sorts, count, tests, patterns, omit_empty })
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let query = Query::parse(args)?;
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, query),
        Format::Sha256 => list::<Sha256>(ctx, query),
    }
}

struct Row<'a, H: HashKind> {
    name: &'a [u8],
    symref: &'a [u8],
    id: Id<H>,
    peeled: Option<Id<H>>,
    key_start: usize,
}

struct Reader<'a, H: HashKind> {
    refs: &'a References<H>,
    head: &'a [u8],
    objects: Objects<'a, H>,
    scratch: Vec<u8>,
    tracking: &'a [tracking::Tracking<'a>],
    history: Option<fori_history::History<'a, H>>,
    worktree: Option<&'a [u8]>,
}

impl<H: HashKind> Reader<'_, H> {
    fn name(&mut self, name: &[u8], arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if name.is_empty() {
            return Ok(());
        }
        let rendered = match arg {
            b"" => name,
            b"short" => {
                let mut short = name.strip_prefix(b"refs/").unwrap_or(name);
                if let Some(candidate) = [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/"]
                    .iter()
                    .find_map(|prefix| name.strip_prefix(*prefix))
                {
                    let candidate = if name.starts_with(b"refs/remotes/") {
                        candidate.strip_suffix(b"/HEAD").unwrap_or(candidate)
                    } else {
                        candidate
                    };
                    let conflict =
                        [b"refs/".as_slice(), b"refs/heads/", b"refs/tags/", b"refs/remotes/"].iter().any(|prefix| {
                            self.scratch.clear();
                            self.scratch.extend_from_slice(prefix);
                            self.scratch.extend_from_slice(candidate);
                            self.scratch != name && self.refs.contains_key(&self.scratch)
                        });
                    if !conflict {
                        short = candidate;
                    }
                }
                short
            }
            _ => {
                let Some(value) = arg.splitn(2, |&b| b == b'=').nth(1) else {
                    return Err(Error::unsupported("reference name argument"));
                };
                let negative = value.starts_with(b"-");
                let n = revision::number(value.strip_prefix(b"-").unwrap_or(value))?;
                let len = name.split(|&b| b == b'/').count();
                let strip = if negative { len.saturating_sub(n) } else { n };
                let mut rest = name;
                for _ in 0..strip.min(len) {
                    rest = if arg.starts_with(b"r") {
                        rest.iter().rposition(|&b| b == b'/').and_then(|i| rest.get(..i)).unwrap_or_default()
                    } else {
                        rest.iter()
                            .position(|&b| b == b'/')
                            .and_then(|i| rest.get(i.saturating_add(1)..))
                            .unwrap_or_default()
                    };
                }
                rest
            }
        };
        out.extend_from_slice(rendered);
        Ok(())
    }

    fn field(&mut self, row: &mut Row<'_, H>, atom: Atom<'_>, out: &mut Vec<u8>) -> Result<()> {
        match atom.key {
            b"refname" | b"symref" => {
                let name = if atom.key == b"refname" { row.name } else { row.symref };
                self.name(name, atom.arg, out)?;
                if atom.peel && !name.is_empty() {
                    out.extend_from_slice(b"^{}");
                }
            }
            b"HEAD" => out.push(if row.name == self.head { b'*' } else { b' ' }),
            b"upstream" => self.upstream(row.name, row.id, atom.arg, out)?,
            b"worktreepath" => {
                if row.name == self.head
                    && let Some(path) = self.worktree
                {
                    out.extend_from_slice(path);
                }
            }
            b"push" => return Err(Error::unsupported("push destination")),
            _ => {
                let id = if atom.peel {
                    let id = match row.peeled {
                        Some(id) => id,
                        None => self.objects.peel(row.id, &[])?.0,
                    };
                    row.peeled = Some(id);
                    if id == row.id {
                        return Ok(());
                    }
                    id
                } else {
                    row.id
                };
                self.objects.field(id, atom, out)?;
            }
        }
        Ok(())
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, mut q: Query<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    let names = refs.scan(b"refs/")?;
    let objects =
        Objects { store: &store, minimum: revision::minimum(&ctx.repo.config, &store)?, raw: Vec::new(), loaded: None };
    let needs_tracking = q.format.has(b"upstream") || q.sorts.iter().any(|s| s.atom.key == b"upstream");
    let tracking = if needs_tracking { tracking::read(&ctx.repo.config)? } else { Vec::new() };
    let worktree = ctx.repo.layout.worktree.as_ref().map(|p| p.as_os_str().as_bytes());
    let mut reader = Reader {
        refs: &names,
        head: &head.name,
        objects,
        scratch: Vec::new(),
        tracking: &tracking,
        history: None,
        worktree,
    };
    let mut points = Vec::new();
    let mut tests = Vec::new();
    for (test, name) in q.tests {
        if test == Test::Point {
            points.push(revision::resolve::<H>(ctx, name)?.id);
        } else {
            tests.push((test, ranges::commit(ctx, &store, name)?));
        }
    }
    if needs_tracking || !tests.is_empty() {
        reader.history = Some(ranges::history(ctx, &store)?);
    }
    let mut rows = Vec::new();
    let mut keys = Vec::new();
    let mut arena = Vec::new();
    for (name, target) in &names {
        if !q.patterns.is_empty()
            && !q.patterns.iter().any(|(prefix, pattern)| {
                pattern.matches(name)
                    || name.strip_prefix(*prefix).is_some_and(|s| s.starts_with(b"/") || prefix.ends_with(b"/"))
            })
        {
            continue;
        }
        let (id, symref) = match target {
            Target::Direct(id, _) => (*id, b"".as_slice()),
            Target::Symbolic(sym) => {
                let Some(id) = refs.resolve(RefName::new(name)?)?.id else { continue };
                (id, sym.as_slice())
            }
        };
        let mut row = Row { name, symref, id, peeled: None, key_start: keys.len() };
        if !points.is_empty() || !tests.is_empty() {
            let (tip, kind, hit) = reader.objects.peel(id, &points)?;
            row.peeled = Some(tip);
            if !points.is_empty() && !hit {
                continue;
            }
            if let Some(history) = &mut reader.history
                && !tests.is_empty()
                && (kind != ObjectKind::Commit || !matches_history(history, tip, &tests)?)
            {
                continue;
            }
        }
        for sort in &q.sorts {
            let start = arena.len();
            reader.field(&mut row, sort.atom, &mut arena)?;
            keys.push(start..arena.len());
        }
        rows.push(row);
        if q.sorts.is_empty() && rows.len() == q.count && !q.omit_empty {
            break;
        }
    }
    if !q.sorts.is_empty() {
        rows.sort_unstable_by(|a, b| {
            for (i, sort) in q.sorts.iter().enumerate() {
                let get = |start: usize| {
                    keys.get(start.saturating_add(i)).and_then(|r| arena.get(r.clone())).unwrap_or_default()
                };
                let (left, right) = (get(a.key_start), get(b.key_start));
                let order =
                    if sort.numeric { left.len().cmp(&right.len()).then(left.cmp(right)) } else { left.cmp(right) };
                if order != Ordering::Equal {
                    return if sort.reverse { order.reverse() } else { order };
                }
            }
            a.name.cmp(b.name)
        });
    }
    let mut line = Vec::new();
    let mut shown = 0usize;
    for mut row in rows {
        line.clear();
        q.format.render(&mut line, |atom, out| reader.field(&mut row, atom, out))?;
        if q.omit_empty && line.is_empty() {
            continue;
        }
        line.push(b'\n');
        ctx.out.write_all(&line).map_err(crate::output_error)?;
        shown = shown.saturating_add(1);
        if shown == q.count {
            break;
        }
    }
    Ok(ExitStatus::Success)
}

fn matches_history<H: HashKind>(
    history: &mut fori_history::History<'_, H>,
    tip: Id<H>,
    tests: &[(Test, Id<H>)],
) -> Result<bool> {
    for mode in [Test::Merged, Test::Unmerged, Test::Contains, Test::Missing] {
        let mut any = None;
        for &(_, id) in tests.iter().filter(|(test, _)| *test == mode) {
            let hit = if matches!(mode, Test::Merged | Test::Unmerged) {
                history.is_ancestor(tip, id)?
            } else {
                history.is_ancestor(id, tip)?
            };
            any = Some(hit);
            if hit {
                break;
            }
        }
        if any == Some(matches!(mode, Test::Missing | Test::Unmerged)) {
            return Ok(false);
        }
    }
    Ok(true)
}
