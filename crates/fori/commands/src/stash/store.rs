use super::{
    Change, Context, Error, ExitStatus, Expected, Follow, HashKind, Id, OsStrExt, OsString, Recovery, RefName,
    RefStore, Result, STASH, refs, revision,
};
use fori_refs::{Edit, Target};

const STORE: &[u8] = b"usage: git stash store [(-m | --message) <message>] [-q | --quiet] <commit>

    -q, --[no-]quiet      be quiet
    -m, --[no-]message <message>
                          stash message
";
const CLEAR: &str = "usage: git stash clear\n\n";

pub(super) fn tip<H: HashKind>(store: &dyn RefStore<H>) -> Result<Option<Id<H>>> {
    direct(store, RefName::new(STASH)?)
}

pub(super) fn direct<H: HashKind>(store: &dyn RefStore<H>, name: RefName<'_>) -> Result<Option<Id<H>>> {
    match store.read(name)? {
        None => Ok(None),
        Some(Target::Direct(id, _)) => Ok(Some(id)),
        Some(Target::Symbolic(_)) => {
            Err(Error::invalid(format!("refusing to update symbolic {}", String::from_utf8_lossy(name.as_bytes()))))
        }
    }
}

pub(super) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    previous: Option<Id<H>>,
    id: Id<H>,
    message: &[u8],
) -> Result<()> {
    let mut previous = previous;
    // Another push may move the stash first. Git appends to whatever is there, so read the tip again
    // and expect that one; the bound ends a publication which keeps losing the race.
    for _ in 0..64 {
        let result = append(ctx, store, previous, id, message, &[id]);
        if result.is_ok() || result.as_ref().is_err_and(|err| err.is_ref_published()) {
            return result;
        }
        let now = revision::refs::<H>(&ctx.repo.layout).and_then(|live| tip(&*live));
        match now {
            Ok(now) if now != previous && now != Some(id) => previous = now,
            _ => return result,
        }
    }
    append(ctx, store, previous, id, message, &[id])
}

// A reflog-only edit can remove the saved entry without changing refs/stash.
pub(super) fn verify<H: HashKind>(live: &dyn RefStore<H>, id: Id<H>, expected: &[Id<H>]) -> Result<()> {
    if tip(live)? != Some(id) {
        return Err(Error::invalid("refs/stash changed after publication"));
    }
    if !expected.is_empty() {
        let log = live.reflog_for_edit(RefName::new(STASH)?)?;
        let mut entries = log.checked_entries().rev();
        for &saved in expected.iter().rev() {
            if entries.next().transpose()?.is_none_or(|entry| entry.new != saved) {
                return Err(Error::invalid(format!("stash reflog no longer records saved commit {saved}")));
            }
        }
    }
    Ok(())
}

pub(super) fn append<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    previous: Option<Id<H>>,
    id: Id<H>,
    message: &[u8],
    expected: &[Id<H>],
) -> Result<()> {
    let edit = Edit {
        name: RefName::new(STASH)?,
        change: Change::Set(id),
        expected: previous.map_or(Expected::Missing, Expected::ObservedDirect),
        follow: Follow::NoDeref,
        message,
    };
    let result = refs::publish(ctx, store, &[edit], true);
    // A reftable reader opened before publication still sees its original snapshot.
    let expected = if result.is_err() { std::slice::from_ref(&id) } else { expected };
    let checked = revision::refs::<H>(&ctx.repo.layout).and_then(|live| verify(&*live, id, expected));
    if checked.is_ok() {
        return result.inspect_err(|_| drop(Recovery::new("stash@{0}", id)));
    }
    if result.is_ok() || result.as_ref().is_err_and(|err| err.is_ref_published()) {
        drop(Recovery::new("a stash commit", id));
    }
    result?;
    eprintln!("Inspect 'git stash list' before retrying.");
    checked.map_err(Error::after_ref_publication)
}

