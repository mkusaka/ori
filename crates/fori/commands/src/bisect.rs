//! A no-checkout session lives in the same files and refs as checkout
//! bisection. Plan the next revision before changing any of those files.
mod runner;
mod session;
mod skip;
use crate::{
    Context, ExitStatus, diff_tree,
    effects::{refs, sequence},
    output_error, pretty, ranges, revision, switch,
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use skip::Choice;
use std::collections::BTreeSet;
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
        [b"run", command @ ..] => match ctx.repo.layout.format {
            Format::Sha1 => runner::run::<Sha1>(ctx, command),
            Format::Sha256 => runner::run::<Sha256>(ctx, command),
        },
        [_command, ..] => match ctx.repo.layout.format {
            Format::Sha1 => step::<Sha1>(ctx, &args, SessionStep::Manual),
            Format::Sha256 => step::<Sha256>(ctx, &args, SessionStep::Manual),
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

fn finish<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    bad: Id<H>,
    term: &str,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mut raw = Vec::new();
    store.read(&bad, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    let parent = commit.parents().next().ok_or_else(unsupported)?;
    writeln!(out, "{bad} is the first '{term}' commit").map_err(output_error)?;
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
    first_parent: bool,
    skipped: &BTreeSet<Id<H>>,
) -> Result<Choice<H>> {
    let mut history = ranges::history(ctx, store)?;
    for &id in good {
        if !history.is_ancestor(id, bad)? {
            return Err(unsupported());
        }
    }
    let options = fori_history::Options { first_parent, ..Default::default() };
    let ids = history.excluding(&[bad], good, options)?.collect::<Result<Vec<_>>>()?;
    if !first_parent {
        for &id in &ids {
            let pos = history.position(id)?;
            if history.get(pos)?.parents.len() > 1 {
                return Err(unsupported());
            }
        }
    }
    skip::choose(ids, skipped)
}
fn progress(n: usize, reaches: usize, out: &mut Vec<u8>) -> Result<()> {
    let left = n.saturating_sub(reaches).saturating_sub(1);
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

enum SessionStep<'a> {
    Manual,
    Run(&'a mut bool),
}

fn step<H: HashKind>(ctx: &mut Context<'_>, args: &[&[u8]], mode: SessionStep<'_>) -> Result<ExitStatus> {
    let (&command, rest) = args.split_first().ok_or_else(unsupported)?;
    let start = command == b"start";
    let refs = refs::store::<H>(ctx)?;
    let head = refs.resolve(RefName::new(b"BISECT_HEAD")?)?.id;
    let original = file(ctx, "BISECT_START")?;
    if start {
        if !original.is_empty() || head.is_some() {
            return Err(unsupported());
        }
    } else if command != b"reset" && original.is_empty() {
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
        let target = match rest {
            [] => original.trim_ascii_end(),
            [target] => {
                ranges::commit(ctx, &ctx.objects::<H>()?, target)?;
                target
            }
            _ => return Err(unsupported()),
        };
        if head.is_none() && !target.is_empty() {
            let status = switch::bisect(ctx, target, switch::Bisect::Reset)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        return reset(ctx, &*refs, &old);
    }
    let terms = file(ctx, "BISECT_TERMS")?;
    let session = session::Session::parse(command, rest, &terms)?;
    let (bad_term, good_term) = (session.bad, session.good);
    let bad_ref = format!("refs/bisect/{bad_term}").into_bytes();
    let good_prefix = format!("refs/bisect/{good_term}-");
    let first_parent = ctx.repo.layout.git_dir.join("BISECT_FIRST_PARENT").exists();
    let checkout = if start { ctx.repo.layout.worktree.is_some() && !session.no_checkout } else { head.is_none() };
    if start && (!old.is_empty() || !terms.is_empty() || first_parent)
        || !file(ctx, "BISECT_NAMES")?.trim_ascii().is_empty()
        || ctx.repo.layout.git_dir.join("BISECT_RESET_WHEN_FOUND").exists()
    {
        return Err(unsupported());
    }
    let mut bad = None;
    let mut good = Vec::new();
    let mut skipped = BTreeSet::new();
    for (name, &id) in &old {
        if name == &bad_ref {
            bad = Some(id);
        } else if name.starts_with(b"refs/bisect/skip-") {
            skipped.insert(id);
        } else if name.starts_with(good_prefix.as_bytes()) {
            good.push(id);
        } else {
            return Err(unsupported());
        }
    }
    let store = ctx.objects::<H>()?;
    let mut log = if start { Vec::new() } else { file(ctx, "BISECT_LOG")? };
    let mut marks = Vec::new();
    for name in session.revisions {
        if name.starts_with(b"-") || command == b"next" || name.iter().any(|&b| matches!(b, b'\'' | b'!' | b'\n')) {
            return Err(unsupported());
        }
        if command == b"skip" && name.windows(2).any(|w| w == b"..") {
            let mut history = ranges::history(ctx, &store)?;
            let mut range = ranges::Range::default();
            range.add(ctx, &store, &mut history, name)?;
            for id in history.excluding(&range.tips, &range.negative, Default::default())? {
                marks.push(id?);
            }
        } else {
            marks.push(ranges::commit(ctx, &store, name).map_err(|_| unsupported())?);
        }
    }
    if command == bad_term.as_bytes() && marks.len() > 1 {
        return Err(unsupported());
    }
    if !start && command != b"next" && marks.is_empty() {
        let current = if checkout { revision::head::<H>(&ctx.repo.layout)?.id } else { head };
        marks.push(current.ok_or_else(unsupported)?);
    }
    let expected = refs.resolve(RefName::new(b"BISECT_EXPECTED_REV")?)?.id;
    let mut unexpected = None;
    let mut changes = Vec::new();
    for (i, &id) in marks.iter().enumerate() {
        let term = if (start && i == 0) || command == bad_term.as_bytes() {
            bad = Some(id);
            changes.push((bad_ref.clone(), id));
            bad_term
        } else if command == b"skip" {
            if skipped.insert(id) {
                changes.push((format!("refs/bisect/skip-{id}").into_bytes(), id));
            }
            "skip"
        } else {
            if !good.contains(&id) {
                good.push(id);
                changes.push((format!("{good_prefix}{id}").into_bytes(), id));
            }
            good_term
        };
        if !start
            && unexpected.is_none()
            && let Some(prior) = expected.filter(|prior| *prior != id)
        {
            unexpected = Some((changes.len(), prior));
        }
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
    let mut result = ExitStatus::Success;
    if let Some(id) = bad
        && !good.is_empty()
    {
        match midpoint(ctx, &store, id, &good, first_parent || session.first_parent, &skipped)? {
            Choice::Test { candidate, .. } if candidate == id => {
                finish(ctx, &store, id, bad_term, &mut out)?;
                write!(log, "# first '{bad_term}' commit: ").map_err(output_error)?;
                describe(&store, id, &mut log)?;
            }
            Choice::Test { candidate, count, reaches } => {
                progress(count, reaches, &mut out)?;
                describe(&store, candidate, &mut out)?;
                next = Some(candidate);
            }
            Choice::Exhausted { tried, possible } => {
                writeln!(
                    out,
                    "There are only 'skip'ped commits left to test.\nThe first '{bad_term}' commit could be any of:"
                )
                .map_err(output_error)?;
                for rev in tried {
                    writeln!(out, "{rev}").map_err(output_error)?;
                }
                out.extend_from_slice(b"We cannot bisect more!\n");
                log.extend_from_slice(b"# only skipped commits left to test\n");
                for rev in possible {
                    write!(log, "# possible first '{bad_term}' commit: ").map_err(output_error)?;
                    describe(&store, rev, &mut log)?;
                }
                result = ExitStatus::Code(2);
            }
        }
    } else {
        if command == b"next" {
            return Err(unsupported());
        }
        if bad.is_some() {
            writeln!(out, "status: waiting for '{good_term}' commit(s), '{bad_term}' commit known")
                .map_err(output_error)?;
        } else if !good.is_empty() {
            writeln!(
                out,
                "status: waiting for '{bad_term}' commit, {} '{good_term}' commit{} known",
                good.len(),
                if good.len() == 1 { "" } else { "s" }
            )
            .map_err(output_error)?;
        } else {
            writeln!(out, "status: waiting for both '{good_term}' and '{bad_term}' commits").map_err(output_error)?;
        }
        log.extend_from_slice(b"# ");
        log.extend_from_slice(&out);
    }
    if checkout && let Some(candidate) = next {
        let status = switch::bisect(ctx, candidate.hex().as_bytes(), switch::Bisect::Preview)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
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
    if let Some((index, prior)) = unexpected {
        // Git clears the prediction after the first unexpected mark, before
        // publishing any remaining marks in the range.
        edits.insert(
            index,
            Edit {
                name: RefName::new(b"BISECT_EXPECTED_REV")?,
                expected: Expected::Id(prior),
                change: Change::Delete,
                follow: Follow::NoDeref,
                message: b"",
            },
        );
    }
    if start {
        let current = revision::head::<H>(&ctx.repo.layout)?;
        let id = current.id.ok_or_else(unsupported)?;
        let mut start_name =
            current.name.strip_prefix(b"refs/heads/").map_or_else(|| id.hex().as_bytes().to_vec(), <[u8]>::to_vec);
        start_name.push(b'\n');
        sequence::state(ctx, "BISECT_START", &start_name)?;
        if session.first_parent {
            sequence::state(ctx, "BISECT_FIRST_PARENT", b"\n")?;
        }
        sequence::state(ctx, "BISECT_NAMES", b"\n")?;
        if !checkout {
            sequence::operation_head(ctx, &*refs, b"BISECT_HEAD", Some(id))?;
        }
    }
    if !edits.is_empty() {
        // Each mark is a separate transaction, observable as a reftable update index.
        for edit in edits {
            refs::publish(ctx, &*refs, &[edit], false)?;
        }
    }
    if session.write_terms {
        sequence::state(ctx, "BISECT_TERMS", format!("{bad_term}\n{good_term}\n").as_bytes())?;
    }
    sequence::state(ctx, "BISECT_LOG", &log)?;
    if bad.is_some() && !good.is_empty() {
        // Git creates the ancestry sentinel privately, unlike the other state files.
        let dir = &ctx.repo.layout.git_dir;
        let sentinel = dir.join("BISECT_ANCESTORS_OK");
        if !sentinel.exists() || unexpected.is_some() {
            fori_core::TempFile::new(dir, 0o600)?.persist(&sentinel)?;
        }
    }
    if let Some(candidate) = next {
        sequence::operation_head(ctx, &*refs, b"BISECT_EXPECTED_REV", Some(candidate))?;
        if checkout {
            let status = switch::bisect(ctx, candidate.hex().as_bytes(), switch::Bisect::Move).map_err(|err| {
                if matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
                    Error::invalid(format!("checkout changed after bisect preview: {err}"))
                } else {
                    err
                }
            })?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        } else {
            sequence::operation_head(ctx, &*refs, b"BISECT_HEAD", Some(candidate))?;
        }
    }
    if let SessionStep::Run(finished) = mode {
        *finished = next.is_none() && bad.is_some() && !good.is_empty() && result == ExitStatus::Success;
        sequence::state(ctx, "BISECT_RUN", &out)?;
    }
    ctx.out.write_all(&out).map_err(output_error)?;
    Ok(result)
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
        "BISECT_RUN",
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
