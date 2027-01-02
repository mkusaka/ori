use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{History, Peel, Position, Tag, peel};
use fori_repo::Pattern;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options<'a> {
    tags: bool,
    name_only: bool,
    annotate: bool,
    all: bool,
    always: bool,
    no_undefined: bool,
    peel: bool,
    include: Vec<Pattern>,
    exclude: Vec<Pattern>,
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut o = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                o.args.extend(args);
                break;
            }
            b"--tags" => o.tags = true,
            b"--annotate-stdin" => o.annotate = true,
            b"--stdin" => {
                eprintln!(
                    "warning: --stdin is deprecated. Please use --annotate-stdin instead, which is functionally equivalent.\nThis option will be removed in a future release."
                );
                o.annotate = true;
            }
            b"--all" => o.all = true,
            b"--name-only" => o.name_only = true,
            b"--always" => o.always = true,
            b"--no-refs" => o.include.clear(),
            b"--no-exclude" => o.exclude.clear(),
            b"--no-undefined" => o.no_undefined = true,
            b"--undefined" => o.no_undefined = false,
            b"--peel-tag" => o.peel = true,
            _ if arg == b"--refs"
                || arg.starts_with(b"--refs=")
                || arg == b"--exclude"
                || arg.starts_with(b"--exclude=") =>
            {
                let Some(p) =
                    arg.strip_prefix(b"--refs=").or_else(|| arg.strip_prefix(b"--exclude=")).or_else(|| args.next())
                else {
                    return Ok(ExitStatus::Usage);
                };
                let list = if arg.starts_with(b"--refs") { &mut o.include } else { &mut o.exclude };
                list.push(Pattern::new(p, false, false));
            }
            [b'-', ..] => return Err(Error::unsupported("name-rev option")),
            _ => o.args.push(arg),
        }
    }
    if (o.annotate || o.all) && !o.args.is_empty() || o.annotate && o.all {
        return Ok(ExitStatus::Usage);
    }
    if !o.annotate && !o.all && o.args.is_empty() {
        return Ok(ExitStatus::Success);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, o),
        Format::Sha256 => execute::<Sha256>(ctx, o),
    }
}

struct Tip<H: HashKind> {
    object: Id<H>,
    commit: Option<Position>,
    name: Vec<u8>,
    annotated: bool,
    tag: bool,
    date: u64,
}

// Git builtin/name-rev.c weighs a merge hop like a long first-parent chain.
const MERGE: u64 = 65535;
#[derive(Clone, Copy)]
struct Route {
    tip: usize,
    hops: usize,
    distance: u64,
    merge: Option<usize>,
}
impl Route {
    fn cost(self) -> u64 {
        self.distance.saturating_add(if self.hops == 0 { 0 } else { MERGE })
    }
}
struct Hop {
    previous: Option<usize>,
    first: usize,
    parent: usize,
}

fn trace<H: HashKind>(
    history: &mut History<'_, H>,
    tips: &[Tip<H>],
    merges: &mut Vec<Hop>,
    cutoff: (u64, u64),
) -> Result<HashMap<Position, Route>> {
    let mut names = HashMap::<Position, Route>::new();
    let mut stack = Vec::new();
    for (i, tip) in tips.iter().enumerate() {
        let Some(start) = tip.commit else { continue };
        stack.push((start, Route { tip: i, hops: 0, distance: 0, merge: None }));
        while let Some((pos, route)) = stack.pop() {
            if let Some(old) = names.get(&pos) {
                let prev = tips.get(old.tip).ok_or_else(invalid)?;
                if prev.tag && !tip.tag || prev.tag == tip.tag && old.cost() <= route.cost() {
                    continue;
                }
            }
            let parsed = history.get(pos)?;
            let (date, generation) = cutoff;
            if if generation == u64::MAX { parsed.time < date } else { parsed.generation < generation } {
                continue;
            }
            names.insert(pos, route);
            for (index, &parent) in parsed.parents.iter().enumerate().rev() {
                let next = if index == 0 {
                    Route { hops: route.hops.saturating_add(1), distance: route.distance.saturating_add(1), ..route }
                } else {
                    let key = merges.len();
                    merges.push(Hop { previous: route.merge, first: route.hops, parent: index.saturating_add(1) });
                    Route { hops: 0, distance: route.distance.saturating_add(MERGE), merge: Some(key), ..route }
                };
                stack.push((parent, next));
            }
        }
    }
    Ok(names)
}
fn invalid() -> Error {
    Error::corrupt("invalid symbolic revision route")
}

