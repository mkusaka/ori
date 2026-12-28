use crate::{
    Context, ExitStatus, config,
    transfer::config::{names, urls},
};
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|arg| arg.as_bytes()).peekable();
    let verbose = args.next_if(|arg| matches!(*arg, b"-v" | b"--verbose")).is_some();
    match args.next() {
        None => show(ctx, verbose),
        Some(b"add") => add(ctx, &args.collect::<Vec<_>>()),
        Some(b"set-url") => set_url(ctx, &args.collect::<Vec<_>>()),
        Some(b"rename") => match (args.next(), args.next(), args.next()) {
            (Some(old), Some(new), None) => change(ctx, old, Some(new)),
            _ => Ok(ExitStatus::Usage),
        },
        Some(b"remove" | b"rm") => match (args.next(), args.next()) {
            (Some(old), None) => change(ctx, old, None),
            _ => Ok(ExitStatus::Usage),
        },
        Some(b"get-url") => {
            let mut push = false;
            let mut all = false;
            let mut name = None;
            let mut options = true;
            for arg in args {
                match arg {
                    b"--" if options => options = false,
                    b"--push" if options => push = true,
                    b"--all" if options => all = true,
                    [b'-', ..] if options => return Ok(ExitStatus::Usage),
                    _ if name.is_none() => name = Some(arg),
                    _ => return Ok(ExitStatus::Usage),
                }
            }
            let Some(name) = name else { return Ok(ExitStatus::Usage) };
            if !names(&ctx.repo.config).contains(name) {
                let _ = writeln!(io::stderr().lock(), "error: No such remote '{}'", String::from_utf8_lossy(name));
                return Ok(ExitStatus::NoMatch);
            }
            for url in urls(&ctx.repo.config, name, push, true)? {
                ctx.line(&url)?;
                if !all {
                    break;
                }
            }
            Ok(ExitStatus::Success)
        }
        Some(_) => Err(Error::unsupported("remote subcommand")),
    }
}

fn exists(name: &[u8]) -> ExitStatus {
    eprintln!("error: remote {} already exists.", String::from_utf8_lossy(name));
    ExitStatus::AlreadyExists
}

fn missing(name: &[u8]) -> ExitStatus {
    eprintln!("error: No such remote '{}'", String::from_utf8_lossy(name));
    ExitStatus::NoMatch
}

fn validate(name: &[u8]) -> Result<()> {
    fori_refs::RefName::qualified(&[b"refs/remotes/", name, b"/HEAD"].concat())?;
    Ok(())
}

fn add(ctx: &Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    let (tags, args) = match args {
        [opt @ (b"--no-tags" | b"--tags"), rest @ ..] => (Some(*opt), rest),
        _ => (None, args),
    };
    let [name, url] = args else { return Ok(ExitStatus::Usage) };
    if name.starts_with(b"-") {
        return Err(Error::unsupported("remote add option"));
    }
    validate(name)?;
    if names(&ctx.repo.config).contains(*name) {
        return Ok(exists(name));
    }
    let set = |field: &[u8], value: &[u8]| config::set_local(ctx, &[b"remote.", *name, field].concat(), Some(value));
    set(b".url", url)?;
    set(b".fetch", &[b"+refs/heads/*:refs/remotes/", *name, b"/*"].concat())?;
    if let Some(tags) = tags {
        set(b".tagOpt", tags)?;
    }
    Ok(ExitStatus::Success)
}

fn local(ctx: &mut Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    let args = std::iter::once(OsString::from("--local"))
        .chain(args.iter().map(|a| OsStr::from_bytes(a).to_owned()))
        .collect::<Vec<_>>();
    config::run(ctx, &args)
}

