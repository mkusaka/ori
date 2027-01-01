//! Paint each parent with the union of its children's columns. Topological
//! order lets us retire each row as soon as it is printed.
use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{Commit, Options, Order};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Display {
    list: bool,
    bases: bool,
    independent: bool,
    current: bool,
    color: bool,
    sparse: bool,
    topics: bool,
    no_name: bool,
    more: usize,
    reflog: Option<(usize, usize)>,
    date: bool,
    local: bool,
    remote: bool,
    names: Vec<Vec<u8>>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut show = Display::default();
    let mut args: Vec<_> = args.iter().map(|s| s.as_bytes()).collect();
    if args.is_empty() {
        args.extend(ctx.repo.config.all("showbranch.default").flatten());
    }
    for arg in args {
        match arg {
            b"--list" => {
                show.list = true;
                show.more = 0;
            }
            b"--merge-base" => show.bases = true,
            b"--independent" => show.independent = true,
            b"--current" => show.current = true,
            b"--color" | b"--color=always" => show.color = true,
            b"--no-color" | b"--color=never" => show.color = false,
            b"--sparse" => show.sparse = true,
            b"--no-sparse" => show.sparse = false,
            b"--topics" => show.topics = true,
            b"--no-name" => show.no_name = true,
            b"--date-order" => show.date = true,
            b"--topo-order" => show.date = false,
            b"--more" => {
                show.list = false;
                show.more = 1;
            }
            b"--no-topo-order" | b"--no-date-order" | b"--no-reflog" => {
                eprintln!(
                    "error: unknown option `{}'",
                    String::from_utf8_lossy(arg.trim_ascii_start().strip_prefix(b"--").unwrap_or(arg))
                );
                return Ok(ExitStatus::Usage);
            }
            b"--reflog" | b"-g" => show.reflog = Some((4, 0)),
            _ if arg.starts_with(b"--reflog=") => {
                let mut parts = arg.strip_prefix(b"--reflog=").unwrap_or_default().splitn(2, |&b| b == b',');
                let parse = |raw: &[u8]| {
                    std::str::from_utf8(raw)
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok())
                        .ok_or_else(|| Error::unsupported("show-branch reflog position"))
                };
                let count = parse(parts.next().unwrap_or_default())?;
                let base = parts.next().map(parse).transpose()?.unwrap_or_default();
                show.reflog = Some((if count == 0 { 4 } else { count }, base));
            }
            b"-a" | b"--all" => {
                show.local = true;
                show.remote = true;
            }
            b"-r" | b"--remotes" => show.remote = true,
            _ if arg.starts_with(b"--more=") => {
                let more: i32 = arg
                    .get(7..)
                    .and_then(|s| std::str::from_utf8(s).ok()?.parse().ok())
                    .ok_or_else(|| Error::invalid("invalid --more"))?;
                show.list = more < 0;
                show.more = more.max(0) as usize;
            }
            _ if arg.starts_with(b"-") || arg.iter().any(|c| b"*?[".contains(c)) => {
                return Err(Error::unsupported("show-branch option or glob"));
            }
            _ => show.names.push(arg.to_vec()),
        }
    }
    if (show.list || show.more != 0 || show.reflog.is_some()) && (show.bases || show.independent) {
        writeln!(
            std::io::stderr(),
            "usage: git show-branch [--more=<n> | --list | --independent | --merge-base] [<rev>...]"
        )
        .map_err(output_error)?;
        return Ok(ExitStatus::Usage);
    }
    if show.reflog.is_some() && (show.more != 0 || show.local || show.remote || show.current) {
        let other = if show.current { "--current" } else { "--all/--remotes/--independent/--merge-base" };
        return Err(Error::invalid(format!("options '--reflog' and '{other}' cannot be used together")));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => show.render::<Sha1>(ctx),
        Format::Sha256 => show.render::<Sha256>(ctx),
    }
}

fn short(name: &[u8]) -> &[u8] {
    name.strip_prefix(b"refs/heads/").or_else(|| name.strip_prefix(b"heads/")).unwrap_or(name)
}

fn natural(mut a: &[u8], mut b: &[u8]) -> std::cmp::Ordering {
    while let (Some((&x, xs)), Some((&y, ys))) = (a.split_first(), b.split_first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let left = a.iter().take_while(|v| v.is_ascii_digit()).count();
            let right = b.iter().take_while(|v| v.is_ascii_digit()).count();
            if left != right {
                return left.cmp(&right);
            }
        }
        if x != y {
            return x.cmp(&y);
        }
        a = xs;
        b = ys;
    }
    a.len().cmp(&b.len())
}

