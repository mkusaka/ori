//! An implicit update-ref transaction. Parse all requests before publishing;
//! a malformed or unsupported later line cannot commit an earlier edit.
use super::{
    Change, Context, Edit, Error, ExitStatus, Expected, Follow, HashKind, Options, RefName, Result, publish, revision,
};
use fori_core::Id;
use std::io::Read;

pub(super) fn run<H: HashKind>(ctx: &Context<'_>, options: Options<'_>) -> Result<ExitStatus> {
    if !options.args.is_empty() || options.delete {
        return Ok(ExitStatus::Usage);
    }
    let mut data = Vec::new();
    std::io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
    if !options.nul && (data.contains(&0) || data.contains(&b'"')) {
        return Err(Error::unsupported("quoted or NUL update-ref input"));
    }
    let end = if options.nul { 0 } else { b'\n' };
    let empty = data.is_empty();
    let data = data.strip_suffix(&[end]).unwrap_or(&data);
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
                return Err(Error::unsupported("explicit ref transaction control"));
            };
            let (command, tail) = line.split_at(space);
            let name = tail.strip_prefix(b" ").ok_or_else(|| Error::invalid("missing ref name"))?;
            fields.extend([command, name]);
            let count = match command {
                b"update" => 2,
                b"symref-update" => 3,
                b"create" | b"delete" | b"verify" | b"symref-create" | b"symref-delete" | b"symref-verify" => 1,
                _ => return Err(Error::unsupported("update-ref input command")),
            };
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
        } else {
            fields.extend(line.split(|b| *b == b' '));
        }
        let [command, name, rest @ ..] = fields.as_slice() else {
            return Err(Error::unsupported("explicit ref transaction control"));
        };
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
            (b"symref-update", [new]) => (Change::Symbolic(RefName::new(new)?), Expected::Any),
            (b"symref-update", [new, b"ref", old]) => {
                (Change::Symbolic(RefName::new(new)?), Expected::Symbolic(RefName::new(old)?))
            }
            (b"symref-update", [new, b"oid", old]) => (Change::Symbolic(RefName::new(new)?), expected(old)?),
            (b"symref-delete", []) => (Change::Delete, Expected::Any),
            (b"symref-delete", [old]) => (Change::Delete, Expected::Symbolic(RefName::new(old)?)),
            (b"symref-verify", [old]) if no_deref => (Change::Verify, Expected::Symbolic(RefName::new(old)?)),
            _ => return Err(Error::unsupported("update-ref input command")),
        };
        let follow = if no_deref || command.starts_with(b"symref-") { Follow::NoDeref } else { Follow::Dereference };
        no_deref = options.immediate;
        edits.push(Edit { name, change, expected: old, follow, message: options.message });
    }
    // Even an empty implicit transaction runs all reference-transaction hooks.
    let store = crate::effects::refs::store::<H>(ctx)?;
    publish(ctx, &*store, &edits, options.create_log)?;
    Ok(ExitStatus::Success)
}