fn set_url(ctx: &mut Context<'_>, mut args: &[&[u8]]) -> Result<ExitStatus> {
    let (mut push, mut append, mut delete) = (false, false, false);
    while let [opt, rest @ ..] = args {
        match *opt {
            b"--push" => push = true,
            b"--add" => append = true,
            b"--delete" => delete = true,
            _ => break,
        }
        args = rest;
    }
    let [name, url, tail @ ..] = args else { return Ok(ExitStatus::Usage) };
    if name.starts_with(b"-") || append && delete || tail.len() > 1 || (append || delete) && !tail.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    if !names(&ctx.repo.config).contains(*name) {
        return Ok(missing(name));
    }
    let field: &[u8] = if push { b".pushurl" } else { b".url" };
    let key = [b"remote.", *name, field].concat();
    if append {
        return local(ctx, &[b"--add", &key, url]);
    }
    if let Some(pattern) = if delete { Some(*url) } else { tail.first().copied() } {
        let raw = pattern.strip_prefix(b"^").unwrap_or(pattern);
        let raw = raw.strip_suffix(b"$").unwrap_or(raw);
        if raw.iter().any(|b| b".^$*?+()[]{}|\\".contains(b)) || pattern.starts_with(b"!") {
            return Err(Error::unsupported("remote URL expression"));
        }
        let matches = |v: &&[u8]| match (pattern.starts_with(b"^"), pattern.ends_with(b"$")) {
            (true, true) => *v == raw,
            (true, false) => v.starts_with(raw),
            (false, true) => v.ends_with(raw),
            _ => raw.is_empty() || v.windows(raw.len()).any(|w| w == raw),
        };
        let values =
            ctx.repo.config.entries().filter_map(|(_, k, v)| (k == key).then_some(v).flatten()).collect::<Vec<_>>();
        if !delete {
            if !values.iter().any(matches) {
                return Err(Error::invalid(format!("No such URL found: {}", String::from_utf8_lossy(pattern))));
            }
            return local(ctx, &[&key, url, pattern]);
        }
        if !push && values.iter().all(matches) {
            return Err(Error::invalid("Will not delete all non-push URLs"));
        }
        if !values.iter().any(matches) {
            return Ok(ExitStatus::Success);
        }
        return local(ctx, &[b"--unset-all", &key, url]);
    }
    local(ctx, &[&key, url])
}

fn change(ctx: &mut Context<'_>, old: &[u8], new: Option<&[u8]>) -> Result<ExitStatus> {
    let remotes = names(&ctx.repo.config);
    if !remotes.contains(old) {
        return Ok(missing(old));
    }
    validate(old)?;
    if let Some(new) = new {
        validate(new)?;
        if remotes.contains(new) {
            return Ok(exists(new));
        }
    }
    let section = [b"remote.", old].concat();
    let fetch = [&section[..], b".fetch"].concat();
    let default = |name: &[u8]| [b"+refs/heads/*:refs/remotes/", name, b"/*"].concat();
    let prefix = [b"refs/remotes/", old, b"/"].concat();
    let mut tracking = false;
    let mut settings = Vec::new();
    for (_, key, value) in ctx.repo.config.entries() {
        if key == fetch {
            if tracking || value != Some(&default(old)) {
                return Err(Error::unsupported("changing a remote with custom fetch mappings"));
            }
            tracking = true;
        } else if key.starts_with(b"remote.")
            && key.ends_with(b".fetch")
            && let Some(raw) = value
        {
            let spec = crate::transfer::refspec::Spec::fetch(raw)?;
            if let Some(dst) = spec.destination {
                let root = dst.split(|&c| c == b'*').next().unwrap_or_default();
                if root.starts_with(&prefix) || prefix.starts_with(root) {
                    return Err(Error::unsupported("shared remote tracking references"));
                }
            }
        }
        if value != Some(old) {
            continue;
        }
        if key == b"remote.pushdefault" || key.starts_with(b"branch.") && key.ends_with(b".pushremote") {
            settings.push(key.to_vec());
        } else if key.starts_with(b"branch.")
            && let Some(branch) = key.strip_suffix(b".remote")
        {
            settings.push(key.to_vec());
            if new.is_none() {
                settings.push([branch, b".merge"].concat());
            }
        }
    }
    if tracking {
        let target = new.map(|name| [b"refs/remotes/", name, b"/"].concat());
        match ctx.repo.layout.format {
            fori_core::Format::Sha1 => move_tracking::<fori_core::Sha1>(ctx, &prefix, target.as_deref())?,
            fori_core::Format::Sha256 => move_tracking::<fori_core::Sha256>(ctx, &prefix, target.as_deref())?,
        }
    }
    if let Some(new) = new {
        let renamed = [b"remote.", new].concat();
        let status = local(ctx, &[b"--rename-section", &section, &renamed])?;
        if !matches!(status, ExitStatus::Success) {
            return Ok(status);
        }
        if tracking {
            config::set_local(ctx, &[&renamed[..], b".fetch"].concat(), Some(&default(new)))?;
        }
    } else {
        config::remove_local(ctx, &section)?;
    }
    for key in settings {
        config::set_local(ctx, &key, new)?;
    }
    Ok(ExitStatus::Success)
}