#[derive(Clone, Copy)]
struct Paint {
    bits: u32,
    source: usize,
    priority: usize,
    depth: usize,
}

impl Display {
    fn mark(&self, i: usize, ch: u8, line: &mut Vec<u8>) {
        if self.color && !self.list && ch != b' ' {
            line.extend_from_slice(if i % 12 >= 6 { b"\x1b[1;3" } else { b"\x1b[3" });
            line.extend_from_slice(&[b'1' + (i % 6) as u8, b'm', ch]);
            line.extend_from_slice(b"\x1b[m");
        } else {
            line.push(ch);
        }
    }
    fn render<H: HashKind>(mut self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        let store = ctx.objects::<H>()?;
        let head = revision::head::<H>(&ctx.repo.layout)?;
        self.local |= self.names.len() <= usize::from(self.topics) && !self.remote && self.reflog.is_none();
        let mut tips = Vec::new();
        let mut descriptions = Vec::new();
        if let Some((count, base)) = self.reflog {
            if self.names.len() > 1 {
                return Err(Error::invalid("--reflog option needs one branch name"));
            }
            if count > 26 {
                return Err(Error::invalid("only 26 entries can be shown at one time."));
            }
            let label = self.names.pop().unwrap_or_else(|| head.name.clone());
            let name = revision::resolve::<H>(ctx, &label)?.name.ok_or_else(|| Error::invalid("no such ref"))?;
            let log = revision::refs::<H>(&ctx.repo.layout)?.reflog(fori_refs::RefName::new(&name)?)?;
            for (position, entry) in log.checked_entries().rev().enumerate().skip(base).take(count) {
                let entry = entry?;
                let mut title = label.clone();
                write!(title, "@{{{position}}}").map_err(output_error)?;
                self.names.push(title);
                tips.push(entry.new);
                let mut description = vec![b'('];
                let stamp = format!("{} +0000", entry.timestamp);
                crate::for_each_ref::object::date_value(stamp.as_bytes(), b"relative", &mut description)?;
                description.extend_from_slice(b") ");
                description.extend_from_slice(if entry.message.is_empty() { b"(none)" } else { entry.message });
                descriptions.push(description);
            }
        }
        for (enabled, prefix) in [(self.local, b"refs/heads/".as_slice()), (self.remote, b"refs/remotes/")] {
            if !enabled {
                continue;
            }
            let start = self.names.len();
            ranges::ref_pages(&*revision::refs::<H>(&ctx.repo.layout)?, prefix, |page| {
                for row in page.rows() {
                    let name = row.name.strip_prefix(prefix).ok_or_else(|| Error::corrupt("branch prefix"))?;
                    if self.names.iter().any(|existing| existing == name) {
                        continue;
                    }
                    self.names.push(name.to_vec());
                    if self.names.len() > 26 {
                        return Err(Error::unsupported("show-branch column limit"));
                    }
                }
                Ok(())
            })?;
            if let Some(names) = self.names.get_mut(start..) {
                names.sort_by(|a, b| natural(a, b));
            }
        }
        if self.current && head.id.is_some() && !self.names.iter().any(|name| short(name) == short(&head.name)) {
            self.names.push(short(&head.name).to_vec());
        }
        if self.names.is_empty() {
            writeln!(std::io::stderr(), "No revs to be shown.").map_err(output_error)?;
            return Ok(ExitStatus::Success);
        }
        if self.names.len() > 26 {
            return Err(Error::unsupported("show-branch column limit"));
        }
        if self.reflog.is_none() {
            tips = self.names.iter().map(|n| ranges::commit(ctx, &store, n)).collect::<Result<Vec<_>>>()?;
        }
        let mut history = ranges::history(ctx, &store)?;
        if self.bases {
            let ids = history.octopus(&tips)?;
            if ids.is_empty() {
                return Ok(ExitStatus::Failure);
            }
            for id in ids {
                ctx.line(id.hex().as_bytes())?;
            }
            return Ok(ExitStatus::Success);
        }
        if self.independent {
            // Each non-root of the selected subgraph has at least one child.
            // In child-first order, a tip reached through that child is redundant.
            let mut unseen = tips.iter().copied().collect::<HashSet<_>>();
            let mut raw_for_parents = Vec::new();
            let mut roots = unseen.clone();
            for next in history.walk(&tips, Options { order: Order::Topo, ..Default::default() })? {
                let id = next?;
                unseen.remove(&id);
                if unseen.is_empty() {
                    break;
                }
                store.read(&id, &mut raw_for_parents)?;
                for parent in Commit::<H>::parse(&raw_for_parents)?.parents() {
                    roots.remove(&parent);
                }
            }
            for id in tips {
                if roots.remove(&id) {
                    ctx.line(id.hex().as_bytes())?;
                }
            }
            return Ok(ExitStatus::Success);
        }
        let mut active = HashMap::<Id<H>, Paint>::new();
        let mut line = Vec::new();
        let mut raw = Vec::new();
        let mut current = None;
        let columns = tips.len() > 1;
        for (i, (&id, name)) in tips.iter().zip(&self.names).enumerate() {
            let selected = Some(id) == head.id && short(name) == short(&head.name);
            if selected {
                current = Some(i);
            }
            active.entry(id).or_insert(Paint { bits: 0, source: i, priority: 0, depth: 0 }).bits |= 1 << i;
            if columns || self.list {
                line.clear();
                if !self.list {
                    line.resize(i, b' ');
                }
                self.mark(
                    i,
                    if selected {
                        b'*'
                    } else if self.list {
                        b' '
                    } else {
                        b'!'
                    },
                    &mut line,
                );
                line.extend_from_slice(b" [");
                line.extend_from_slice(name);
                line.extend_from_slice(b"] ");
                if let Some(description) = descriptions.get(i) {
                    line.extend_from_slice(description);
                } else {
                    store.read(&id, &mut raw)?;
                    subject(Commit::<H>::parse(&raw)?.message(), &mut line);
                }
                ctx.line(&line)?;
            }
        }
        if self.list {
            return Ok(ExitStatus::Success);
        }
        if columns {
            ctx.line(&vec![b'-'; tips.len()])?;
        }
        let order = if self.date { Order::Date } else { Order::Topo };
        let mut common = false;
        // The seen list prepends tips, so equal timestamps prefer the last argument.
        let mut walk_tips = tips;
        walk_tips.reverse();
        for (position, next) in history.walk(&walk_tips, Options { order, ..Default::default() })?.enumerate() {
            let id = next?;
            let paint = active.remove(&id).ok_or_else(|| Error::corrupt("unpainted show-branch row"))?;
            store.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            let mut merge = false;
            for (index, parent) in commit.parents().enumerate() {
                merge |= index != 0;
                let depth = paint.depth.saturating_add(1);
                // The first tip encountered claims its entire first-parent
                // chain, even where another tip has a shorter route.
                let priority = if index != 0 {
                    usize::MAX
                } else if paint.depth == 0 {
                    position
                } else {
                    paint.priority
                };
                let next = active.entry(parent).or_insert(Paint { bits: 0, source: paint.source, priority, depth });
                next.bits |= paint.bits;
                if next.depth != 0 && priority < next.priority {
                    next.source = paint.source;
                    next.priority = priority;
                    next.depth = depth;
                }
            }
            let count = paint.bits.count_ones() as usize;
            common |= count == walk_tips.len();
            if columns
                && ((!self.sparse && merge && count == 1 && paint.depth != 0)
                    || (self.topics && count != walk_tips.len() && paint.bits & 1 != 0))
            {
                continue;
            }
            line.clear();
            if columns {
                for i in 0..walk_tips.len() {
                    let ch = if paint.bits & (1 << i) == 0 {
                        b' '
                    } else if merge {
                        b'-'
                    } else if Some(i) == current {
                        b'*'
                    } else {
                        b'+'
                    };
                    self.mark(i, ch, &mut line);
                }
                line.push(b' ');
            }
            if !self.no_name {
                line.push(b'[');
                line.extend_from_slice(self.names.get(paint.source).ok_or_else(|| Error::corrupt("branch index"))?);
                match paint.depth {
                    0 => (),
                    1 => line.push(b'^'),
                    n => write!(line, "~{n}").map_err(output_error)?,
                }
                line.extend_from_slice(b"] ");
            }
            subject(commit.message(), &mut line);
            ctx.line(&line)?;
            if common {
                if self.more == 0 {
                    break;
                }
                self.more -= 1;
            }
        }
        Ok(ExitStatus::Success)
    }
}
fn subject(msg: &[u8], line: &mut Vec<u8>) {
    for (i, s) in msg
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii_end)
        .skip_while(|s| s.is_empty())
        .take_while(|s| !s.is_empty())
        .enumerate()
    {
        if i == 0 {
            line.extend_from_slice(s.strip_prefix(b"[PATCH] ").unwrap_or(s));
        } else {
            line.push(b' ');
            line.extend_from_slice(s);
        }
    }
}
