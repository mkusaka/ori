mod tracking;
use crate::{Context, ExitStatus, config, effects::refs, ranges, refs::branch_name, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::{ffi::OsString, fs, io::ErrorKind, os::unix::ffi::OsStrExt, path::Path};
use tracking::Mode;

pub(super) fn handles(args: &[OsString]) -> bool {
    let mut positional = false;
    let mut list = false;
    for arg in args {
        match arg.as_bytes() {
            b"--list" | b"--show-current" | b"--all" | b"--remotes" => list = true,
            b"--delete"
            | b"--move"
            | b"--copy"
            | b"--edit-description"
            | b"--unset-upstream"
            | b"--force"
            | b"--track"
            | b"--no-track"
            | b"--create-reflog" => return true,
            opt if opt.starts_with(b"--set-upstream-to") || opt.starts_with(b"--track=") => return true,
            opt if opt.starts_with(b"--") && opt != b"--" => list = true,
            [b'-', flags @ ..] => {
                if flags.iter().any(|c| b"dDmMcCftu".contains(c)) {
                    return true;
                }
                list |= flags.iter().any(|c| b"lar".contains(c));
            }
            _ => positional = true,
        }
    }
    positional && !list
}

#[derive(Default)]
struct Options<'a> {
    delete: bool,
    force: bool,
    log: bool,
    quiet: bool,
    track: Mode,
    upstream: Option<&'a [u8]>,
    unset: bool,
    describe: bool,
    names: Vec<&'a [u8]>,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                opts.names.extend(args);
                break;
            }
            b"--delete" => opts.delete = true,
            b"--force" => opts.force = true,
            b"--create-reflog" => opts.log = true,
            b"--no-track" => opts.track = Mode::None,
            b"--track" | b"--track=direct" => opts.track = Mode::Direct,
            b"--track=inherit" => opts.track = Mode::Inherit,
            b"--unset-upstream" => opts.unset = true,
            b"--edit-description" => opts.describe = true,
            b"--set-upstream-to" | b"-u" => {
                opts.upstream = Some(args.next().ok_or_else(|| Error::invalid("missing upstream"))?);
            }
            [b'-', b'u', target @ ..] => opts.upstream = Some(target),
            arg if arg.starts_with(b"--set-upstream-to=") => opts.upstream = arg.strip_prefix(b"--set-upstream-to="),
            b"--quiet" => opts.quiet = true,
            [b'-', flags @ ..] if !flags.is_empty() => {
                for &flag in flags {
                    match flag {
                        b'd' => opts.delete = true,
                        b'D' => {
                            opts.force = true;
                            opts.delete = true;
                        }
                        b'f' => opts.force = true,
                        b't' => opts.track = Mode::Direct,
                        b'q' => opts.quiet = true,
                        _ => return Err(Error::unsupported("branch option")),
                    }
                }
            }
            _ => opts.names.push(arg),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => change::<Sha1>(ctx, &opts),
        Format::Sha256 => change::<Sha256>(ctx, &opts),
    }
}

fn change<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    if opts.describe {
        return description(ctx, &*store, opts);
    }
    if opts.upstream.is_some() || opts.unset {
        if opts.upstream.is_some() && opts.unset {
            return Ok(ExitStatus::Usage);
        }
        return tracking::update(ctx, &*store, opts);
    }
    if opts.delete {
        return delete(ctx, &*store, opts);
    }
    let [short, rest @ ..] = opts.names.as_slice() else { return Ok(ExitStatus::Usage) };
    if rest.len() > 1 {
        return Ok(ExitStatus::Usage);
    }
    let full = branch_name(ctx, short)?;
    let name = RefName::new(&full)?;
    let existing = store.read(name)?.is_some();
    if existing && !opts.force {
        return Err(Error::invalid("a branch with that name already exists"));
    }
    if existing && in_use(ctx, &*store, &full)? {
        return Err(Error::invalid("cannot force update a branch in use"));
    }
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let start = rest.first().copied().unwrap_or_else(|| head.name.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD"));
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?;
    let tracking = tracking::plan::<H>(ctx, short, start, opts.track)?;
    let id = ranges::commit(ctx, &ctx.objects::<H>()?, start)?;
    let prefix = if existing { b"branch: Reset to ".as_slice() } else { b"branch: Created from " };
    let edit = Edit {
        name,
        expected: if existing { Expected::Any } else { Expected::Missing },
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &[prefix, start].concat(),
    };
    refs::publish(ctx, &*store, &[edit], opts.log)?;
    if let Some(plan) = tracking {
        plan.install(ctx, short, opts.quiet)?;
    }
    Ok(ExitStatus::Success)
}

