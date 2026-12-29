//! A no-checkout session lives in the same files and refs as checkout
//! bisection. Plan the next revision before changing any of those files.
use crate::{
    Context, ExitStatus, diff_tree,
    effects::{refs, sequence},
    output_error, pretty, ranges, revision,
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{collections::BTreeMap, ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let args: Vec<_> = args.iter().map(|s| s.as_bytes()).collect();
    match args.as_slice() {
        [b"log"] => {
            let log = file(ctx, "BISECT_LOG")?;
            if log.is_empty() {
                return Err(unsupported());
            }
            ctx.out.write_all(&log).map_err(output_error)?;
            Ok(ExitStatus::Success)
        }
        [b"terms", options @ ..] => terms(ctx, options),
        [b"start" | b"good" | b"bad" | b"reset" | b"next", ..] => match ctx.repo.layout.format {
            Format::Sha1 => step::<Sha1>(ctx, &args),
            Format::Sha256 => step::<Sha256>(ctx, &args),
        },
        _ => Err(unsupported()),
    }
}
fn unsupported() -> Error {
    Error::unsupported("bisect mode, revision set or session state")
}
fn file(ctx: &Context<'_>, name: &str) -> Result<Vec<u8>> {
    ranges::optional(&ctx.repo.layout.git_dir.join(name))
}
fn terms(ctx: &mut Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    if args.len() > 1 {
        return Err(unsupported());
    }
    let raw = file(ctx, "BISECT_TERMS")?;
    if raw.is_empty() {
        eprintln!("error: no terms defined");
        return Ok(ExitStatus::Failure);
    }
    let mut lines = raw.split(|&b| b == b'\n');
    let (Some(bad), Some(good)) = (lines.next(), lines.next()) else {
        return Err(unsupported());
    };
    match args {
        [] => ctx.line(
            &[
                b"Your current terms are '".as_slice(),
                good,
                b"' for the old state\nand '",
                bad,
                b"' for the new state.",
            ]
            .concat(),
        )?,
        [b"--term-good" | b"--term-old"] => ctx.line(good)?,
        [b"--term-bad" | b"--term-new"] => ctx.line(bad)?,
        _ => return Err(unsupported()),
    }
    Ok(ExitStatus::Success)
}

fn describe<H: HashKind>(store: &ObjectStore<H>, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
    let mut raw = Vec::new();
    store.read(&id, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    write!(out, "[{id}] ").map_err(output_error)?;
    let format = pretty::Format { style: b"format:%s".to_vec(), ..Default::default() };
    pretty::Entry { id, commit, raw: &raw, encoding: None, store, minimum: 7, width: None, refs: b"", notes: b"" }
        .render(&format, out)?;
    out.push(b'\n');
    Ok(())
}

fn finish<H: HashKind>(ctx: &mut Context<'_>, store: &ObjectStore<H>, bad: Id<H>, out: &mut Vec<u8>) -> Result<()> {
    let mut raw = Vec::new();
    store.read(&bad, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    let parent = commit.parents().next().ok_or_else(unsupported)?;
    writeln!(out, "{bad} is the first 'bad' commit").map_err(output_error)?;
    let entry = pretty::Entry {
        id: bad,
        commit,
        raw: &raw,
        encoding: None,
        store,
        minimum: 7,
        width: None,
        refs: b"",
        notes: b"",
    };
    entry.render(&pretty::Format::default(), out)?;
    let mut stat = Vec::new();
    let args = [
        OsString::from("--stat"),
        OsString::from(parent.to_string()),
        OsString::from(bad.to_string()),
        OsString::from("--"),
    ];
    diff_tree::capture_diff(ctx, &args, &mut stat)?;
    if !stat.is_empty() {
        out.push(b'\n');
        out.extend_from_slice(&stat);
    }
    Ok(())
}

fn midpoint<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    bad: Id<H>,
    good: &[Id<H>],
) -> Result<(Id<H>, usize)> {
    let mut history = ranges::history(ctx, store)?;
    for &id in good {
        if !history.is_ancestor(id, bad)? {
            return Err(unsupported());
        }
    }
    let ids = history.excluding(&[bad], good, Default::default())?.collect::<Result<Vec<_>>>()?;
    for &id in &ids {
        let pos = history.position(id)?;
        if history.get(pos)?.parents.len() > 1 {
            return Err(unsupported());
        }
    }
    let n = ids.len();
    // On a chain Git picks the first near-half weight while walking
    // forwards from the known-good end, starting at the second commit.
    let weight = if n == 3 { 2 } else { (n / 2).max(1).min(n) };
    Ok((*ids.get(n - weight).ok_or_else(unsupported)?, n))
}
fn progress(n: usize, out: &mut Vec<u8>) -> Result<()> {
    let left = n.saturating_sub((n / 2).max(2)).saturating_sub(1);
    let steps = if n < 3 {
        0
    } else {
        let power = n.ilog2();
        let base = 1usize << power;
        if (n - base).saturating_mul(3) > base { power } else { power - 1 }
    };
    writeln!(
        out,
        "Bisecting: {left} revision{} left to test after this (roughly {steps} step{})",
        if left == 1 { "" } else { "s" },
        if steps == 1 { "" } else { "s" }
    )
    .map_err(output_error)
}

fn step<H: HashKind>(ctx: &mut Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    let (&command, rest) = args.split_first().ok_or_else(unsupported)?;
    let start = command == b"start";
    let refs = refs::store::<H>(ctx)?;
    let head = refs.resolve(RefName::new(b"BISECT_HEAD")?)?.id;
    let original = file(ctx, "BISECT_START")?;
    if start {
        if (ctx.repo.layout.worktree.is_some() && !rest.contains(&b"--no-checkout".as_slice()))
            || !original.is_empty()
            || head.is_some()
        {
            return Err(unsupported());
        }
    } else if head.is_none() || original.is_empty() {
        return Err(unsupported());
    }
    let mut old = BTreeMap::new();
    ranges::ref_pages(&*refs, b"refs/bisect/", |page| {
        for row in page.rows() {
            old.insert(row.name.to_vec(), row.id);
        }
        Ok(())
    })?;
    if command == b"reset" {
        if !rest.is_empty() {
            return Err(unsupported());
        }
        return reset(ctx, &*refs, &old);
    }
    if start && !old.is_empty()
        || !matches!(file(ctx, "BISECT_TERMS")?.as_slice(), b"" | b"bad\ngood\n")
        || !file(ctx, "BISECT_NAMES")?.trim_ascii().is_empty()
        || ctx.repo.layout.git_dir.join("BISECT_FIRST_PARENT").exists()
        || ctx.repo.layout.git_dir.join("BISECT_RESET_WHEN_FOUND").exists()
    {
        return Err(unsupported());
    }
    let mut bad = None;
    let mut good = Vec::new();
    for (name, &id) in &old {
        if name == b"refs/bisect/bad" {
            bad = Some(id);
        } else if name.starts_with(b"refs/bisect/good-") {
            good.push(id);
        } else {
            return Err(unsupported());
        }
    }
    let store = ctx.objects::<H>()?;
    let mut log = if start { Vec::new() } else { file(ctx, "BISECT_LOG")? };
    let mut marks = Vec::new();
    for &name in rest {
        if start && name == b"--no-checkout" {
            continue;
        }
        if name.starts_with(b"-") || command == b"next" || name.iter().any(|&b| matches!(b, b'\'' | b'!' | b'\n')) {
            return Err(unsupported());
        }
        marks.push(ranges::commit(ctx, &store, name).map_err(|_| unsupported())?);
    }
    if command == b"bad" && marks.len() > 1 {
        return Err(unsupported());
    }
    if matches!(command, b"bad" | b"good") && marks.is_empty() {
        marks.push(head.ok_or_else(unsupported)?);
    }
    let mut changes = Vec::new();
    for (i, &id) in marks.iter().enumerate() {
        let term = if (start && i == 0) || command == b"bad" {
            bad = Some(id);
            changes.push((b"refs/bisect/bad".to_vec(), id));
            "bad"
        } else {
            if !good.contains(&id) {
                good.push(id);
                changes.push((format!("refs/bisect/good-{id}").into_bytes(), id));
            }
            "good"
        };
        write!(log, "# {term}: ").map_err(output_error)?;
        describe(&store, id, &mut log)?;
        if !start {
            writeln!(log, "git bisect {term} {id}").map_err(output_error)?;
        }
    }
    if start {
        log.extend_from_slice(b"git bisect start");
        for arg in rest {
            log.extend_from_slice(b" '");
            log.extend_from_slice(arg);
            log.push(b'\'');
        }
        log.push(b'\n');
    }
    let mut out = Vec::new();
    let mut next = None;
    if let Some(id) = bad
        && !good.is_empty()
    {
        let (candidate, count) = midpoint(ctx, &store, id, &good)?;
        if candidate == id {
            finish(ctx, &store, id, &mut out)?;
            log.extend_from_slice(b"# first 'bad' commit: ");
            describe(&store, id, &mut log)?;
        } else {
            progress(count, &mut out)?;
            describe(&store, candidate, &mut out)?;
            next = Some(candidate);
        }
    } else {
        if command == b"next" {
            return Err(unsupported());
        }
        if bad.is_some() {
            out.extend_from_slice(b"status: waiting for 'good' commit(s), 'bad' commit known\n");
        } else if !good.is_empty() {
            writeln!(
                out,
                "status: waiting for 'bad' commit, {} 'good' commit{} known",
                good.len(),
                if good.len() == 1 { "" } else { "s" }
            )
            .map_err(output_error)?;
        } else {
            out.extend_from_slice(b"status: waiting for both 'good' and 'bad' commits\n");
        }
        log.extend_from_slice(b"# ");
        log.extend_from_slice(&out);
    }
    let mut edits = Vec::new();
    for (name, id) in &changes {
        edits.push(Edit {
            name: RefName::new(name)?,
            expected: old.get(name).copied().map_or(Expected::Missing, Expected::Id),
            change: Change::Set(*id),
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    if start {
        let current = revision::head::<H>(&ctx.repo.layout)?;
        let id = current.id.ok_or_else(unsupported)?;
        let mut start_name =
            current.name.strip_prefix(b"refs/heads/").map_or_else(|| id.hex().as_bytes().to_vec(), <[u8]>::to_vec);
        start_name.push(b'\n');
        sequence::state(ctx, "BISECT_START", &start_name)?;
        sequence::state(ctx, "BISECT_NAMES", b"\n")?;
        sequence::operation_head(ctx, &*refs, b"BISECT_HEAD", Some(id))?;
    }
    if !edits.is_empty() {
        // Each mark is a separate transaction, observable as a reftable update index.
        for edit in edits {
            refs::publish(ctx, &*refs, &[edit], false)?;
        }
        sequence::state(ctx, "BISECT_TERMS", b"bad\ngood\n")?;
    }
    sequence::state(ctx, "BISECT_LOG", &log)?;
    if let Some(candidate) = next {
        // Git creates the ancestry sentinel privately, unlike the other state files.
        let dir = &ctx.repo.layout.git_dir;
        fori_core::TempFile::new(dir, 0o600)?.persist(&dir.join("BISECT_ANCESTORS_OK"))?;
        sequence::operation_head(ctx, &*refs, b"BISECT_EXPECTED_REV", Some(candidate))?;
        sequence::operation_head(ctx, &*refs, b"BISECT_HEAD", Some(candidate))?;
    }
    ctx.out.write_all(&out).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
fn reset<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn fori_refs::RefStore<H>,
    old: &BTreeMap<Vec<u8>, Id<H>>,
) -> Result<ExitStatus> {
    let mut edits = Vec::new();
    for (name, &id) in old {
        edits.push(Edit {
            name: RefName::new(name)?,
            expected: Expected::Id(id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    for name in [b"BISECT_HEAD".as_slice(), b"BISECT_EXPECTED_REV"] {
        let name = RefName::new(name)?;
        if let Some(id) = refs.resolve(name)?.id {
            edits.push(Edit {
                name,
                expected: Expected::Id(id),
                change: Change::Delete,
                follow: Follow::NoDeref,
                message: b"",
            });
        }
    }
    refs::publish(ctx, refs, &edits, false)?;
    for name in [
        "BISECT_ANCESTORS_OK",
        "BISECT_LOG",
        "BISECT_NAMES",
        "BISECT_TERMS",
        "BISECT_FIRST_PARENT",
        "BISECT_RESET_WHEN_FOUND",
        "BISECT_START",
    ] {
        let path = ctx.repo.layout.git_dir.join(name);
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(Error::io("remove", path, error));
        }
    }
    Ok(ExitStatus::Success)
}