fn render<H: HashKind>(out: &mut Vec<u8>, route: Route, tips: &[Tip<H>], merges: &[Hop]) -> Result<()> {
    let tip = tips.get(route.tip).ok_or_else(invalid)?;
    out.extend_from_slice(&tip.name);
    if tip.annotated && route.merge.is_none() && route.hops == 0 {
        out.extend_from_slice(b"^0");
    }
    let mut chain = Vec::new();
    let mut key = route.merge;
    while let Some(i) = key {
        let hop = merges.get(i).ok_or_else(invalid)?;
        chain.push(hop);
        key = hop.previous;
    }
    for hop in chain.into_iter().rev() {
        if hop.first > 0 {
            write!(out, "~{}", hop.first).map_err(output_error)?;
        }
        write!(out, "^{}", hop.parent).map_err(output_error)?;
    }
    if route.hops > 0 {
        write!(out, "~{}", route.hops).map_err(output_error)?;
    }
    Ok(())
}

fn matches(pattern: &Pattern, reference: &[u8]) -> Option<bool> {
    if pattern.matches(reference) {
        return Some(false);
    }
    let mut suffix = reference;
    while let Some(i) = suffix.iter().position(|&b| b == b'/') {
        suffix = suffix.get(i.saturating_add(1)..)?;
        if pattern.matches(suffix) {
            return Some(true);
        }
    }
    None
}

