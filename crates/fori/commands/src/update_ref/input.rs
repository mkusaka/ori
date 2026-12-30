//! Resolve each command before accepting more input. Only names and values survive until prepare.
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

enum Value<H: HashKind> {
    Oid(Id<H>),
    Symbolic(Box<[u8]>),
}

// Preserve the wire distinction between no value and a zero OID on each side.
struct Pending<H: HashKind> {
    name: Box<[u8]>,
    new: Option<Value<H>>,
    old: Option<Value<H>>,
    follow: Follow,
}

impl<H: HashKind> Pending<H> {
    fn edit<'a>(&'a self, message: &'a [u8]) -> Result<Edit<'a, H>> {
        let change = match &self.new {
            None => Change::Verify,
            Some(Value::Oid(id)) if id.is_null() => Change::Delete,
            Some(Value::Oid(id)) => Change::Set(*id),
            Some(Value::Symbolic(name)) => Change::Symbolic(RefName::new(name)?),
        };
        let expected = match &self.old {
            None => Expected::Any,
            Some(Value::Oid(id)) if id.is_null() => Expected::Missing,
            Some(Value::Oid(id)) => Expected::Id(*id),
            Some(Value::Symbolic(name)) => Expected::Symbolic(RefName::new(name)?),
        };
        Ok(Edit { name: RefName::new(&self.name)?, change, expected, follow: self.follow, message })
    }
}

fn parse<H: HashKind>(
    ctx: &Context<'_>,
    fields: &[&[u8]],
    nul: bool,
    truncated: bool,
    no_deref: bool,
) -> Result<Pending<H>> {
    use Value::{Oid, Symbolic};
    let [command, name, rest @ ..] = fields else {
        return Err(Error::invalid("missing ref name"));
    };
    let cmd = String::from_utf8_lossy(command);
    if matches!(*command, b"symref-verify" | b"symref-delete") && !no_deref {
        return Err(Error::invalid(format!("{cmd}: cannot operate with deref mode")));
    }
    if name.is_empty() {
        return Err(Error::invalid(format!("{cmd}: missing <ref>")));
    }
    let label = String::from_utf8_lossy(name);
    let name = refname(name)?;
    let mut count = extra(command)?;
    if (nul || truncated) && rest.len() < count && !command.starts_with(b"symref-") {
        let which = if rest.is_empty() && matches!(*command, b"update" | b"create") { "new" } else { "old" };
        return Err(Error::invalid(format!("{cmd} {label}: unexpected end of input when reading <{which}-oid>")));
    }
    if matches!(*command, b"create" | b"update")
        && (rest.is_empty() || (nul && *command == b"create" && rest.first().is_some_and(|v| v.is_empty())))
    {
        return Err(Error::invalid(format!("{cmd} {label}: missing <new-oid>")));
    }
    // An empty old-kind ends a text command; binary records reserve both old fields.
    if !nul && matches!((*command, rest), (b"symref-update", [_, b"", ..])) {
        count = 2;
    }
    let (rest, excess) = rest.split_at(rest.len().min(count));
    // Only a NUL-delimited empty old OID omits the compare-and-swap.
    let rest = match (*command, rest) {
        (b"update" | b"delete" | b"verify", [args @ .., b""]) if nul => args,
        _ => rest,
    };
    let resolve = |value: &[u8], which: &str| -> Result<Id<H>> {
        if value.is_empty() {
            if nul && which == "new" {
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
    let symbolic = |value| refname(value).map(|name| Symbolic(name.as_bytes().into()));
    let zero = || Some(Oid(Id::null()));
    let (new, old) = match (*command, rest) {
        (b"update", [new, old @ ..]) => {
            (Some(Oid(resolve(new, "new")?)), old.first().map(|v| resolve(v, "old").map(Oid)).transpose()?)
        }
        (b"create", [new]) => {
            let id = resolve(new, "new")?;
            if id.is_null() {
                return Err(Error::invalid(format!("{cmd} {label}: zero <new-oid>")));
            }
            (Some(Oid(id)), zero())
        }
        (b"delete", []) => (zero(), None),
        (b"delete", [old]) => {
            let id = resolve(old, "old")?;
            if id.is_null() {
                return Err(Error::invalid(format!("{cmd} {label}: zero <old-oid>")));
            }
            (zero(), Some(Oid(id)))
        }
        (b"verify", []) => (None, zero()),
        (b"verify", [old]) => (None, Some(Oid(resolve(old, "old")?))),
        (b"symref-create" | b"symref-update", [] | [b"", ..]) => {
            return Err(Error::invalid(format!("{cmd} {label}: missing <new-target>")));
        }
        (b"symref-create", [new]) => (Some(symbolic(new)?), zero()),
        (b"symref-update", [new, args @ ..]) => {
            let target = symbolic(new)?;
            let old = match args {
                [] | [b""] | [b"", b""] => None,
                [_] | [_, b""] => return Err(Error::invalid(format!("{cmd} {label}: expected old value"))),
                [b"oid", old] => Some(Oid(resolve(old, "old")?)),
                [b"ref", old] => Some(symbolic(old).map_err(|_| {
                    Error::invalid(format!("{cmd} {label}: invalid ref: {}", String::from_utf8_lossy(old)))
                })?),
                [arg, ..] => {
                    return Err(Error::invalid(format!(
                        "{cmd} {label}: invalid arg '{}' for old value",
                        String::from_utf8_lossy(arg)
                    )));
                }
            };
            (Some(target), old)
        }
        (b"symref-delete", [] | [b""]) => (zero(), None),
        (b"symref-delete", [old]) => (zero(), Some(symbolic(old)?)),
        (b"symref-verify", [] | [b""]) => (None, zero()),
        (b"symref-verify", [old]) => (None, Some(symbolic(old)?)),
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
    let follow = if no_deref { Follow::NoDeref } else { Follow::Dereference };
    Ok(Pending { name: name.as_bytes().into(), new, old, follow })
}

fn accepted<H: HashKind>(
    ctx: &Context<'_>,
    objects: &mut Option<fori_odb::ObjectStore<H>>,
    row: &Pending<H>,
    batch: bool,
    create: bool,
    output: &mut impl std::io::Write,
) -> Result<bool> {
    let Some(Value::Oid(id)) = &row.new else { return Ok(true) };
    if id.is_null() {
        return Ok(true);
    }
    let name = row.name.as_ref();
    let label = String::from_utf8_lossy(name);
    // Reject bad inputs even if the next command aborts. Move still checks at publication.
    let store = match objects {
        Some(store) => store,
        None => objects.insert(ctx.objects::<H>()?),
    };
    let reason = match store.header(id) {
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
            format!("trying to write ref '{label}' with nonexistent object {id}")
        }
        Err(e) => return Err(e),
        Ok((kind, _))
            if kind != fori_core::ObjectKind::Commit && (name == b"HEAD" || name.starts_with(b"refs/heads/")) =>
        {
            format!("trying to write non-commit object {id} to branch '{label}'")
        }
        Ok(_) => return Ok(true),
    };
    if !batch {
        return Err(Error::invalid(reason));
    }
    eprintln!("error: {reason}");
    let mut edit = row.edit(b"")?;
    // A rejected create has no explicit old value until it enters the transaction.
    if create {
        edit.expected = Expected::Any;
    }
    stream::rejected(output, &edit, name, "invalid new value provided")?;
    Ok(false)
}
