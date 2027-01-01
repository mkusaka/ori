use super::{
    Change, Context, Edit, Error, ExitStatus, Expected, Fields, HashKind, Id, Options, Result, diagnostic, parse,
};
use crate::effects::{hooks::Hook, refs};
use crate::refs::Destination;
use fori_refs::{Phase, RefStore, Transaction, TransactionHook};
use std::io::{self, BufRead, Write};

// A rejected batch row has no locked destination. Keep the real hook's
// rejection order and diagnostics, but exclude that slot from the guard.
struct InputHook<'a, H: HashKind> {
    inner: &'a mut dyn TransactionHook,
    rows: &'a [super::Pending<H>],
}

impl<H: HashKind> TransactionHook for InputHook<'_, H> {
    fn allows_rejections(&self) -> bool {
        self.inner.allows_rejections()
    }

    fn check_target(&self, slot: usize, name: &[u8]) -> Result<()> {
        self.inner.check_target(slot, name)
    }

    fn reject(&mut self, slot: usize, name: &[u8], reason: &'static str, error: Error) -> Result<()> {
        self.inner.reject(slot, name, reason, error)?;
        self.rows.get(slot).ok_or_else(|| Error::invalid("unknown rejected edit"))?.rejected.set(true);
        Ok(())
    }

    fn peeled(&self, slot: usize) -> Option<&[u8]> {
        self.inner.peeled(slot)
    }

    fn run(&mut self, phase: Phase, input: &[u8]) -> Result<()> {
        self.inner.run(phase, input)
    }
}

// Recognize and frame the command before checking transaction state, but do not
// interpret any arguments until the state permits it.
fn record<'a>(input: &mut impl BufRead, nul: bool, data: &'a mut Vec<u8>) -> Result<Option<(&'a [u8], Fields<'a>)>> {
    let end = if nul { 0 } else { b'\n' };
    let mut read = |data: &mut Vec<u8>| input.read_until(end, data).map_err(|e| Error::io("read", "stdin", e));
    data.clear();
    if read(data)? == 0 {
        return Ok(None);
    }
    let line = if nul { data.strip_suffix(b"\0").unwrap_or(data) } else { data.as_slice() };
    if line.is_empty() || line == b"\n" && !nul {
        return Err(Error::invalid("empty command in input"));
    }
    if !nul && line.contains(&0) {
        return Err(Error::invalid("NUL in update-ref input"));
    }
    if line.first().copied().is_some_and(super::space) {
        return Err(Error::invalid(format!("whitespace before command: {}", diagnostic(line))));
    }
    let unknown = || Error::invalid(format!("unknown command: {}", diagnostic(line)));
    let Some(space) = line.iter().position(|&b| b == b' ') else {
        let command = if nul { line } else { line.strip_suffix(b"\n").ok_or_else(unknown)? };
        if !matches!(command, b"start" | b"prepare" | b"commit" | b"abort") {
            return Err(unknown());
        }
        return Ok(Some((&data[..command.len()], Fields { tail: &[], nul })));
    };
    let count = match &line[..space] {
        b"update" => 2,
        b"symref-update" => 3,
        b"create" | b"delete" | b"verify" | b"symref-create" | b"symref-delete" | b"symref-verify" => 1,
        b"option" => 0,
        _ => return Err(unknown()),
    };
    if nul {
        for _ in 0..count {
            if read(data)? == 0 {
                break;
            }
        }
    }
    Ok(Some((&data[..space], Fields { tail: &data[space + 1..], nul })))
}

fn reply(out: &mut impl Write, command: &str) -> Result<()> {
    writeln!(out, "{command}: ok").and_then(|()| out.flush()).map_err(crate::output_error)
}

