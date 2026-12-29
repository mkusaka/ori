//! Pull keeps fetch's ref transaction separate from integration. Reopen
//! the object store after fetch so the new pack index is visible.
use crate::{Context, ExitStatus, effects::refs, fetch, merge, ranges, revision, sequence::rebase, switch};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{ffi::OsString, fs, os::unix::ffi::OsStrExt};

mod autostash;

#[derive(Clone, Copy, PartialEq)]
enum Ff {
    Allow,
    Never,
    Only,
}

#[derive(Default)]
struct Options {
    fetch: Vec<OsString>,
    merge: Vec<OsString>,
    rebase_args: Vec<OsString>,
    rebase: Option<bool>,
    ff: Option<Ff>,
    autostash: Option<bool>,
    dry: bool,
}

fn rebase_mode(value: Option<&[u8]>) -> Result<bool> {
    match value {
        Some(b"merges" | b"m" | b"interactive" | b"i") => Err(Error::unsupported("pull rebase mode")),
        _ => fori_repo::config_boolean(value),
    }
}

impl Options {
    fn parse(ctx: &Context<'_>, args: &[OsString], branch: Option<&[u8]>) -> Result<Self> {
        let mut opts = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_bytes() {
                b"--" => {
                    opts.fetch.push(arg.clone());
                    opts.fetch.extend(args.cloned());
                    break;
                }
                b"-q" | b"--quiet" => {
                    opts.fetch.push(arg.clone());
                    opts.merge.push(arg.clone());
                    opts.rebase_args.push(arg.clone());
                }
                b"--ff-only" => opts.ff = Some(Ff::Only),
                b"--no-ff" => opts.ff = Some(Ff::Never),
                b"--ff" => opts.ff = Some(Ff::Allow),
                b"--rebase" | b"-r" => opts.rebase = Some(true),
                b"--no-rebase" => opts.rebase = Some(false),
                b"--autostash" => opts.autostash = Some(true),
                b"--no-autostash" => opts.autostash = Some(false),
                b"--dry-run" => {
                    opts.dry = true;
                    opts.fetch.push(arg.clone());
                }
                b"--no-stat"
                | b"--stat"
                | b"-n"
                | b"--squash"
                | b"--no-squash"
                | b"--commit"
                | b"--no-commit"
                | b"--no-edit"
                | b"--edit"
                | b"--allow-unrelated-histories"
                | b"--signoff"
                | b"--no-verify" => opts.merge.push(arg.clone()),
                b"--strategy" | b"-s" | b"-X" | b"--strategy-option" => {
                    opts.merge.push(arg.clone());
                    opts.merge.push(args.next().ok_or_else(|| Error::invalid("missing strategy"))?.clone());
                }
                raw if raw.starts_with(b"--strategy=") || raw.starts_with(b"-X") => opts.merge.push(arg.clone()),
                raw if let Some(value) = raw.strip_prefix(b"--rebase=") => {
                    opts.rebase = Some(rebase_mode(Some(value))?)
                }
                _ => opts.fetch.push(arg.clone()),
            }
        }
        let config = &ctx.repo.config;
        if opts.ff.is_none()
            && let Some(value) = config.raw("pull.ff")
        {
            opts.ff = Some(match value {
                Some(b"only") if opts.rebase.is_none() => Ff::Only,
                Some(b"only") => Ff::Allow,
                _ if fori_repo::config_boolean(value)? => Ff::Allow,
                _ => Ff::Never,
            });
        }
        if opts.rebase.is_none() {
            let setting = branch
                .and_then(|name| {
                    let key = [b"branch.".as_slice(), name, b".rebase"].concat();
                    config.entries().rev().find(|(_, k, _)| *k == key).map(|(_, _, v)| v)
                })
                .or_else(|| config.raw("pull.rebase"));
            opts.rebase = setting.map(rebase_mode).transpose()?;
        }
        if opts.ff == Some(Ff::Only) {
            opts.rebase = Some(false);
        }
        if opts.autostash.is_none() {
            opts.autostash = Some(config.boolean("pull.autostash", false)?);
        }
        if opts.autostash == Some(true) {
            autostash::check(ctx)?;
        }
        if let Some(ff) = opts.ff {
            opts.merge.push(
                match ff {
                    Ff::Allow => "--ff",
                    Ff::Never => "--no-ff",
                    Ff::Only => "--ff-only",
                }
                .into(),
            );
        }
        if opts.rebase == Some(true) {
            opts.merge.push("--ff-only".into());
        }
        opts.merge.push("FETCH_HEAD".into());
        Ok(opts)
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    match ctx.repo.layout.format {
        Format::Sha1 => pull::<Sha1>(ctx, args),
        Format::Sha256 => pull::<Sha256>(ctx, args),
    }
}

