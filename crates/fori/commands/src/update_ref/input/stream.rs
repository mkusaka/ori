use super::{Change, Context, Edit, Error, ExitStatus, Expected, HashKind, Id, Options, Result, extra, parse};
use crate::effects::{hooks::Hook, refs};
use std::io::{self, BufRead, Write};

// Keep the original terminator for diagnostics quoting the input line.
fn record(input: &mut impl BufRead, end: u8, data: &mut Vec<u8>) -> Result<Option<&'static str>> {
    data.clear();
    let len = input.read_until(end, data).map_err(|e| Error::io("read", "stdin", e))?;
    if len == 0 {
        return Ok(None);
    }
    let terminated = data.last() == Some(&end);
    if terminated {
        data.pop();
    } else if end == b'\n' && !data.contains(&b' ') {
        // A truncated commit must not release a prepared transaction as successful.
        return Err(Error::invalid(format!("unknown command: {}", String::from_utf8_lossy(data))));
    }
    Ok(Some(if terminated && end == b'\n' { "\n" } else { "" }))
}

fn reply(out: &mut impl Write, command: &str) -> Result<()> {
    writeln!(out, "{command}: ok").and_then(|()| out.flush()).map_err(crate::output_error)
}

fn object_error<H: HashKind>(err: Error, edits: &[Edit<'_, H>]) -> Error {
    if let fori_core::Reason::Missing(hex) = err.reason()
        && let Some(edit) =
            edits.iter().find(|e| matches!(e.change, super::Change::Set(id) if id.hex().as_str() == hex))
    {
        return Error::invalid(format!(
            "trying to write ref '{}' with nonexistent object {hex}",
            String::from_utf8_lossy(edit.name.as_bytes())
        ));
    }
    err
}

pub(super) fn rejected<H: HashKind>(out: &mut impl Write, edit: &Edit<'_, H>, name: &[u8], reason: &str) -> Result<()> {
    let new = if let Change::Set(id) = edit.change { id } else { Id::null() };
    let old = match edit.expected {
        Expected::Any => "(null)".to_owned(),
        Expected::Id(id) | Expected::Direct(id) => id.hex().as_str().to_owned(),
        _ => Id::<H>::null().hex().as_str().to_owned(),
    };
    out.write_all(b"rejected ")
        .and_then(|()| out.write_all(name))
        .and_then(|()| writeln!(out, " {new} {old} {reason}"))
        .map_err(crate::output_error)
}

fn abort<H: HashKind>(ctx: &Context<'_>, edits: &[Edit<'_, H>]) -> Result<()> {
    let mut lines = Vec::new();
    for edit in edits {
        fori_refs::hook_line(&mut lines, edit, edit.name.as_bytes());
    }
    ctx.hook(Hook::Reference(fori_refs::Phase::Aborted, &lines))?;
    Ok(())
}

