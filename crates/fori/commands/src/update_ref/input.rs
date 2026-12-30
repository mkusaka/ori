//! One transaction's edits borrow its input until commit or abort.
use super::{Change, Context, Edit, Error, ExitStatus, Expected, Follow, HashKind, Options, RefName, Result, revision};
use fori_core::Id;
mod stream;
pub(super) use stream::run;

fn extra(command: &[u8]) -> Result<usize> {
    match command {
        b"update" => Ok(2),
        b"symref-update" => Ok(3),
        b"create" | b"delete" | b"verify" | b"symref-create" | b"symref-delete" | b"symref-verify" => Ok(1),
        b"option" => Ok(0),
        _ => Err(Error::invalid(format!("unknown command: {}", String::from_utf8_lossy(command)))),
    }
}

// Decode a whole record before borrowing its fields. A quoted path may
// contain literal spaces or escaped newlines, but never a NUL.
fn quoted(mut input: &[u8], suffix: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let rest = if input.starts_with(b"\"") {
            let bad = || Error::invalid(format!("badly quoted argument: {}{suffix}", String::from_utf8_lossy(input)));
            let start = out.len();
            let rest = fori_core::unquote_into(input, &mut out).ok_or_else(bad)?;
            if out.get(start..).ok_or_else(bad)?.contains(&0) {
                return Err(bad());
            }
            rest
        } else {
            let end = input.iter().position(|&b| b == b' ').unwrap_or(input.len());
            let (word, rest) = input.split_at_checked(end).ok_or_else(|| Error::invalid("invalid input"))?;
            out.extend_from_slice(word);
            rest
        };
        if rest.is_empty() {
            return Ok(out);
        }
        input = rest.strip_prefix(b" ").ok_or_else(|| {
            Error::invalid(format!(
                "unexpected character after quoted argument: {}{suffix}",
                String::from_utf8_lossy(input)
            ))
        })?;
        out.push(0);
    }
}

fn refname(value: &[u8]) -> Result<RefName<'_>> {
    RefName::new(value).map_err(|_| Error::invalid(format!("invalid ref format: {}", String::from_utf8_lossy(value))))
}

