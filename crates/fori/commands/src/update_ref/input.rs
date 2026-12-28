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
    if data.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if data.contains(&0) || data.contains(&b'"') {
        return Err(Error::unsupported("quoted or NUL update-ref input"));
    }
    let data = data.strip_suffix(b"\n").unwrap_or(&data);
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
    for line in data.split(|b| *b == b'\n') {
        if line == b"option no-deref" {
            no_deref = true;
            continue;
        }
        let fields = line.split(|b| *b == b' ').collect::<Vec<_>>();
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
    if !edits.is_empty() {
        let store = crate::effects::refs::store::<H>(ctx)?;
        publish(ctx, &*store, &edits, options.create_log)?;
    }
    Ok(ExitStatus::Success)
}