pub(in crate::update_ref) fn run<H: HashKind>(ctx: &Context<'_>, options: Options<'_>) -> Result<ExitStatus> {
    if !options.args.is_empty() || options.delete {
        return super::super::usage_error(false);
    }
    if options.batch {
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        if hooks.find("reference-transaction").is_some() || hooks.configured("reference-transaction")?.next().is_some()
        {
            return Err(Error::unsupported("batch reference hooks"));
        }
    }
    let store = refs::store::<H>(ctx)?;
    let logs = if options.create_log { fori_refs::LogPolicy::Always } else { refs::log_policy(ctx)? };
    let committer = ctx.repo.config.reflog_ident()?;
    // Never ask a fallback client to replay consumed pipe input.
    let result = (|| {
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let end = if options.nul { 0 } else { b'\n' };
        let mut line = Vec::new();
        let mut pending = Vec::new();
        let mut arguments = [Vec::new(), Vec::new(), Vec::new()];
        let mut objects = None;
        let mut closed = false;
        let mut started = false;
        // `option no-deref` belongs to the next edit, not the transaction.
        let mut no_deref = options.immediate;
        loop {
            let suffix = record(&mut input, end, &mut line)?;
            let eof = suffix.is_none();
            if eof && closed {
                break;
            }
            if let Some(suffix) = suffix {
                if line == b"start" {
                    if started {
                        return Err(Error::invalid("cannot restart ongoing transaction"));
                    }
                    started = true;
                    closed = false;
                    reply(&mut output, "start")?;
                    continue;
                }
                if closed {
                    return Err(Error::invalid("transaction is closed"));
                }
                if !matches!(line.as_slice(), b"prepare" | b"commit" | b"abort") {
                    if line.is_empty() {
                        return Err(Error::invalid("empty command in input"));
                    }
                    if !options.nul && line.contains(&0) {
                        return Err(Error::invalid("NUL in update-ref input"));
                    }
                    if line.first().is_some_and(u8::is_ascii_whitespace) {
                        return Err(Error::invalid(format!(
                            "whitespace before command: {}{suffix}",
                            String::from_utf8_lossy(&line)
                        )));
                    }
                    let unknown =
                        || Error::invalid(format!("unknown command: {}{suffix}", String::from_utf8_lossy(&line)));
                    let mut parts = line.splitn(2, |&b| b == b' ');
                    let command = parts.next().ok_or_else(unknown)?;
                    let name = parts.next().ok_or_else(unknown)?;
                    let count = extra(command).map_err(|_| unknown())?;
                    let truncated = !options.nul && suffix.is_empty();
                    if command == b"option" {
                        if name != b"no-deref" || truncated {
                            return Err(Error::invalid(format!(
                                "option unknown: {}{suffix}",
                                String::from_utf8_lossy(name)
                            )));
                        }
                        no_deref = true;
                        continue;
                    }
                    let decoded;
                    let mut fields = Vec::with_capacity(count + 2);
                    if options.nul {
                        fields.extend([command, name]);
                        for arg in arguments.iter_mut().take(count) {
                            if record(&mut input, end, arg)?.is_none() {
                                break;
                            }
                            fields.push(arg.as_slice());
                        }
                    } else if line.contains(&b'"') {
                        decoded = super::quoted(&line, suffix)?;
                        fields.extend(decoded.split(|b| *b == 0));
                    } else {
                        fields.extend(line.split(|b| *b == b' '));
                    }
                    // A subsequent start acknowledgement lets a peer change any named revision.
                    let row = parse::<H>(ctx, &fields, options.nul, truncated, no_deref)?;
                    no_deref = options.immediate;
                    if super::accepted(ctx, &mut objects, &row, options.batch, command == b"create", &mut output)? {
                        pending.push(row);
                    }
                    continue;
                }
            }
            objects = None;
            let mut edits = pending.iter().map(|row| row.edit(options.message)).collect::<Result<Vec<_>>>()?;
            let aborting = line == b"abort" || (eof && started);
            let linked = if aborting { None } else { super::super::linked_store(ctx, &mut edits)? };
            let store = linked.as_deref().unwrap_or(&*store);
            if aborting {
                abort(ctx, &edits)?;
                if !eof {
                    reply(&mut output, "abort")?;
                }
            } else {
                let mut proposal =
                    refs::Move::checked(ctx, &edits, &committer, logs).map_err(|e| object_error(e, &edits))?;
                if options.batch {
                    proposal.allow_rejections();
                }
                let held = proposal.prepare(store).map_err(|error| {
                    // An explicit commit includes preparation; implicit EOF has no command prefix.
                    if !eof && matches!(error.reason(), fori_core::Reason::Invalid(_)) {
                        Error::invalid(format!("{}: {error}", String::from_utf8_lossy(&line)))
                    } else {
                        error
                    }
                })?;
                if line == b"prepare" {
                    reply(&mut output, "prepare")?;
                    if record(&mut input, end, &mut line)?.is_none() {
                        held.abort();
                        break;
                    }
                    if !matches!(line.as_slice(), b"commit" | b"abort") {
                        return Err(Error::invalid("prepared transactions can only be closed"));
                    }
                }
                if line == b"abort" {
                    held.abort();
                    reply(&mut output, "abort")?;
                } else {
                    held.commit()?;
                    for row in proposal.rejections() {
                        let edit = edits.get(row.slot).ok_or_else(|| Error::invalid("unknown rejected edit"))?;
                        rejected(&mut output, edit, &row.name, row.reason)?;
                    }
                    if !eof {
                        reply(&mut output, "commit")?;
                    }
                }
            }
            if eof {
                break;
            }
            closed = true;
            started = false;
            pending.clear();
        }
        Ok(ExitStatus::Success)
    })();
    result.map_err(|e| match e.reason() {
        fori_core::Reason::Unsupported(reason) => Error::invalid(format!("update-ref failed: {reason}")),
        _ => e,
    })
}