fn parse<'a, H: HashKind>(
    ctx: &Context<'_>,
    options: &Options<'a>,
    data: &'a [u8],
    decoded: &'a [Vec<u8>],
    output: &mut impl std::io::Write,
    no_deref: &mut bool,
) -> Result<Vec<Edit<'a, H>>> {
    let objects = options.batch.then(|| ctx.objects::<H>()).transpose()?;
    let mut quoted = decoded.iter();
    let end = if options.nul { 0 } else { b'\n' };
    let mut edits = Vec::new();
    let mut lines = data.split_inclusive(|b| *b == end);
    let mut fields = Vec::new();
    while let Some(record) = lines.next() {
        let line = record.strip_suffix(&[end]).unwrap_or(record);
        if line == b"option no-deref" {
            *no_deref = true;
            continue;
        }
        fields.clear();
        if options.nul {
            let Some(space) = line.iter().position(|&b| b == b' ') else {
                return Err(Error::invalid("missing ref name"));
            };
            let (command, tail) = line.split_at(space);
            let name = tail.strip_prefix(b" ").ok_or_else(|| Error::invalid("missing ref name"))?;
            fields.extend([command, name]);
            let count = extra(command)?;
            fields.extend(lines.by_ref().take(count).map(|field| field.strip_suffix(&[end]).unwrap_or(field)));
        } else if line.contains(&b'"') {
            let record = quoted.next().ok_or_else(|| Error::invalid("missing decoded command"))?;
            fields.extend(record.split(|b| *b == 0));
        } else {
            fields.extend(line.split(|b| *b == b' '));
        }
        let [command, name, rest @ ..] = fields.as_slice() else {
            return Err(Error::invalid("missing ref name"));
        };
        let cmd = String::from_utf8_lossy(command);
        if matches!(*command, b"symref-verify" | b"symref-delete") && !*no_deref {
            return Err(Error::invalid(format!("{cmd}: cannot operate with deref mode")));
        }
        if name.is_empty() {
            return Err(Error::invalid(format!("{cmd}: missing <ref>")));
        }
        let label = String::from_utf8_lossy(name);
        let name = refname(name)?;
        let truncated = !record.ends_with(&[end]);
        let mut count = extra(command)?;
        if (options.nul || truncated) && rest.len() < count && !command.starts_with(b"symref-") {
            let which = if rest.is_empty() && matches!(*command, b"update" | b"create") { "new" } else { "old" };
            return Err(Error::invalid(format!("{cmd} {label}: unexpected end of input when reading <{which}-oid>")));
        }
        if matches!(*command, b"create" | b"update")
            && (rest.is_empty() || (options.nul && *command == b"create" && rest.first().is_some_and(|v| v.is_empty())))
        {
            return Err(Error::invalid(format!("{cmd} {label}: missing <new-oid>")));
        }
        // An empty old-kind ends a text command; binary records reserve both old fields.
        if !options.nul && matches!((*command, rest), (b"symref-update", [_, b"", ..])) {
            count = 2;
        }
        let (rest, excess) = rest.split_at(rest.len().min(count));
        // Only a NUL-delimited empty old OID omits the compare-and-swap.
        let rest = match (*command, rest) {
            (b"update" | b"delete" | b"verify", [args @ .., b""]) if options.nul => args,
            _ => rest,
        };
        let resolve = |value: &[u8], which: &str| -> Result<Id<H>> {
            if value.is_empty() {
                if options.nul && which == "new" {
                    eprintln!("warning: {cmd} {label}: missing <new-oid>, treating as zero");
                }
                return Ok(Id::null());
            }
            revision::resolve::<H>(ctx, value).map(|object| object.id).map_err(|err| {
                if !matches!(err.reason(), fori_core::Reason::Invalid(_)) {
                    return err;
                }
                let value = String::from_utf8_lossy(value);
                let field = if *command == b"symref-update" { "oid".to_owned() } else { format!("<{which}-oid>") };
                Error::invalid(format!("{cmd} {label}: invalid {field}: {value}"))
            })
        };
        let expected = |value: &[u8]| -> Result<Expected<'_, H>> {
            let id = resolve(value, "old")?;
            Ok(if id.is_null() { Expected::Missing } else { Expected::Id(id) })
        };
        let (change, old) = match (*command, rest) {
            (b"update", [new, old @ ..]) => {
                let id = resolve(new, "new")?;
                (
                    if id.is_null() { Change::Delete } else { Change::Set(id) },
                    old.first().map(|v| expected(v)).transpose()?.unwrap_or(Expected::Any),
                )
            }
            (b"create", [new]) => {
                let id = resolve(new, "new")?;
                if id.is_null() {
                    return Err(Error::invalid(format!("{cmd} {label}: zero <new-oid>")));
                }
                (Change::Set(id), Expected::Missing)
            }
            (b"delete", []) => (Change::Delete, Expected::Any),
            (b"delete", [old]) => {
                let id = resolve(old, "old")?;
                if id.is_null() {
                    return Err(Error::invalid(format!("{cmd} {label}: zero <old-oid>")));
                }
                (Change::Delete, Expected::Id(id))
            }
            (b"verify", []) => (Change::Verify, Expected::Missing),
            (b"verify", [old]) => (Change::Verify, expected(old)?),
            (b"symref-create" | b"symref-update", [] | [b"", ..]) => {
                return Err(Error::invalid(format!("{cmd} {label}: missing <new-target>")));
            }
            (b"symref-create", [new]) => (Change::Symbolic(refname(new)?), Expected::Missing),
            (b"symref-update", [new, args @ ..]) => {
                let target = refname(new)?;
                let old = match args {
                    [] | [b""] | [b"", b""] => Expected::Any,
                    [_] | [_, b""] => return Err(Error::invalid(format!("{cmd} {label}: expected old value"))),
                    [b"oid", old] => expected(old)?,
                    [b"ref", old] => Expected::Symbolic(RefName::new(old).map_err(|_| {
                        Error::invalid(format!("{cmd} {label}: invalid ref: {}", String::from_utf8_lossy(old)))
                    })?),
                    [arg, ..] => {
                        return Err(Error::invalid(format!(
                            "{cmd} {label}: invalid arg '{}' for old value",
                            String::from_utf8_lossy(arg)
                        )));
                    }
                };
                (Change::Symbolic(target), old)
            }
            (b"symref-delete", [] | [b""]) => (Change::Delete, Expected::Any),
            (b"symref-delete", [old]) => (Change::Delete, Expected::Symbolic(refname(old)?)),
            (b"symref-verify", [] | [b""]) => (Change::Verify, Expected::Missing),
            (b"symref-verify", [old]) => (Change::Verify, Expected::Symbolic(refname(old)?)),
            _ => return Err(Error::invalid("invalid update-ref input command")),
        };
        if !excess.is_empty() || truncated {
            let mut tail = Vec::new();
            if !excess.is_empty() {
                tail.push(b' ');
                tail.extend(excess.join(&b' '));
                if !truncated {
                    tail.push(b'\n');
                }
            }
            return Err(Error::invalid(format!("{cmd} {label}: extra input: {}", String::from_utf8_lossy(&tail))));
        }
        let follow = if *no_deref { Follow::NoDeref } else { Follow::Dereference };
        *no_deref = options.immediate;
        let mut edit = Edit { name, change, expected: old, follow, message: options.message };
        if let (Some(objects), Change::Set(id)) = (&objects, change) {
            match objects.header(&id) {
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                    eprintln!("error: trying to write ref '{label}' with nonexistent object {id}");
                }
                Err(e) => return Err(e),
                Ok((kind, _))
                    if kind != fori_core::ObjectKind::Commit
                        && (name.as_bytes() == b"HEAD" || name.as_bytes().starts_with(b"refs/heads/")) =>
                {
                    eprintln!("error: trying to write non-commit object {id} to branch '{label}'");
                }
                Ok(_) => {
                    edits.push(edit);
                    continue;
                }
            }
            // A rejected create has no explicit old value until it enters the transaction.
            if *command == b"create" {
                edit.expected = Expected::Any;
            }
            stream::rejected(output, &edit, name.as_bytes(), "invalid new value provided")?;
        } else {
            edits.push(edit);
        }
    }
    Ok(edits)
}
