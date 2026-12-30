mod change;
mod migrate;
mod verify;
use crate::{Context, ExitStatus, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::RefName;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};
pub(crate) use verify::verify as verify_stores;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match args.split_first() {
        Some((cmd, tail)) if cmd == "verify" => verify::run(ctx, tail),
        Some((cmd, tail)) if cmd == "migrate" => migrate::run(ctx, tail),
        Some((cmd, tail)) if cmd == "list" => crate::for_each_ref::list_command(ctx, tail, "refs list"),
        Some((cmd, tail)) if cmd == "optimize" => pack(ctx, tail),
        Some((cmd, tail)) if cmd == "exists" => crate::show_ref::exists(ctx, tail),
        Some((cmd, tail)) if cmd == "create" => change::run(ctx, change::Action::Create, tail),
        Some((cmd, tail)) if cmd == "update" => change::run(ctx, change::Action::Update, tail),
        Some((cmd, tail)) if cmd == "delete" => change::run(ctx, change::Action::Delete, tail),
        Some((cmd, tail)) if cmd == "rename" => change::run(ctx, change::Action::Rename, tail),
        Some(_) => Err(Error::unsupported("refs subcommand")),
        None => Ok(ExitStatus::Usage),
    }
}

#[derive(Default)]
struct Pack {
    all: bool,
    auto: bool,
    keep: bool,
    include: Vec<fori_repo::Pattern>,
    exclude: Vec<fori_repo::Pattern>,
}

pub(crate) fn pack(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = Pack::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--all" => options.all = true,
            b"--no-all" => options.all = false,
            b"--auto" => options.auto = true,
            b"--no-auto" => options.auto = false,
            b"--prune" => options.keep = false,
            b"--no-prune" => options.keep = true,
            b"--no-include" => options.include.clear(),
            b"--no-exclude" => options.exclude.clear(),
            _ => {
                let mut parts = arg.splitn(2, |b| *b == b'=');
                let patterns = match parts.next() {
                    Some(b"--include") => &mut options.include,
                    Some(b"--exclude") => &mut options.exclude,
                    _ => return Ok(ExitStatus::Usage),
                };
                let Some(glob) = parts.next().or_else(|| args.next()) else { return Ok(ExitStatus::Usage) };
                patterns.push(fori_repo::Pattern::new(glob, false, false));
            }
        }
    }
    let result = match ctx.repo.layout.format {
        Format::Sha1 => options.apply::<Sha1>(ctx),
        Format::Sha256 => options.apply::<Sha256>(ctx),
    };
    match result {
        Err(e)
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                && matches!(e.reason(), fori_core::Reason::Locked(_)) =>
        {
            eprintln!("error: unable to compact stack: data is locked: {e}");
            Ok(ExitStatus::Negative)
        }
        Err(e) if matches!(e.reason(),fori_core::Reason::Invalid(s) if s == "entry too large") => {
            eprintln!("error: unable to compact stack: entry too large");
            Ok(ExitStatus::Negative)
        }
        Err(e) => Err(e),
        Ok(()) => Ok(ExitStatus::Success),
    }
}

impl Pack {
    fn selected(&self, name: &[u8]) -> bool {
        !self.exclude.iter().any(|pattern| pattern.matches(name))
            && (self.all
                || (self.include.is_empty() && name.starts_with(b"refs/tags/"))
                || self.include.iter().any(|pattern| pattern.matches(name)))
    }