fn delete<H: HashKind>(ctx: &mut Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    if opts.names.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let objects = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let mut result = ExitStatus::Success;
    let mut names = Vec::new();
    let mut messages = Vec::new();
    let mut sections = Vec::new();
    for &short in &opts.names {
        let full = branch_name(ctx, short)?;
        let name = RefName::new(&full)?;
        if in_use(ctx, store, &full)? {
            eprintln!("error: cannot delete branch '{}' in use", String::from_utf8_lossy(short));
            result = ExitStatus::Failure;
            continue;
        }
        let id = match store.read(name)? {
            Some(Target::Direct(id, _)) => id,
            Some(Target::Symbolic(_)) => return Err(Error::unsupported("delete symbolic branch")),
            None => {
                eprintln!("error: branch '{}' not found", String::from_utf8_lossy(short));
                result = ExitStatus::Failure;
                continue;
            }
        };
        let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?;
        if !opts.force
            && !ranges::history(ctx, &objects)?.is_ancestor(
                id,
                tracking::upstream(&ctx.repo.config, store, short)?
                    .or(head.id)
                    .ok_or_else(|| Error::invalid("missing HEAD"))?,
            )?
        {
            eprintln!("error: the branch '{}' is not fully merged", String::from_utf8_lossy(short));
            result = ExitStatus::Failure;
            continue;
        }
        if !opts.quiet {
            let hex = id.hex();
            let abbrev = revision::abbreviated(&objects, id, &hex, minimum)?;
            messages.push([b"Deleted branch ".as_slice(), short, b" (was ", abbrev, b")."].concat());
        }
        let section = [b"branch.".as_slice(), short].concat();
        if ctx.repo.config.entries().any(|(_, k, _)| k.rsplitn(2, |&c| c == b'.').nth(1) == Some(&section)) {
            sections.push(section);
        }
        names.push(refs::UnconditionalDelete(full));
    }
    refs::delete_names(ctx, store, &names)?;
    for section in sections {
        config::remove_local(ctx, &section)?;
    }
    for message in messages {
        ctx.line(&message)?;
    }
    Ok(result)
}

fn description<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<ExitStatus> {
    use config::editor;
    if opts.delete || opts.upstream.is_some() || opts.unset || opts.names.len() > 1 {
        return Ok(ExitStatus::Usage);
    }
    let full = match opts.names.first() {
        Some(name) => branch_name(ctx, name)?,
        None => store.resolve(RefName::new(b"HEAD")?)?.name,
    };
    let short =
        full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("cannot give description to detached HEAD"))?;
    if store.resolve(RefName::new(&full)?)?.id.is_none() {
        eprintln!("error: no branch named '{}'", String::from_utf8_lossy(short));
        return Ok(ExitStatus::Failure);
    }
    let key = [b"branch.".as_slice(), short, b".description"].concat();
    let old = ctx.repo.config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v);
    let mut template = old.unwrap_or_default().to_vec();
    if !template.ends_with(b"\n") {
        template.push(b'\n');
    }
    let c = editor::comment(ctx)?;
    // Git builtin/branch.c:edit_branch_description.
    template.extend_from_slice(
        &[
            c,
            b" Please edit the description for the branch\n",
            c,
            b"   ",
            short,
            b"\n",
            c,
            b" Lines starting with '",
            c,
            b"' will be stripped.\n",
        ]
        .concat(),
    );
    let raw = match editor::edit(ctx, "EDIT_DESCRIPTION", &template) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::Failure);
        }
    };
    let mut value = Vec::new();
    editor::strip(&raw, Some(c), &mut value);
    if !value.is_empty() || old.is_some() {
        config::set_local(ctx, &key, (!value.is_empty()).then_some(value.as_slice()))?;
    }
    Ok(ExitStatus::Success)
}

fn in_use<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, branch: &[u8]) -> Result<bool> {
    let common = &ctx.repo.layout.common_dir;
    let main = if common == &ctx.repo.layout.git_dir { b"HEAD".as_slice() } else { b"main-worktree/HEAD" };
    if store.resolve(RefName::new(main)?)?.name == branch || operation(common, branch)? {
        return Ok(true);
    }
    let path = common.join("worktrees");
    let entries = match fs::read_dir(&path) {
        Ok(iter) => iter,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("read", &path, e))?;
        if !entry.file_type().map_err(|e| Error::io("stat", entry.path(), e))?.is_dir() {
            continue;
        }
        let head = [b"worktrees/".as_slice(), entry.file_name().as_bytes(), b"/HEAD"].concat();
        if store.resolve(RefName::new(&head)?)?.name == branch || operation(&entry.path(), branch)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn operation(dir: &Path, branch: &[u8]) -> Result<bool> {
    for file in ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START", "rebase-merge/update-refs"] {
        let path = dir.join(file);
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read", path, e)),
        };
        if data.split(|&b| b == b'\n').any(|line| line == branch || Some(line) == branch.strip_prefix(b"refs/heads/")) {
            return Ok(true);
        }
    }
    Ok(false)
}