pub(super) fn rejected<H: HashKind>(out: &mut impl Write, edit: &Edit<'_, H>, name: &[u8], reason: &str) -> Result<()> {
    // An absent OID is distinct from a supplied zero (notably verify vs delete).
    let zero = Id::<H>::null().hex();
    let (new_hex, old_hex);
    let new = match edit.change {
        Change::Verify => "(null)",
        Change::Set(id) => {
            new_hex = id.hex();
            new_hex.as_str()
        }
        _ => zero.as_str(),
    };
    let old = match edit.expected {
        Expected::Any => "(null)",
        Expected::Id(id) | Expected::Direct(id) => {
            old_hex = id.hex();
            old_hex.as_str()
        }
        _ => zero.as_str(),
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
    let store = refs::store::<H>(ctx)?;
    // Share a generation-checked packed index across rows. Only the writer
    // store can prepare; the reader still enforces read_for_update paths.
    let files = (ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files)
        .then(|| refs::files::<H>(ctx).map(fori_refs::Files::for_display))
        .transpose()?;
    let reader: &dyn RefStore<H> = match &files {
        Some(files) => files,
        None => &*store,
    };
    let logs = if options.create_log { fori_refs::LogPolicy::Always } else { refs::log_policy(ctx)? };
    let committer = ctx.repo.config.reflog_ident()?;
    // Never ask a fallback client to replay consumed pipe input.
    let result = (|| {
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let mut line = Vec::new();
        let mut pending = Vec::new();
        let mut objects = None;
        let mut closed = false;
        let mut started = false;
        // `option no-deref` belongs to the next edit, not the transaction.
        let mut no_deref = options.immediate;
        loop {
            let next = record(&mut input, options.nul, &mut line)?;
            let eof = next.is_none();
            let mut command = match next {
                None if closed => break,
                None => b"".as_slice(),
                Some((b"start", _)) => {
                    if started {
                        return Err(Error::invalid("cannot restart ongoing transaction"));
                    }
                    started = true;
                    closed = false;
                    reply(&mut output, "start")?;
                    continue;
                }
                Some(_) if closed => return Err(Error::invalid("transaction is closed")),
                Some((cmd @ (b"prepare" | b"commit" | b"abort"), _)) => cmd,
                Some((b"option", fields)) => {
                    let value = fields.tail.strip_suffix(b"\0").unwrap_or(fields.tail);
                    let expected = if options.nul { b"no-deref".as_slice() } else { b"no-deref\n" };
                    if value != expected {
                        return Err(Error::invalid(format!("option unknown: {}", diagnostic(value))));
                    }
                    no_deref = true;
                    continue;
                }
                Some((cmd, fields)) => {
                    // A subsequent start acknowledgement lets a peer change any named revision.
                    let row = parse::<H>(ctx, cmd, fields, no_deref, reader)?;
                    no_deref = options.immediate;
                    if super::accepted(ctx, &mut objects, &row, options.batch, cmd == b"create", &mut output)? {
                        pending.push(row);
                    }
                    continue;
                }
            };
            objects = None;
            let edits = pending.iter().map(|row| row.edit(options.message)).collect::<Result<Vec<_>>>()?;
            let aborting = command == b"abort" || (eof && started);
            let linked = if aborting { None } else { super::super::linked_store(ctx, &edits)? };
            let store = linked.as_deref().unwrap_or(&*store);
            if aborting {
                abort(ctx, &edits)?;
                if !eof {
                    reply(&mut output, "abort")?;
                }
            } else {
                // Linked paths can only be read through the validated worktree store.
                let reader = linked.as_deref().unwrap_or(reader);
                let mut linked_before = Vec::new();
                if linked.is_some() {
                    for edit in &edits {
                        linked_before.push(Destination::read(reader, edit.name, edit.follow));
                    }
                }
                let check = || {
                    for (slot, (row, edit)) in pending.iter().zip(&edits).enumerate() {
                        if row.rejected.get() {
                            continue;
                        }
                        let before = row.before.as_ref().or_else(|| linked_before.get(slot));
                        if !matches!(before, Some(Ok(old)) if *old == Destination::read(reader, edit.name, edit.follow)?)
                        {
                            return Err(Error::invalid("reference changed during update-ref input"));
                        }
                    }
                    Ok(())
                };
                let mut proposal = refs::Move::checked(ctx, &edits, &committer, logs)
                    .map_err(|e| super::super::object_error(e, &edits))?;
                let mut hook;
                let prepared = if options.batch {
                    proposal.allow_rejections();
                    hook = InputHook { inner: proposal.pack_hook(), rows: &pending };
                    store.prepare(Transaction { edits: &edits, committer: &committer, logs, hook: Some(&mut hook) })
                } else {
                    proposal.prepare(store)
                };
                let held = prepared.map_err(|error| {
                    // An explicit commit includes preparation; implicit EOF has no command prefix.
                    // Hook vetoes terminate the transaction directly, outside command diagnostics.
                    if !eof
                        && matches!(error.reason(), fori_core::Reason::Invalid(msg)
                        if !msg.ends_with("phase, update aborted by the reference-transaction hook"))
                    {
                        Error::invalid(format!("{}: {error}", String::from_utf8_lossy(command)))
                    } else {
                        error
                    }
                })?;
                check()?;
                if command == b"prepare" {
                    reply(&mut output, "prepare")?;
                    command = match record(&mut input, options.nul, &mut line) {
                        Ok(Some((close @ (b"commit" | b"abort"), _))) => close,
                        Ok(None) => {
                            held.abort();
                            break;
                        }
                        Ok(Some(_)) => {
                            held.discard_input();
                            return Err(Error::invalid("prepared transactions can only be closed"));
                        }
                        Err(error) => {
                            if matches!(error.reason(), fori_core::Reason::Invalid(_)) {
                                held.discard_input();
                            }
                            return Err(error);
                        }
                    };
                    if command == b"commit" {
                        check()?;
                    }
                }
                if command == b"abort" {
                    held.abort();
                    reply(&mut output, "abort")?;
                } else {
                    held.commit()?;
                    for row in proposal.rejections() {
                        let edit = edits.get(row.slot).ok_or_else(|| Error::invalid("unknown rejected edit"))?;
                        eprintln!("error: {}", row.error);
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
