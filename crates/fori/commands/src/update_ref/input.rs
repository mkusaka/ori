//! One transaction's edits borrow its input until commit or abort.
use super::{
    Change, Context, Edit, Error, ExitStatus, Expected, Follow, HashKind, Options, RefName, Result, publish, revision,
};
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
fn quoted(mut input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut decoded = Vec::new();
    loop {
        let size = if input.starts_with(b"\"") {
            let mut escaped = false;
            let end = input.iter().enumerate().skip(1).find_map(|(i, &b)| {
                let close = !escaped && b == b'"';
                escaped = !escaped && b == b'\\';
                close.then_some(i + 1)
            });
            let bad = || Error::invalid(format!("badly quoted argument: {}", String::from_utf8_lossy(input)));
            let end = end.ok_or_else(bad)?;
            let text =
                crate::hash_object::unquote(input.get(..end).ok_or_else(bad)?, &mut decoded).map_err(|_| bad())?;
            if text.contains(&0) {
                return Err(bad());
            }
            out.extend_from_slice(text);
            end
        } else {
            let end = input.iter().position(|&b| b == b' ').unwrap_or(input.len());
            out.extend_from_slice(input.get(..end).ok_or_else(|| Error::invalid("invalid input"))?);
            end
        };
        if size == input.len() {
            return Ok(out);
        }
        input = input.get(size..).and_then(|s| s.strip_prefix(b" ")).ok_or_else(|| {
            Error::invalid(format!("unexpected character after quoted argument: {}", String::from_utf8_lossy(input)))
        })?;
        out.push(0);
    }
}

fn parse<'a, H: HashKind>(
    ctx: &Context<'_>,
    options: &Options<'a>,
    data: &'a [u8],
    decoded: &'a [Vec<u8>],
) -> Result<Vec<Edit<'a, H>>> {
    let mut quoted = decoded.iter();
    let end = if options.nul { 0 } else { b'\n' };
    let empty = data.is_empty();
    let data = data.strip_suffix(&[end]).unwrap_or(data);
    let mut edits = Vec::new();
    let mut no_deref = options.immediate;
    let resolve = |value: &[u8]| -> Result<Id<H>> {
        if value.is_empty() {
            return Ok(Id::null());
        }
        Ok(revision::resolve::<H>(ctx, value)?.id)
    };
    let expected = |value: &[u8]| -> Result<Expected<'_, H>> {
        let id = resolve(value)?;
        Ok(if id.is_null() { Expected::Missing } else { Expected::Id(id) })
    };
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
            if fields.len() != count + 2 {
                return Err(Error::invalid("unexpected end of update-ref input"));
            }
            // A NUL-delimited empty old value omits the compare-and-swap.
            if matches!(command, b"update" | b"delete" | b"verify" | b"symref-delete")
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
        if matches!(*command, b"create" | b"update") && rest.is_empty() {
            return Err(Error::invalid(format!("{cmd} {label}: missing <new-oid>")));
        }
        if *command == b"symref-verify" && !no_deref {
            return Err(Error::invalid("symref-verify: cannot operate with deref mode"));
        }
        if let Some(excess) = rest.get(extra(command)?..)
            && !excess.is_empty()
        {
            return Err(Error::invalid(format!(
                "{cmd} {label}: extra input:  {}",
                String::from_utf8_lossy(&excess.join(&b' '))
            )));
        }
        let name = RefName::new(name)?;
        let (change, old) = match (*command, rest) {
            (b"update", [new, old @ ..]) if old.len() <= 1 => {
                let id = resolve(new)?;
                (
                    if id.is_null() { Change::Delete } else { Change::Set(id) },
                    old.first().map(|v| expected(v)).transpose()?.unwrap_or(Expected::Any),
                )
            }
            (b"create", [new]) => {
                let id = resolve(new)?;
                if id.is_null() {
                    return Err(Error::invalid("zero newvalue"));
                }
                (Change::Set(id), Expected::Missing)
            }
            (b"delete", []) => (Change::Delete, Expected::Any),
            (b"delete", [old]) => {
                let id = resolve(old)?;
                if id.is_null() {
                    return Err(Error::invalid("zero oldvalue"));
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
            (b"symref-delete", []) => (Change::Delete, Expected::Any),
            (b"symref-delete", [old]) => (Change::Delete, Expected::Symbolic(RefName::new(old)?)),
            (b"symref-verify", [] | [b""]) => (Change::Verify, Expected::Missing),
            (b"symref-verify", [old]) if no_deref => (Change::Verify, Expected::Symbolic(RefName::new(old)?)),
            _ => return Err(Error::invalid("invalid update-ref input command")),
        };
        let follow = if no_deref || command.starts_with(b"symref-") { Follow::NoDeref } else { Follow::Dereference };
        no_deref = options.immediate;
        edits.push(Edit { name, change, expected: old, follow, message: options.message });
    }
    Ok(edits)
}