    fn apply<H: HashKind>(&self, ctx: &Context<'_>) -> Result<()> {
        use crate::effects::refs;
        if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
            return refs::tables::<H>(ctx)?.optimize(self.auto);
        }
        let objects = ctx.objects::<H>()?;
        let mut buf = Vec::new();
        let files = refs::files::<H>(ctx)?;
        let select = |name: &[u8]| self.selected(name);
        if self.auto && !files.pack_required(select)? {
            return Ok(());
        }
        // Do not build hook input or rediscover hooks for every prune in an unhooked repository.
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        let event = "reference-transaction";
        let active = hooks.configured(event)?.next().is_some() || hooks.find(event).is_some();
        let mut proposal = refs::Move::<H>::checked(ctx, &[], b"", fori_refs::LogPolicy::Existing)?;
        files.pack_with_hook(
            !self.keep,
            select,
            |id| refs::cached_peel(&objects, id, &mut buf),
            active.then(|| proposal.pack_hook()),
        )
    }
}

pub(crate) fn previous<H: HashKind>(ctx: &Context<'_>, count: usize) -> Result<Option<Vec<u8>>> {
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let log = refs.reflog(RefName::new(b"HEAD")?)?;
    let mut moves = log.entries().rev().filter_map(|entry| {
        let tail = entry.message.strip_prefix(b"checkout: moving from ")?;
        let end = tail.windows(4).position(|w| w == b" to ")?;
        tail.get(..end)
    });
    Ok(moves.nth(count).map(<[u8]>::to_vec))
}

pub(crate) fn branch_name(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    let expanded = if let Some(digits) = input.strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}"))
        && let Some(n) = revision::number(digits).ok().and_then(|n| n.checked_sub(1))
    {
        match ctx.repo.layout.format {
            Format::Sha1 => previous::<Sha1>(ctx, n)?,
            Format::Sha256 => previous::<Sha256>(ctx, n)?,
        }
    } else {
        None
    };
    validate_branch(input, expanded.as_deref().unwrap_or(input))
}

fn validate_branch(input: &[u8], name: &[u8]) -> Result<Vec<u8>> {
    let full = [b"refs/heads/".as_slice(), name].concat();
    if input.starts_with(b"-") || name == b"HEAD" || RefName::new(&full).is_err() {
        return Err(Error::invalid(format!("'{}' is not a valid branch name", String::from_utf8_lossy(input))));
    }
    Ok(full)
}

pub(crate) fn check(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [flag, value] = args
        && flag == "--branch"
    {
        let full = branch_name(ctx, value.as_bytes())?;
        ctx.line(full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?)?;
        return Ok(ExitStatus::Success);
    }
    check_format(ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [flag, value] = args
        && flag == "--branch"
    {
        validate_branch(value.as_bytes(), value.as_bytes())?;
        ctx.out.write_all(value.as_bytes()).and_then(|()| ctx.out.write_all(b"\n")).map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    check_format(ctx.out, args)
}

fn check_format(out: &mut dyn std::io::Write, args: &[OsString]) -> Result<ExitStatus> {
    let Some((value, options)) = args.split_last() else { return Ok(ExitStatus::Usage) };
    if value.as_bytes().starts_with(b"-") {
        return Ok(ExitStatus::Usage);
    }
    let (mut normalize, mut single, mut pattern) = (false, false, false);
    for option in options {
        match option.as_bytes() {
            b"--normalize" | b"--print" => normalize = true,
            b"--allow-onelevel" => single = true,
            b"--no-allow-onelevel" => single = false,
            b"--refspec-pattern" => pattern = true,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let mut collapsed = Vec::new();
    let mut name = value.as_bytes();
    if normalize {
        for &byte in name {
            if byte != b'/' || (!collapsed.is_empty() && collapsed.last() != Some(&b'/')) {
                collapsed.push(byte);
            }
        }
        name = &collapsed;
    }
    let valid = match (pattern, single) {
        (true, true) => RefName::check_onelevel_pattern(name),
        (true, false) => RefName::check_pattern(name),
        (false, true) => RefName::new(name).map(drop),
        (false, false) => RefName::qualified(name).map(drop),
    };
    if valid.is_err() {
        return Ok(ExitStatus::Failure);
    }
    if normalize {
        out.write_all(name).and_then(|()| out.write_all(b"\n")).map_err(crate::output_error)?;
    }
    Ok(ExitStatus::Success)
}
