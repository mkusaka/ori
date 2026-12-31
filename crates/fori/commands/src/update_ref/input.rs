//! Resolve each command before accepting more input. Only names and values survive until prepare.
use super::{Change, Context, Edit, Error, ExitStatus, Expected, Follow, HashKind, Options, RefName, Result, revision};
use crate::refs::Destination;
use fori_core::Id;
use fori_refs::{RefStore, Scope};
use std::borrow::Cow;
mod stream;
pub(super) use stream::run;

// Leave the separator and unconsumed suffix intact. Git only unquotes a field
// when its turn comes; a malformed later argument cannot mask an earlier error.
struct Fields<'a> {
    tail: &'a [u8],
    nul: bool,
}

fn diagnostic(input: &[u8]) -> String {
    String::from_utf8_lossy(input).replace(|c: char| c.is_ascii_control() && !matches!(c, '\t' | '\n'), "?")
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

impl<'a> Fields<'a> {
    fn word(&mut self) -> Result<Cow<'a, [u8]>> {
        if !self.nul && self.tail.starts_with(b"\"") {
            let mut out = Vec::new();
            let bad = || Error::invalid(format!("badly quoted argument: {}", diagnostic(self.tail)));
            let rest = fori_core::unquote_into(self.tail, &mut out).ok_or_else(bad)?;
            if out.contains(&0) {
                return Err(bad());
            }
            if rest.first().is_some_and(|&b| !space(b)) {
                return Err(Error::invalid(format!(
                    "unexpected character after quoted argument: {}",
                    diagnostic(self.tail)
                )));
            }
            self.tail = rest;
            return Ok(Cow::Owned(out));
        }
        let end = self.tail.iter().position(|&b| if self.nul { b == 0 } else { space(b) });
        let (word, rest) = self.tail.split_at(end.unwrap_or(self.tail.len()));
        self.tail = rest;
        Ok(Cow::Borrowed(word))
    }

    fn next(&mut self, oid: Option<(&str, &str, &str)>) -> Result<Option<Cow<'a, [u8]>>> {
        if self.nul {
            if let Some(rest) = self.tail.strip_prefix(b"\0").filter(|s| !s.is_empty()) {
                self.tail = rest;
                return self.word().map(Some);
            }
        } else if let Some(rest) = self.tail.strip_prefix(b" ") {
            self.tail = rest;
            return self.word().map(Some);
        } else if self.tail == b"\n" {
            return Ok(None);
        } else if !self.tail.is_empty() {
            let prefix = oid.map_or_else(String::new, |(cmd, name, _)| format!("{cmd} {name}: "));
            return Err(Error::invalid(format!("{prefix}expected SP but got: {}", diagnostic(self.tail))));
        }
        if let Some((cmd, name, which)) = oid {
            return Err(Error::invalid(format!("{cmd} {name}: unexpected end of input when reading <{which}-oid>")));
        }
        Ok(None)
    }
}