fn move_tracking<H: fori_core::HashKind>(ctx: &Context<'_>, prefix: &[u8], target: Option<&[u8]>) -> Result<()> {
    use crate::effects::refs;
    use fori_refs::{Change, Edit, Expected, Follow, RefName};
    let store = refs::store::<H>(ctx)?;
    let mut arena = Vec::new();
    let mut rows = Vec::new();
    crate::ranges::ref_pages(&*store, prefix, |page| {
        for row in page.rows() {
            let mut save = |name: &[u8]| -> Result<_> {
                let suffix =
                    name.strip_prefix(prefix).ok_or_else(|| Error::unsupported("external remote symbolic target"))?;
                let start = arena.len();
                arena.extend_from_slice(name);
                let end = arena.len();
                if let Some(target) = target {
                    arena.extend_from_slice(target);
                    arena.extend_from_slice(suffix);
                }
                Ok((start..end, end..arena.len()))
            };
            rows.push((save(row.name)?, row.symbolic.map(save).transpose()?, row.id));
        }
        Ok(())
    })?;
    let name = |range| RefName::qualified(arena.get(range).ok_or_else(|| Error::invalid("invalid tracking name"))?);
    let mut edits = Vec::new();
    for ((old, new), symbolic, id) in rows {
        let expected = match &symbolic {
            Some((old, _)) => Expected::Symbolic(name(old.clone())?),
            None => Expected::Id(id),
        };
        edits.push(Edit { name: name(old)?, change: Change::Delete, expected, follow: Follow::NoDeref, message: b"" });
        if target.is_some() {
            let change = match symbolic {
                Some((_, new)) => Change::Symbolic(name(new)?),
                None => Change::Set(id),
            };
            edits.push(Edit {
                name: name(new)?,
                change,
                expected: Expected::Missing,
                follow: Follow::NoDeref,
                message: b"remote rename",
            });
        }
    }
    if !edits.is_empty() {
        refs::publish(ctx, &*store, &edits, false)?;
    }
    Ok(())
}

fn show(ctx: &mut Context<'_>, verbose: bool) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let mut lines = Vec::new();
    for name in names(config) {
        if !verbose {
            lines.push(name.to_vec());
            continue;
        }
        let mut fetch = [name, b"\t"].concat();
        if let Some(url) = urls(config, name, false, false)?.first() {
            fetch.extend_from_slice(url);
            fetch.extend_from_slice(b" (fetch)");
            let key = [b"remote.", name, b".partialclonefilter"].concat();
            if let Some((_, _, Some(filter))) = config.entries().rev().find(|(_, k, _)| *k == key) {
                fetch.extend_from_slice(b" [");
                fetch.extend_from_slice(filter);
                fetch.push(b']');
            }
        }
        lines.push(fetch);
        for url in urls(config, name, true, false)? {
            lines.push([name, b"\t", &url, b" (push)"].concat());
        }
    }
    for line in lines {
        ctx.line(&line)?;
    }
    Ok(ExitStatus::Success)
}
