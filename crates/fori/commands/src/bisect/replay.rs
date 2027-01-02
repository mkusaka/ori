//! Only replay the records emitted by bisect. Log contents never become
//! shell commands; validate the complete session before removing old state.
use super::{
    BTreeMap, BTreeSet, Context, Error, ExitStatus, HashKind, Id, Result, SessionStep, midpoint, ranges, refs, reset,
    session, step, unsupported,
};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

pub(super) fn unquote(mut line: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    while !line.is_empty() {
        let mut word = Vec::new();
        loop {
            let rest = line.strip_prefix(b"'").ok_or_else(unsupported)?;
            let mut parts = rest.splitn(2, |&b| b == b'\'');
            word.extend_from_slice(parts.next().unwrap_or_default());
            line = parts.next().ok_or_else(unsupported)?;
            match line {
                [b'\\', byte @ (b'\'' | b'!'), tail @ ..] => {
                    word.push(*byte);
                    line = tail;
                }
                [] | [b' ' | b'\t', ..] => break,
                _ => return Err(unsupported()),
            }
        }
        words.push(word);
        line = line.trim_ascii_start();
    }
    Ok(words)
}

fn records(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    data.split(|&b| b == b'\n').filter_map(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let cmd = line.strip_prefix(b"git bisect ").or_else(|| line.strip_prefix(b"git-bisect "))?;
        let mut words = cmd.trim_ascii_start().splitn(2, u8::is_ascii_whitespace);
        Some((words.next()?, words.next().unwrap_or_default().trim_ascii_start()))
    })
}

pub(super) fn replay<H: HashKind>(ctx: &mut Context<'_>, filename: &[u8]) -> Result<ExitStatus> {
    let path = ctx.cwd.join(OsStr::from_bytes(filename));
    let data = ranges::optional(&path)?;
    if data.is_empty() {
        eprintln!("error: cannot read file '{}' for replaying", String::from_utf8_lossy(filename));
        return Ok(ExitStatus::Failure);
    }
    let mut lines = records(&data);
    let Some((b"start", raw)) = lines.next() else { return Err(unsupported()) };
    let words = unquote(raw)?;
    let mut args = vec![b"start".as_slice()];
    args.extend(words.iter().map(Vec::as_slice));
    let start_args = &args[1..];
    let start = session::Session::parse(b"start", start_args, b"", |_| Ok(true))?;
    if start.reset.is_some() || !matches!(&start_args[start.paths..], [] | [b"--"]) {
        return Err(unsupported());
    }
    let mut terms = if start.write_terms { format!("{}\n{}\n", start.bad, start.good) } else { String::new() };
    let store = ctx.objects::<H>()?;
    let mut initial = start.revisions.iter().map(|rev| ranges::commit(ctx, &store, rev));
    let mut bad = initial.next().transpose()?;
    let mut good = initial.collect::<Result<Vec<_>>>()?;
    let mut skipped = BTreeSet::new();
    if let Some(id) = bad
        && !good.is_empty()
    {
        midpoint(ctx, &store, id, &good, start.first_parent, &skipped)?;
    }
    let mut marks = Vec::new();
    for (term, hash) in lines {
        let parsed = session::Session::parse(term, &[], terms.as_bytes(), |_| Ok(false))?;
        let id = Id::<H>::from_hex(hash).ok_or_else(unsupported)?;
        if ranges::commit(ctx, &store, hash)? != id {
            return Err(unsupported());
        }
        if term == parsed.bad.as_bytes() {
            bad = Some(id);
        } else if term == parsed.good.as_bytes() {
            good.push(id);
        } else if term == b"skip" {
            skipped.insert(id);
        } else {
            return Err(unsupported());
        }
        if parsed.write_terms {
            terms = format!("{}\n{}\n", parsed.bad, parsed.good);
        }
        marks.push([term, hash]);
    }
    let id = bad.ok_or_else(unsupported)?;
    if good.is_empty() {
        return Err(unsupported());
    }
    midpoint(ctx, &store, id, &good, start.first_parent, &skipped)?;
    let refs = refs::store::<H>(ctx)?;
    let mut old = BTreeMap::new();
    ranges::ref_pages(&*refs, b"refs/bisect/", |page| {
        old.extend(page.rows().map(|row| (row.name.to_vec(), row.id)));
        Ok(())
    })?;
    reset(ctx, &*refs, &old)?;
    drop(refs);
    let resumed = |err: Error| match err.reason() {
        fori_core::Reason::Unsupported(_) => Error::invalid(format!("cannot resume bisect replay: {err}")),
        _ => err,
    };
    let status = step::<H>(ctx, &args, SessionStep::Manual).map_err(resumed)?;
    if status != ExitStatus::Success {
        return Ok(status);
    }
    for mark in marks {
        let status = step::<H>(ctx, &mark, SessionStep::Replay).map_err(resumed)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    step::<H>(ctx, &[b"next"], SessionStep::Manual).map_err(resumed)
}

#[test]
fn replay_is_data() {
    assert_eq!(unquote(br#"'a b' 'c'\''d' 'x'\!'y'"#).unwrap(), [b"a b", b"c'd", b"x!y"]);
    assert!(unquote(b"'a'; extra").is_err());
    assert!(unquote(b"'unfinished").is_err());
}