fn refname(value: &[u8]) -> Result<RefName<'_>> {
    RefName::new(value).map_err(|_| Error::invalid(format!("invalid ref format: {}", diagnostic(value))))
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
    before: Option<Result<Destination<H>>>,
    rejected: std::cell::Cell<bool>,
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
    command: &[u8],
    mut fields: Fields<'_>,
    no_deref: bool,
    reader: &dyn RefStore<H>,
) -> Result<Pending<H>> {
    use Value::{Oid, Symbolic};
    let cmd = String::from_utf8_lossy(command);
    if matches!(command, b"symref-verify" | b"symref-delete") && !no_deref {
        return Err(Error::invalid(format!("{cmd}: cannot operate with deref mode")));
    }
    let name = fields.word()?;
    if name.is_empty() {
        return Err(Error::invalid(format!("{cmd}: missing <ref>")));
    }
    let reference = refname(&name)?;
    let follow = if no_deref { Follow::NoDeref } else { Follow::Dereference };
    // The caller may pause after this row, or a checkout can change while
    // resolving its operands. Linked names need the validated worktree store.
    let before = (!reference.is_pseudo() && !matches!(reference.split_scope().0, Scope::Linked(_)))
        .then(|| Destination::read(reader, reference, follow));
    let label = String::from_utf8_lossy(&name);
    let resolve = |value: &[u8], field: &str| -> Result<Id<H>> {
        revision::resolve::<H>(ctx, value).map(|object| object.id).map_err(|err| {
            if !matches!(err.reason(), fori_core::Reason::Invalid(_)) {
                return err;
            }
            Error::invalid(format!("{cmd} {label}: invalid {field}: {}", diagnostic(value)))
        })
    };
    let oid = |fields: &mut Fields<'_>, which: &str| -> Result<Option<Id<H>>> {
        let Some(value) = fields.next(Some((&cmd, &label, which)))? else { return Ok(None) };
        if value.is_empty() {
            if fields.nul {
                if command != b"update" || which != "new" {
                    return Ok(None);
                }
                eprintln!("warning: {cmd} {label}: missing <new-oid>, treating as zero");
            }
            return Ok(Some(Id::null()));
        }
        resolve(&value, if which == "new" { "<new-oid>" } else { "<old-oid>" }).map(Some)
    };
    let symbolic = |value: Cow<'_, [u8]>| {
        refname(&value)?;
        Ok::<_, Error>(Symbolic(value.into_owned().into_boxed_slice()))
    };
    let zero = || Some(Oid(Id::null()));
    let (new, old) = match command {
        b"update" | b"create" => {
            let id =
                oid(&mut fields, "new")?.ok_or_else(|| Error::invalid(format!("{cmd} {label}: missing <new-oid>")))?;
            let old = if command == b"create" {
                if id.is_null() {
                    return Err(Error::invalid(format!("{cmd} {label}: zero <new-oid>")));
                }
                zero()
            } else {
                oid(&mut fields, "old")?.map(Oid)
            };
            (Some(Oid(id)), old)
        }
        b"delete" | b"verify" => {
            let old = oid(&mut fields, "old")?;
            if command == b"verify" {
                (None, Some(Oid(old.unwrap_or_else(Id::null))))
            } else if old.is_some_and(|id| id.is_null()) {
                return Err(Error::invalid(format!("{cmd} {label}: zero <old-oid>")));
            } else {
                (zero(), old.map(Oid))
            }
        }
        b"symref-create" | b"symref-update" => {
            let target = fields
                .next(None)?
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid(format!("{cmd} {label}: missing <new-target>")))?;
            let target = symbolic(target)?;
            let old = if command == b"symref-create" {
                zero()
            } else if let Some(kind) = fields.next(None)?.filter(|v| !v.is_empty()) {
                let old = fields
                    .next(None)?
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| Error::invalid(format!("{cmd} {label}: expected old value")))?;
                Some(match kind.as_ref() {
                    b"oid" => Oid(resolve(&old, "oid")?),
                    b"ref" => {
                        RefName::new(&old)
                            .map_err(|_| Error::invalid(format!("{cmd} {label}: invalid ref: {}", diagnostic(&old))))?;
                        Symbolic(old.into_owned().into_boxed_slice())
                    }
                    arg => {
                        return Err(Error::invalid(format!(
                            "{cmd} {label}: invalid arg '{}' for old value",
                            diagnostic(arg)
                        )));
                    }
                })
            } else {
                // Binary records reserve both fields even when no comparison is requested.
                if fields.nul && fields.tail == b"\0\0" {
                    fields.tail = b"\0";
                }
                None
            };
            (Some(target), old)
        }
        b"symref-delete" | b"symref-verify" => {
            let old = fields.next(None)?.filter(|v| !v.is_empty()).map(symbolic).transpose()?;
            if command == b"symref-verify" { (None, old.or_else(zero)) } else { (zero(), old) }
        }
        _ => return Err(Error::invalid("invalid update-ref input command")),
    };
    let complete = if fields.nul { matches!(fields.tail, b"" | b"\0") } else { fields.tail == b"\n" };
    if !complete {
        return Err(Error::invalid(format!("{cmd} {label}: extra input: {}", diagnostic(fields.tail))));
    }
    // A fatal destination error cannot be deferred until prepare, skipped by
    // abort, or treated as an individually rejectable batch object error.
    super::destination(reference, matches!(&new, Some(Oid(id)) if !id.is_null()))?;
    Ok(Pending { name: name.into_owned().into_boxed_slice(), new, old, follow, before, rejected: false.into() })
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
    // Reject bad inputs even if the next command aborts. Move still checks at publication.
    let store = match objects {
        Some(store) => store,
        None => objects.insert(ctx.objects::<H>()?),
    };
    let reason = match store.header(id) {
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => super::nonexistent(name, id),
        Err(e) => return Err(e),
        Ok((kind, _))
            if kind != fori_core::ObjectKind::Commit && (name == b"HEAD" || name.starts_with(b"refs/heads/")) =>
        {
            super::non_commit(name, *id)
        }
        Ok(_) => return Ok(true),
    };
    if !batch {
        return Err(reason);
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
