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

fn parse<'a, H: HashKind>(
    ctx: &Context<'_>,
    options: &Options<'a>,
    data: &'a [u8],
    decoded: &'a [Vec<u8>],
    output: &mut impl std::io::Write,
) -> Result<Vec<Edit<'a, H>>> {
    let objects = options.batch.then(|| ctx.objects::<H>()).transpose()?;
    let mut quoted = decoded.iter();
    let end = if options.nul { 0 } else { b'\n' };
    let empty = data.is_empty();
    let data = data.strip_suffix(&[end]).unwrap_or(data);
    let mut edits = Vec::new();
    let mut no_deref = options.immediate;
    let mut lines = data.split(|b| *b == end).skip(usize::from(empty));
    let mut fields = Vec::new();
    while let Some(line) = lines.next() {
        if line == b"option no-deref" {
            no_deref = true;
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
            fields.extend(lines.by_ref().take(count));
            if !name.is_empty() && fields.len() != count + 2 && !command.starts_with(b"symref-") {
                let which = if matches!(command, b"update" | b"create") && fields.len() == 2 { "new" } else { "old" };
                return Err(Error::invalid(format!(
                    "{}: unexpected end of input when reading <{which}-oid>",
                    String::from_utf8_lossy(line)
                )));
            }
            // A NUL-delimited empty old value omits the compare-and-swap.
            if fields.len() > 2
                && matches!(command, b"update" | b"delete" | b"verify" | b"symref-delete")
                && fields.last().is_some_and(|value| value.is_empty())
            {
                fields.pop();
            }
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
        if name.is_empty() {
            return Err(Error::invalid(format!("{cmd}: missing <ref>")));
        }
        let label = String::from_utf8_lossy(name);
        if *command == b"option" {
            return Err(Error::invalid(format!("option unknown: {label}")));
        }
        if matches!(*command, b"create" | b"update")
            && (rest.is_empty() || (options.nul && *command == b"create" && rest.first().is_some_and(|v| v.is_empty())))
        {
            return Err(Error::invalid(format!("{cmd} {label}: missing <new-oid>")));
        }
        if matches!(*command, b"symref-verify" | b"symref-delete") && !no_deref {
            return Err(Error::invalid(format!("{cmd}: cannot operate with deref mode")));
        }
        if *command == b"symref-update"
            && let [_, arg, ..] = rest
            && !matches!(*arg, b"" | b"oid" | b"ref")
        {
            return Err(Error::invalid(format!(
                "{cmd} {label}: invalid arg '{}' for old value",
                String::from_utf8_lossy(arg)
            )));
        }
        if let Some(excess) = rest.get(extra(command)?..)
            && !excess.is_empty()
        {
            return Err(Error::invalid(format!(
                "{cmd} {label}: extra input:  {}",
                String::from_utf8_lossy(&excess.join(&b' '))
            )));
        }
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
        let name = RefName::new(name).map_err(|_| Error::invalid(format!("invalid ref format: {label}")))?;
        let (change, old) = match (*command, rest) {
            (b"update", [new, old @ ..]) if old.len() <= 1 => {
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
            (b"symref-create", [new]) => (Change::Symbolic(RefName::new(new)?), Expected::Missing),
            (b"symref-update", [new] | [new, b"", b""]) => (Change::Symbolic(RefName::new(new)?), Expected::Any),
            (b"symref-update", [new, b"ref", old]) => {
                (Change::Symbolic(RefName::new(new)?), Expected::Symbolic(RefName::new(old)?))
            }
            (b"symref-update", [new, b"oid", old]) => (Change::Symbolic(RefName::new(new)?), expected(old)?),
            (b"symref-delete", [] | [b""]) => (Change::Delete, Expected::Any),
            (b"symref-delete", [old]) => (Change::Delete, Expected::Symbolic(RefName::new(old)?)),
            (b"symref-verify", [] | [b""]) => (Change::Verify, Expected::Missing),
            (b"symref-verify", [old]) if no_deref => (Change::Verify, Expected::Symbolic(RefName::new(old)?)),
            _ => return Err(Error::invalid("invalid update-ref input command")),
        };
        let follow = if no_deref { Follow::NoDeref } else { Follow::Dereference };
        no_deref = options.immediate;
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