pub(super) fn clear<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    match args.first().map(|a| a.as_bytes()) {
        None => (),
        Some(b"--" | b"--end-of-options") if args.len() == 1 => (),
        Some([b'-', b'h', ..] | b"--help" | b"--help-all") => {
            ctx.out.write_all(CLEAR.as_bytes()).map_err(crate::output_error)?;
            return Ok(ExitStatus::Success);
        }
        Some(arg) if arg.len() > 1 && arg.starts_with(b"-") && !matches!(arg, b"--" | b"--end-of-options") => {
            let (kind, name) =
                if let Some(name) = arg.strip_prefix(b"--") { ("option", name) } else { ("switch", &arg[1..2]) };
            eprint!("error: unknown {kind} `{}'\n{CLEAR}", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        _ => {
            eprintln!("error: git stash clear with arguments is unimplemented");
            return Ok(ExitStatus::Fatal);
        }
    }
    if let Some(id) = tip(store)? {
        let edit = Edit {
            name: RefName::new(STASH)?,
            change: Change::Delete,
            expected: Expected::Direct(id),
            follow: Follow::NoDeref,
            message: b"",
        };
        refs::publish(ctx, store, &[edit], false)?;
    }
    Ok(ExitStatus::Success)
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    let mut quiet = false;
    let mut message = None;
    let mut revision = None;
    let mut extra = false;
    let mut literal = false;
    while let Some(arg) = args.next() {
        // KEEP_UNKNOWN_OPT leaves the first unknown switch and its suffix as one operand.
        let Some(mut flag) = arg.strip_prefix(b"-").filter(|s| !literal && !s.is_empty()) else {
            extra |= revision.replace(arg).is_some();
            continue;
        };
        if arg.starts_with(b"--") {
            flag = arg;
        } else {
            while let Some(rest) = flag.strip_prefix(b"q") {
                quiet = true;
                flag = rest;
            }
            if flag.starts_with(b"-") {
                extra |= revision.replace(arg).is_some();
                continue;
            }
        }
        match flag {
            b"" => (),
            b"--" => literal = true,
            b"--quiet" | b"--no-quiet" => quiet = flag == b"--quiet",
            b"--no-message" => message = None,
            b"--message" | b"m" => {
                let Some(value) = args.next() else {
                    let label = if flag == b"m" { "switch `m'" } else { "option `message'" };
                    eprintln!("error: {label} requires a value");
                    return Ok(ExitStatus::Usage);
                };
                message = Some(value);
            }
            b"--help" | b"--help-all" | [b'h', ..] => {
                ctx.line(STORE)?;
                return Ok(ExitStatus::Success);
            }
            _ if let Some(value) = flag.strip_prefix(b"--message=").or_else(|| flag.strip_prefix(b"m")) => {
                message = Some(value)
            }
            _ if let Some(eq) = arg.iter().position(|&b| b == b'=')
                && matches!(&arg[..eq], b"--quiet" | b"--no-quiet" | b"--no-message") =>
            {
                eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(&arg[2..eq]));
                return Ok(ExitStatus::Usage);
            }
            _ => extra |= revision.replace(arg).is_some(),
        }
    }
    let Some(arg) = revision.filter(|_| !extra) else {
        if !quiet {
            eprintln!("\"git stash store\" requires one <commit> argument");
        }
        return Ok(ExitStatus::Fatal);
    };
    let previous = tip(store)?;
    let id = match revision::resolve::<H>(ctx, arg) {
        Ok(object) => object.id,
        Err(err) if matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
            if !quiet {
                eprintln!("Cannot update refs/stash with {}", String::from_utf8_lossy(arg));
            }
            return Ok(ExitStatus::Fatal);
        }
        Err(err) => return Err(err),
    };
    let objects = ctx.objects::<H>()?;
    super::validate(&objects, id, None)?;
    publish(ctx, store, previous, id, message.unwrap_or(b"Created via \"git stash store\"."))?;
    Ok(ExitStatus::Success)
}
