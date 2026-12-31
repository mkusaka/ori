use crate::{Context, ExitStatus, effects::refs, revision};
use fori_core::{Error, Format, HashKind, Id, Reason, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, Scope};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Create,
    Update,
    Delete,
    Rename,
}

pub(super) fn run(ctx: &Context<'_>, action: Action, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    let mut follow = Follow::Dereference;
    let mut log = false;
    let mut message = None;
    let mut operands = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                operands.extend(args);
                break;
            }
            b"--no-deref" if action != Action::Rename => follow = Follow::NoDeref,
            b"--no-no-deref" if action != Action::Rename => follow = Follow::Dereference,
            b"--create-reflog" | b"--no-create-reflog" if matches!(action, Action::Create | Action::Update) => {
                log = arg == b"--create-reflog"
            }
            b"--message" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                message = Some(value);
            }
            b"--no-message" => message = None,
            _ if arg.starts_with(b"--message=") => message = arg.strip_prefix(b"--message="),
            _ if arg.starts_with(b"-") => return Ok(ExitStatus::Usage),
            _ => operands.push(arg),
        }
    }
    let (name, update) = match (action, operands.as_slice()) {
        (Action::Create, [name, value]) => (*name, Update::Create(value)),
        (Action::Rename, [name, dest]) => (*name, Update::Rename(dest)),
        (Action::Update, [name, value, rest @ ..]) if rest.len() <= 1 => {
            (*name, Update::Set(value, rest.first().copied()))
        }
        (Action::Delete, [name, rest @ ..]) if rest.len() <= 1 => (*name, Update::Delete(rest.first().copied())),
        _ => {
            let reason = match action {
                Action::Create => "create requires reference name and an object ID",
                Action::Rename => "rename requires old and new reference name",
                Action::Update => "update requires reference name, new value and an optional old value",
                Action::Delete => "delete requires reference name and an optional old object ID",
            };
            eprintln!("usage: {reason}");
            return Ok(ExitStatus::Usage);
        }
    };
    if message == Some(b"") {
        return Err(Error::invalid("refusing to perform update with empty message"));
    }
    super::default_config(ctx)?;
    let name = match action {
        Action::Delete => RefName::for_deletion(name)?,
        Action::Rename => qualified(name)?,
        _ => RefName::new(name)?,
    };
    if matches!(name.split_scope().0, Scope::Linked(_)) {
        return Err(Error::unsupported("cross-worktree reference update"));
    }
    let plan = Plan { name, update, follow, log, message: message.unwrap_or_default() };
    match ctx.repo.layout.format {
        Format::Sha1 => plan.publish::<Sha1>(ctx),
        Format::Sha256 => plan.publish::<Sha256>(ctx),
    }
}

enum Update<'a> {
    Create(&'a [u8]),
    Set(&'a [u8], Option<&'a [u8]>),
    Delete(Option<&'a [u8]>),
    Rename(&'a [u8]),
}

struct Plan<'a> {
    name: RefName<'a>,
    update: Update<'a>,
    follow: Follow,
    log: bool,
    message: &'a [u8],
}

fn qualified(name: &[u8]) -> Result<RefName<'_>> {
    RefName::qualified(name)
        .map_err(|_| Error::invalid(format!("invalid ref format: '{}'", String::from_utf8_lossy(name))))
}

fn rename<H: HashKind>(ctx: &Context<'_>, name: RefName<'_>, dest: RefName<'_>, message: &[u8]) -> Result<ExitStatus> {
    if matches!(dest.split_scope().0, Scope::Linked(_)) {
        return Err(Error::unsupported("cross-worktree reference rename"));
    }
    let store = refs::store::<H>(ctx)?;
    let old = String::from_utf8_lossy(name.as_bytes());
    let id = match store.read(name)? {
        Some(fori_refs::Target::Direct(id, _)) => id,
        Some(fori_refs::Target::Symbolic(_)) => {
            eprintln!("error: refname {old} is a symbolic ref, renaming it is not supported");
            return Ok(ExitStatus::Failure);
        }
        None => return Err(Error::invalid(format!("reference does not exist: '{old}'"))),
    };
    if store.read(dest)?.is_some() {
        return Err(Error::invalid(format!(
            "reference already exists: '{}'",
            String::from_utf8_lossy(dest.as_bytes())
        )));
    }
    let follow = Follow::NoDeref;
    let source = Edit { name, expected: Expected::Id(id), change: Change::Delete, follow, message };
    let target = Edit { name: dest, expected: Expected::Missing, change: Change::Set(id), follow, message };
    match refs::relocate(ctx, &[source, target]) {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => Err(e),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
    }
}

impl Plan<'_> {
    fn publish<H: HashKind>(self, ctx: &Context<'_>) -> Result<ExitStatus> {
        let resolve = |raw: &[u8], which: &str| -> Result<Id<H>> {
            match revision::resolve::<H>(ctx, raw) {
                Ok(rev) => Ok(rev.id),
                Err(e) if matches!(e.reason(), Reason::Invalid(_)) => {
                    Err(Error::invalid(format!("invalid {which}object ID: '{}'", String::from_utf8_lossy(raw))))
                }
                Err(e) => Err(e),
            }
        };
        let store = refs::store::<H>(ctx)?;
        let observe = || super::Destination::read(&*store, self.name, self.follow);
        let (before, change, expected) = match self.update {
            Update::Rename(dest) => return rename::<H>(ctx, self.name, qualified(dest)?, self.message),
            Update::Create(value) => {
                let before = observe();
                let id = resolve(value, "")?;
                if id.is_null() {
                    return Err(Error::invalid("cannot create reference with null new object ID"));
                }
                (before, Change::Set(id), Expected::Missing)
            }
            Update::Set(value, old) => {
                let before = observe();
                let id = resolve(value, "new ")?;
                let expected = match old.map(|v| resolve(v, "old ")).transpose()? {
                    None => Expected::Any,
                    Some(id) if id.is_null() => Expected::Missing,
                    Some(id) => Expected::Id(id),
                };
                (before, if id.is_null() { Change::Delete } else { Change::Set(id) }, expected)
            }
            Update::Delete(old) => {
                let before = observe();
                let expected = match old.map(|v| resolve(v, "old ")).transpose()? {
                    None => Expected::Any,
                    Some(id) if id.is_null() => {
                        return Err(Error::invalid("cannot delete reference with null old object ID"));
                    }
                    Some(id) => Expected::Id(id),
                };
                (before, Change::Delete, expected)
            }
        };
        let edit = Edit { name: self.name, expected, change, follow: self.follow, message: self.message };
        match super::publish_single(ctx, &*store, edit, self.log, before) {
            Ok(()) => Ok(ExitStatus::Success),
            Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => Err(e),
            Err(e) => {
                if matches!(self.update, Update::Delete(_)) {
                    eprintln!("error: {e}");
                } else {
                    let name = String::from_utf8_lossy(self.name.as_bytes());
                    eprintln!("error: update_ref failed for ref '{name}': {e}");
                }
                Ok(ExitStatus::Failure)
            }
        }
    }
}