// Only contiguous, full-width lowercase hex words are candidates. Carry
// one partial word between reads, not an arbitrarily long input line.
fn annotate<H: HashKind>(
    out: &mut dyn Write,
    only: bool,
    mut describe: impl FnMut(Id<H>, &mut Vec<u8>) -> Result<()>,
) -> Result<()> {
    let width = Id::<H>::null().hex().as_bytes().len();
    let mut input = std::io::stdin().lock();
    let mut word = Vec::with_capacity(width);
    let mut long = false;
    let mut pending_cr = false;
    let mut unterminated = false;
    let mut truncated = false;
    let mut name = Vec::new();
    let mut output = Vec::new();
    loop {
        let bytes = input.fill_buf().map_err(|e| Error::io("read", "stdin", e))?;
        output.clear();
        for byte in bytes.iter().copied().map(Some).chain(bytes.is_empty().then_some(None)) {
            // Git reads CRLF-normalized lines, then passes a C string to
            // the annotator. Keep only the undecided suffix across reads.
            if truncated {
                truncated = byte != Some(b'\n');
                continue;
            }
            if pending_cr && byte != Some(b'\n') {
                output.push(b'\r');
            }
            pending_cr = byte == Some(b'\r');
            if let Some(c) = byte {
                unterminated = c != b'\n';
            }
            if let Some(c @ (b'0'..=b'9' | b'a'..=b'f')) = byte {
                if word.len() == width {
                    output.append(&mut word);
                    long = true;
                }
                if long {
                    output.push(c);
                } else {
                    word.push(c);
                }
                continue;
            }
            long = false;
            name.clear();
            if word.len() == width
                && let Some(id) = Id::from_hex(&word)
            {
                describe(id, &mut name)?;
            }
            if name.is_empty() || !only {
                output.extend_from_slice(&word);
            }
            if !name.is_empty() {
                if !only {
                    output.extend_from_slice(b" (");
                }
                output.extend_from_slice(&name);
                if !only {
                    output.push(b')');
                }
            }
            word.clear();
            match byte {
                Some(0) => {
                    truncated = true;
                    unterminated = false;
                }
                Some(b'\r') => (),
                Some(c) => output.push(c),
                None if unterminated => output.push(b'\n'),
                None => (),
            }
        }
        out.write_all(&output).map_err(output_error)?;
        let n = bytes.len();
        if n == 0 {
            return Ok(());
        }
        input.consume(n);
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, o: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let mut tips = Vec::new();
    let mut buf = Vec::new();
    ranges::ref_pages(refs.as_ref(), if o.tags { b"refs/tags/" } else { b"refs/" }, |page| {
        for row in page.rows() {
            if o.exclude.iter().any(|p| matches(p, row.name).is_some()) {
                continue;
            }
            let matched = o.include.iter().filter_map(|p| matches(p, row.name)).max();
            if !o.include.is_empty() && matched.is_none() {
                continue;
            }
            let short = o.tags && o.name_only || matched == Some(true);
            let tag = row.name.starts_with(b"refs/tags/");
            let name = row
                .name
                .strip_prefix(b"refs/heads/")
                .or_else(|| {
                    if short {
                        row.name.strip_prefix(b"refs/tags/").or_else(|| row.name.strip_prefix(b"refs/remotes/"))
                    } else {
                        None
                    }
                })
                .or_else(|| row.name.strip_prefix(b"refs/"))
                .unwrap_or(row.name);
            let (id, kind) = peel(&store, row.id, Peel::Tags, &mut buf)?;
            let commit = if kind == ObjectKind::Commit { Some(history.position(id)?) } else { None };
            let annotated = row.id != id;
            let date = if annotated {
                store.read(&row.id, &mut buf)?;
                Tag::<H>::parse(&buf)?.time
            } else if let Some(pos) = commit {
                history.get(pos)?.time
            } else {
                u64::MAX
            };
            tips.push(Tip { object: row.id, commit, name: name.to_vec(), annotated, tag, date });
        }
        Ok(())
    })?;
    tips.sort_by_key(|t| (!t.tag, t.date));
    let mut merges = Vec::new();
    let mut requested = Vec::new();
    let mut cutoff = (0, u64::MAX);
    if !o.all && !o.annotate {
        cutoff.0 = u64::MAX;
        for arg in o.args {
            let (spec, path) = revision::split_path(arg);
            if path.is_none()
                && (spec.ends_with(b"^!")
                    || spec.ends_with(b"^@")
                    || spec.ends_with(b"^-")
                    || spec.iter().rposition(|b| !b.is_ascii_digit()).is_some_and(|end| spec[..=end].ends_with(b"^-")))
            {
                eprintln!("Could not get sha1 for {}. Skipping.", String::from_utf8_lossy(arg));
                continue;
            }
            let rev = match revision::resolve::<H>(ctx, arg) {
                Ok(rev) => rev,
                Err(e)
                    if revision::unresolved_operand(&e)
                        || matches!(e.reason(), fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_)) =>
                {
                    eprintln!("Could not get sha1 for {}. Skipping.", String::from_utf8_lossy(arg));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let kind = match store.header(&rev.id) {
                Ok((kind, _)) => kind,
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                    eprintln!("Could not get object for {}. Skipping.", String::from_utf8_lossy(arg));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let peeled =
                if kind == ObjectKind::Tag { peel(&store, rev.id, Peel::Tags, &mut buf)? } else { (rev.id, kind) };
            if peeled.1 == ObjectKind::Commit {
                let pos = history.position(peeled.0)?;
                let row = history.get(pos)?;
                cutoff.0 = cutoff.0.min(row.time);
                cutoff.1 = cutoff.1.min(row.generation);
            } else if o.peel {
                continue;
            }
            let (id, kind) = if o.peel { peeled } else { (rev.id, kind) };
            requested.push((arg, id, kind));
        }
        // Git tolerates one day of clock skew when generations are unavailable.
        cutoff.0 = cutoff.0.saturating_sub(86_400);
    }
    let names = trace(&mut history, &tips, &mut merges, cutoff)?;
    if o.annotate {
        let mut exact = HashMap::new();
        for tip in &tips {
            exact.entry(tip.object).or_insert(tip.name.as_slice());
        }
        annotate::<H>(ctx.out, o.name_only, |id, out| {
            if let Some(route) = history.known_position(id).and_then(|p| names.get(&p)) {
                render(out, *route, &tips, &merges)?;
            } else if let Some(name) = exact.get(&id) {
                out.extend_from_slice(name);
            }
            Ok(())
        })?;
        return Ok(ExitStatus::Success);
    }
    let mut line = Vec::new();
    if o.all {
        // Git walks hash slots; use a stable order for this unordered listing.
        let mut rows =
            names.into_iter().map(|(pos, route)| Ok((history.id(pos)?, route))).collect::<Result<Vec<_>>>()?;
        rows.sort_unstable_by_key(|row| row.0);
        for (id, route) in rows {
            line.clear();
            if !o.name_only {
                write!(line, "{id} ").map_err(output_error)?;
            }
            render(&mut line, route, &tips, &merges)?;
            ctx.line(&line)?;
        }
        return Ok(ExitStatus::Success);
    }
    for (arg, id, kind) in requested {
        line.clear();
        if !o.name_only {
            line.extend_from_slice(arg);
            line.push(b' ');
        }
        if kind == ObjectKind::Commit
            && let Some(route) = names.get(&history.position(id)?)
        {
            render(&mut line, *route, &tips, &merges)?;
        } else if let Some(tip) = tips.iter().find(|t| t.object == id) {
            line.extend_from_slice(&tip.name);
        } else if !o.no_undefined {
            line.extend_from_slice(b"undefined");
        } else if o.always {
            line.extend_from_slice(revision::abbreviated(
                &store,
                id,
                &id.hex(),
                revision::minimum(&ctx.repo.config, &store)?,
            )?);
        } else {
            ctx.out.write_all(&line).map_err(output_error)?;
            return Err(Error::invalid(format!("cannot describe '{id}'")));
        }
        ctx.line(&line)?;
    }
    Ok(ExitStatus::Success)
}