fn target<H: HashKind>(ctx: &Context<'_>) -> Result<Id<H>> {
    let path = ctx.repo.layout.git_dir.join("FETCH_HEAD");
    let data = fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
    let mut heads = data.split(|&b| b == b'\n').filter_map(|line| {
        let mut fields = line.splitn(3, |&b| b == b'\t');
        let hex = fields.next()?;
        fields.next()?.is_empty().then_some(hex)
    });
    let id = heads.next().and_then(Id::from_hex).ok_or_else(|| Error::invalid("no merge candidate in FETCH_HEAD"))?;
    if heads.next().is_some() {
        return Err(Error::invalid("cannot integrate multiple heads"));
    }
    Ok(id)
}

fn pull<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let head = refs::store::<H>(ctx)?.resolve(RefName::new(b"HEAD")?)?;
    let mut opts = Options::parse(ctx, args, head.name.strip_prefix(b"refs/heads/"))?;
    let action = fetch::action(b"pull", args);
    merge::preflight_pull(ctx, &opts.merge)?;
    if opts.rebase == Some(true) {
        opts.rebase_args.extend(["--onto".into(), "FETCH_HEAD".into(), "FETCH_HEAD".into()]);
        rebase::preflight_pull(ctx, &opts.rebase_args)?;
    }
    // Git builtin/pull.c: run_fetch is a child whose failures collapse
    // to one. The merge/rebase child's own status is returned unchanged.
    match fetch::run_as(ctx, &opts.fetch, &action) {
        Ok(ExitStatus::Success) if opts.dry => return Ok(ExitStatus::Success),
        Ok(ExitStatus::Success) => (),
        Ok(_) => return Ok(ExitStatus::Failure),
        Err(error) if matches!(error.reason(), fori_core::Reason::Unsupported(_)) => return Err(error),
        Err(error) => {
            eprintln!("fatal: {error}");
            return Ok(ExitStatus::Failure);
        }
    }
    let next = target::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let Some(before) = head.id else {
        let tree = revision::tree(&objects, next, &mut Vec::new())?;
        if !switch::transition(ctx, &objects, None, tree, switch::Operation::Switch, false)? {
            return Ok(ExitStatus::Failure);
        }
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            change: Change::Set(next),
            expected: Expected::Missing,
            follow: Follow::Dereference,
            message: b"initial pull",
        };
        refs::publish(ctx, &*refs::store::<H>(ctx)?, &[edit], false)?;
        return Ok(ExitStatus::Success);
    };
    let mut graph = ranges::history(ctx, &objects)?;
    let forward = graph.is_ancestor(before, next)?;
    if !forward
        && !graph.is_ancestor(next, before)?
        && (opts.ff == Some(Ff::Only) || opts.ff.is_none() && opts.rebase.is_none())
    {
        return Err(Error::invalid("Not possible to fast-forward, aborting."));
    }
    let saved = if opts.autostash == Some(true) && before != next {
        autostash::Saved::create(ctx, &objects, before)?
    } else {
        None
    };
    let status = if opts.rebase == Some(true) && !forward {
        for arg in opts.rebase_args.iter_mut().rev().take(2) {
            *arg = next.to_string().into();
        }
        rebase::pull(ctx, &opts.rebase_args, &action)?
    } else {
        merge::pull(ctx, &opts.merge, &action)?
    };
    if status == ExitStatus::Success
        && let Some(saved) = saved
    {
        saved.apply(ctx)?;
    }
    Ok(status)
}
