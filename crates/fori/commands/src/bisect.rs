//! A no-checkout session lives in the same files and refs as checkout
//! bisection. Plan the next revision before changing any of those files.
mod replay;
mod runner;
mod session;
mod skip;
mod view;
pub(crate) mod weights;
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
    if let Some((cmd, rest)) = args.split_first()
        && matches!(cmd.as_bytes(), b"visualize" | b"view")
    {
        return match ctx.repo.layout.format {
            Format::Sha1 => view::show::<Sha1>(ctx, rest),
            Format::Sha256 => view::show::<Sha256>(ctx, rest),
        };
    }
    let args: Vec<_> = args.iter().map(|s| s.as_bytes()).collect();
    match args.as_slice() {
        [b"reset", _, _, ..] => {
            option_error(Error::invalid("'git bisect reset' requires either no argument or a commit"))
        }
        [b"terms", _, _, ..] => option_error(Error::invalid("'git bisect terms' requires 0 or 1 argument")),
        [b"next", _, ..] => option_error(Error::invalid("'git bisect next' requires 0 arguments")),
        [cmd, ..] if cmd.starts_with(b"--") => {
            eprintln!("error: unknown option `{}'", String::from_utf8_lossy(cmd.strip_prefix(b"--").unwrap_or(cmd)));
            eprintln!("{}\n", crate::help::reserved_usage(b"bisect").ok_or_else(unsupported)?);
            Ok(ExitStatus::Usage)
        }
        [b"replay"] => option_error(Error::invalid("no logfile given")),
        [b"replay", filename] => match ctx.repo.layout.format {
            Format::Sha1 => replay::replay::<Sha1>(ctx, filename),
            Format::Sha256 => replay::replay::<Sha256>(ctx, filename),
        },
        [b"log", ..] => {
            let log = file(ctx, "BISECT_LOG")?;
            if log.is_empty() {
                return option_error(Error::invalid("We are not bisecting."));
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
    let mut format = pretty::Format { use_map: ctx.repo.config.boolean("log.mailmap", true)?, ..Default::default() };
    if format.use_map {
        format.map.load_once(ctx)?;
    }
    entry.render(&format, out)?;
    let mut stat = Vec::new();
    let args = [
        OsString::from("--stat"),
        OsString::from("--summary"),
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
    let mut listing = crate::rev_list::Listing::default();
    listing.walk.first_parent = first_parent;
    select(ctx, store, bad, good, listing, skipped, false)
}

fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    bad: Id<H>,
    good: &[Id<H>],
    mut listing: crate::rev_list::Listing<'_>,
    skipped: &BTreeSet<Id<H>>,
    checked: bool,
) -> Result<Choice<H>> {
    let index = listing.attribute_index(ctx)?;
    let mut history = ranges::history(ctx, store)?;
    for &id in if checked { &[] } else { good } {
        if !history.is_ancestor(id, bad)? {
            for base in history.merge_bases(bad, good)? {
                if base == bad {
                    return Ok(Choice::InvalidBounds);
                }
                if good.contains(&base) {
                    continue;
                }
                if skipped.contains(&base) {
                    eprintln!("warning: the merge base {base} must be skipped. We continue anyway.");
                } else {
                    return Ok(Choice::MergeBase(base));
                }
            }
            break;
        }
    }
    listing.filter_log(&mut history, store, &ctx.repo, index.as_ref())?;
    let first_parent = listing.walk.first_parent;
    let limited = listing.has_paths();
    listing.walk.rewrite_parents = limited;
    let (ids, edges) = weights::walk(&mut history, &[bad], good, listing.walk)?;
    if limited && ids.is_empty() {
        return Ok(Choice::NoPaths);
    }
    let mut weights = None;
    if !first_parent {
        for &id in &ids {
            let pos = history.position(id)?;
            if edges.parents.get(&pos).map_or(history.get(pos)?.parents.len(), |(parents, _)| parents.len()) > 1 {
                weights = Some(weights::measure(&mut history, &ids, false, &edges)?);
                break;
            }
        }
    }
    let hidden_parent = ids
        .last()
        .and_then(|&id| history.known_position(id))
        .and_then(|pos| edges.parents.get(&pos))
        .is_some_and(|&(_, hidden)| hidden);
    skip::choose(ids, skipped, weights, hidden_parent)
}
fn progress(n: usize, reaches: usize, out: &mut Vec<u8>) -> Result<()> {
    let left = n.saturating_sub(reaches).saturating_sub(1);
    let steps = weights::steps(n);
    writeln!(
        out,
        "Bisecting: {left} revision{} left to test after this (roughly {steps} step{})",
        if left == 1 { "" } else { "s" },
        if steps == 1 { "" } else { "s" }
    )
    .map_err(output_error)
}

fn option_error(err: Error) -> Result<ExitStatus> {
    if matches!(err.reason(), fori_core::Reason::Invalid(_)) {
        eprintln!("error: {err}");
        Ok(ExitStatus::Failure)
    } else {
        Err(err)
    }
}

fn incompatible_reset() -> Result<ExitStatus> {
    option_error(Error::invalid("options '--reset-when-found' and '--no-checkout' cannot be used together"))
}

enum SessionStep<'a> {
    Manual,
    Automatic,
    Replay,
    Run(&'a mut bool),
}

fn step<H: HashKind>(ctx: &mut Context<'_>, args: &[&[u8]], mode: SessionStep<'_>) -> Result<ExitStatus> {
    let (&command, rest) = args.split_first().ok_or_else(unsupported)?;
    let start = command == b"start";
    let replaying = matches!(mode, SessionStep::Replay);
    let refs = refs::store::<H>(ctx)?;
    let head = refs.resolve(RefName::new(b"BISECT_HEAD")?)?.id;
    let original = file(ctx, "BISECT_START")?;
    let restart = start && !original.is_empty();
    if !start && command != b"reset" && original.is_empty() {
        return Err(unsupported());
    }
    let mut old = BTreeMap::new();
    ranges::ref_pages(&*refs, b"refs/bisect/", |page| {
        if start && !restart && page.broken().next().is_some() {
            return Err(unsupported());
        }
        for row in page.rows() {
            if start && !restart && row.symbolic.is_some() {
                return Err(unsupported());
            }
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
            let phase =
                if matches!(mode, SessionStep::Automatic) { switch::Bisect::QuietReset } else { switch::Bisect::Reset };
            let status = switch::bisect(ctx, target, phase)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        return reset(ctx, &*refs, &old);
    }
    let terms = file(ctx, "BISECT_TERMS")?;
    let separator = start && rest.contains(&b"--".as_slice());
    let store = ctx.objects::<H>()?;
    let mut marks = Vec::new();
    let fatal = |err: &Error| {
        matches!(err.reason(), fori_core::Reason::Invalid(msg)
        if msg.starts_with("no upstream configured") || msg.starts_with("relative path syntax"))
    };
    let session = match session::Session::parse(command, rest, &terms, |arg| {
        if arg.is_empty() {
            return Ok(false);
        }
        let spelled;
        let name = if revision::split_path(arg).1.is_some() {
            spelled = [arg, b"^{commit}"].concat();
            &spelled
        } else {
            arg
        };
        match ranges::commit(ctx, &store, name) {
            Ok(id) => {
                marks.push(id);
                Ok(true)
            }
            Err(err)
                if matches!(err.reason(), fori_core::Reason::Invalid(_)) && !fatal(&err)
                    || matches!(err.reason(), fori_core::Reason::Unsupported(msg) if msg == "revision suffix") =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }) {
        Ok(session) => session,
        Err(err) if !start && matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
            eprintln!("error: {err}");
            eprintln!("{}\n", crate::help::reserved_usage(b"bisect").ok_or_else(unsupported)?);
            return Ok(ExitStatus::Usage);
        }
        Err(err) if fatal(&err) => return Err(err),
        Err(err) => return option_error(err),
    };
    let paths = &rest[session.paths..];
    if separator
        && let [first, ..] = paths
        && *first != b"--"
    {
        return Err(Error::invalid(format!(
            "'{}' does not appear to be a valid revision",
            String::from_utf8_lossy(first)
        )));
    }
    let (bad_term, good_term) = (session.bad, session.good);
    let bad_ref = format!("refs/bisect/{bad_term}").into_bytes();
    let good_prefix = format!("refs/bisect/{good_term}-");
    let first_parent = !restart && ctx.repo.layout.git_dir.join("BISECT_FIRST_PARENT").exists();
    let checkout = if start { ctx.repo.layout.worktree.is_some() && !session.no_checkout } else { head.is_none() };
    if start && revision::head::<H>(&ctx.repo.layout)?.id.is_none() {
        return option_error(Error::invalid("bad HEAD - strange symbolic ref"));
    }
    let saved_reset = file(ctx, "BISECT_RESET_WHEN_FOUND")?;
    let auto = if start || saved_reset.is_empty() {
        session.reset
    } else {
        Some(session::Reset::parse(saved_reset.trim_ascii())?)
    };
    if auto.is_some() && !checkout {
        return incompatible_reset();
    }
    let previous_names = file(ctx, "BISECT_NAMES")?;
    let stale = start && !restart && !old.is_empty();
    if stale && (!checkout || !session.revisions.is_empty() || !matches!(mode, SessionStep::Manual))
        || start
            && !restart
            && (!terms.is_empty() || first_parent || !saved_reset.is_empty() || !previous_names.trim_ascii().is_empty())
        || start && head.is_some() && (!restart || checkout)
        || restart && replaying
    {
        return Err(unsupported());
    }
    let mut bad = None;
    let mut good = Vec::new();
    let mut skipped = BTreeSet::new();
    for (name, &id) in old.iter().filter(|_| !start) {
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
    let mut log = if start { Vec::new() } else { file(ctx, "BISECT_LOG")? };
    for &name in session.revisions.iter().filter(|_| !start) {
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
            match ranges::commit(ctx, &store, name) {
                Ok(id) => marks.push(id),
                Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                    let text = String::from_utf8_lossy(name);
                    return option_error(Error::invalid(format!("Bad rev input: {text}")));
                }
                Err(err) => return Err(err),
            }
        }
    }
    if command == bad_term.as_bytes() && marks.len() > 1 {
        return option_error(Error::invalid(format!("'git bisect {bad_term}' can take only one argument.")));
    }
    if !start && command != b"next" && marks.is_empty() {
        let current = if checkout { revision::head::<H>(&ctx.repo.layout)?.id } else { head };
        marks.push(current.ok_or_else(unsupported)?);
    }
    let mut names = Vec::new();
    if start {
        if paths.len() > 1 {
            names.push(b' ');
            names.extend(runner::quoted(paths));
        }
        names.push(b'\n');
    } else {
        names = previous_names;
    }
    let saved = replay::unquote(names.trim_ascii())?;
    let saved = match saved.as_slice() {
        [first, tail @ ..] if first == b"--" => tail,
        all => all,
    };
    let expected = if restart { None } else { refs.resolve(RefName::new(b"BISECT_EXPECTED_REV")?)?.id };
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
            && !replaying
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
        if !rest.is_empty() {
            log.push(b' ');
            log.extend(runner::quoted(rest));
        }
        log.push(b'\n');
    }
    let mut out = Vec::new();
    let mut next = None;
    let mut result = ExitStatus::Success;
    let mut ancestors_checked = true;
    if replaying {
        // A replay records all marks first and selects a revision only once.
    } else if let Some(id) = bad
        && (!good.is_empty() || command == b"next")
    {
        if good.is_empty() {
            use std::io::IsTerminal;
            if std::io::stdin().is_terminal() {
                return Err(unsupported());
            }
            eprintln!("warning: bisecting only with a {bad_term} commit");
        }
        // Only the predicted revision preserves Git's ancestry proof. A
        // manual mark off the chosen path invalidates it before selection.
        let checked = !start && unexpected.is_none() && ctx.repo.layout.git_dir.join("BISECT_ANCESTORS_OK").is_file();
        let mut path_args = vec![OsString::from("--")];
        path_args.extend(saved.iter().map(|p| std::ffi::OsStr::from_bytes(p).to_owned()));
        let mut listing = crate::rev_list::Listing::parse_log(ctx, &path_args, true)?;
        listing.walk.first_parent = first_parent || session.first_parent;
        match select(ctx, &store, id, &good, listing, &skipped, checked)? {
            Choice::NoPaths => {
                eprintln!("No testable commit found.\nMaybe you started with bad path arguments?");
                result = ExitStatus::Code(4);
            }
            Choice::MergeBase(base) => {
                ancestors_checked = false;
                out.extend_from_slice(b"Bisecting: a merge base must be tested\n");
                describe(&store, base, &mut out)?;
                next = Some(base);
            }
            Choice::InvalidBounds => {
                ancestors_checked = false;
                if expected == Some(id) && unexpected.is_none() {
                    let other = good.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
                    eprintln!(
                        "The merge base {id} is {bad_term}.\nThis means the bug has been fixed between {id} and [{other}]."
                    );
                    result = ExitStatus::Code(3);
                } else {
                    eprintln!(
                        "Some '{good_term}' revs are not ancestors of the '{bad_term}' rev.\ngit bisect cannot work properly in this case.\nMaybe you mistook '{good_term}' and '{bad_term}' revs?"
                    );
                    result = ExitStatus::Failure;
                }
            }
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
            return option_error(Error::invalid("You need to give me at least one bad|new and good|old revision."));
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
    // A malformed revision leaves the existing session intact.
    if restart {
        if checkout {
            let status = switch::bisect(ctx, original.trim_ascii_end(), switch::Bisect::Reset)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        } else {
            // A partial --no-checkout start can have BISECT_START but no BISECT_HEAD.
            let current = revision::head::<H>(&ctx.repo.layout)?;
            let id = current.id.ok_or_else(unsupported)?.hex();
            if original.trim_ascii_end() != current.name.strip_prefix(b"refs/heads/").unwrap_or(id.as_bytes()) {
                return Err(unsupported());
            }
        }
        reset(ctx, &*refs, &old)?;
        old.clear();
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
        let mut files: Vec<(&str, &[u8])> = vec![("BISECT_START", &start_name)];
        if session.first_parent {
            files.push(("BISECT_FIRST_PARENT", b"\n"));
        }
        if let Some(auto) = auto {
            files.push(("BISECT_RESET_WHEN_FOUND", auto.contents()));
        }
        files.push(("BISECT_NAMES", &names));
        if stale {
            let terms = format!("{bad_term}\n{good_term}\n");
            if session.write_terms {
                files.push(("BISECT_TERMS", terms.as_bytes()));
            }
            files.push(("BISECT_LOG", &log));
            // No new marks or checkout: guard every state file before removing stale refs.
            sequence::fresh_bisect(ctx, &files, || clear_stale(ctx, &*refs, &old))?;
            ctx.out.write_all(&out).map_err(output_error)?;
            return Ok(result);
        }
        for (name, data) in files {
            sequence::state(ctx, name, data)?;
        }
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
    // Git writes the initial marks before auto-next detects bad bounds or an
    // empty walk. The cleanup transaction is visible to hooks and reftable.
    if start && matches!(result, ExitStatus::Failure | ExitStatus::Code(3 | 4)) {
        reset(ctx, &*refs, &changes.into_iter().collect())?;
        return Ok(result);
    }
    if !replaying && bad.is_some() && !good.is_empty() {
        if ancestors_checked {
            sequence::bisect_checked(ctx, unexpected.is_some())?;
        } else if unexpected.is_some() {
            sequence::discard(ctx, "BISECT_ANCESTORS_OK")?;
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
    let found = next.is_none() && bad.is_some() && !good.is_empty() && result == ExitStatus::Success;
    if let SessionStep::Run(finished) = mode {
        *finished = found;
        sequence::state(ctx, "BISECT_RUN", &out)?;
    }
    ctx.out.write_all(&out).map_err(output_error)?;
    if found && let Some(auto) = auto {
        // Reopen the reference store: the found ref may have changed in this step.
        drop(refs);
        let args: &[&[u8]] = match auto {
            session::Reset::Original => &[b"reset"],
            session::Reset::Found => &[b"reset", &bad_ref],
        };
        return step::<H>(ctx, args, SessionStep::Automatic).map_err(|err| match err.reason() {
            fori_core::Reason::Unsupported(_) => Error::invalid(format!("automatic bisect reset failed: {err}")),
            _ => err,
        });
    }
    Ok(result)
}
fn clear_stale<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn fori_refs::RefStore<H>,
    old: &BTreeMap<Vec<u8>, Id<H>>,
) -> Result<()> {
    let mut edits = Vec::new();
    for (name, &id) in old {
        edits.push(Edit {
            name: RefName::new(name)?,
            expected: Expected::Direct(id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"bisect: remove",
        });
    }
    for name in [b"BISECT_HEAD".as_slice(), b"BISECT_EXPECTED_REV"] {
        edits.push(Edit {
            name: RefName::new(name)?,
            expected: Expected::Missing,
            change: Change::Verify,
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    refs::publish(ctx, refs, &edits, false)?;
    // A committed hook can add marks; never adopt them into the new session.
    let current = refs::store::<H>(ctx)?;
    for name in [b"BISECT_HEAD".as_slice(), b"BISECT_EXPECTED_REV"] {
        if current.read(RefName::new(name)?)?.is_some() {
            return Err(Error::invalid("bisect references changed during start"));
        }
    }
    ranges::ref_pages(&*current, b"refs/bisect/", |page| {
        if page.rows().next().is_some() || page.broken().next().is_some() {
            return Err(Error::invalid("bisect references changed during start"));
        }
        Ok(())
    })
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
    sequence::reset_bisect(ctx)?;
    Ok(ExitStatus::Success)
}
