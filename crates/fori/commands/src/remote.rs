mod head;
mod query;

use crate::{
    Context, ExitStatus, config,
    transfer::config::{names, urls},
};
use fori_core::{Error, Result};
use std::{ffi::OsString, io, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|arg| arg.as_bytes()).peekable();
    let verbose = args.next_if(|arg| matches!(*arg, b"-v" | b"--verbose")).is_some();
    let command = args.next();
    // Validate even unrelated mappings before edits. Update delegates this to fetch.
    if command != Some(b"update") {
        crate::transfer::config::check_services(&ctx.repo.config, Some(&ctx.repo.layout))?;
    }
    let status = match command {
        None => show(ctx, verbose),
        Some(b"add") => add(ctx, &args.collect::<Vec<_>>()),
        Some(b"set-url") => set_url(ctx, &args.collect::<Vec<_>>()),
        Some(b"set-head") => head::run(ctx, args),
        Some(b"set-branches") => set_branches(ctx, args),
        Some(b"update") => update(ctx, verbose, args),
        Some(b"show") if args.peek().is_none() => show(ctx, verbose),
        Some(op @ (b"show" | b"prune")) => query::run(ctx, op, args),
        Some(b"rename") => {
            use std::io::IsTerminal;
            let mut progress = io::stderr().is_terminal();
            while let Some(arg) = args.next_if(|arg| matches!(*arg, b"--progress" | b"--no-progress")) {
                progress = arg == b"--progress";
            }
            match (args.next(), args.next(), args.next()) {
                (Some(old), Some(new), None) => change(ctx, old, Some(new), progress),
                _ => Ok(ExitStatus::Usage),
            }
        }
        Some(b"remove" | b"rm") => match (args.next(), args.next()) {
            (Some(old), None) => change(ctx, old, None, false),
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
                    [b'-', ..] if options => return Ok(usage(command)),
                    _ if name.is_none() => name = Some(arg),
                    _ => return Ok(usage(command)),
                }
            }
            let Some(name) = name else { return Ok(usage(command)) };
            let cfg = &ctx.repo.config;
            let remote = crate::transfer::config::remote_for_head(cfg, Some((&ctx.repo.layout, b"")), Some(name))?;
            let Some(remote) = remote.filter(|remote| remote.is_legacy() || configured(ctx, name)) else {
                return Ok(missing(name));
            };
            let selected = if push { remote.push_urls(cfg)? } else { remote.fetch_urls(cfg)? };
            for url in selected {
                ctx.line(&url)?;
                if !all {
                    break;
                }
            }
            Ok(ExitStatus::Success)
        }
        Some(name) => {
            eprintln!("error: unknown subcommand: `{}`", String::from_utf8_lossy(name));
            Ok(ExitStatus::Usage)
        }
    }?;
    Ok(if status == ExitStatus::Usage { usage(command) } else { status })
}

fn named<'a>(ctx: &'a Context<'_>, name: &'a [u8]) -> Result<crate::transfer::config::Remote<'a>> {
    crate::transfer::config::validated_remote(&ctx.repo.config, &ctx.repo.layout, Some(name))?
        .ok_or_else(|| Error::invalid("no remote configured"))
}

fn update<'a>(ctx: &mut Context<'_>, verbose: bool, args: impl Iterator<Item = &'a [u8]>) -> Result<ExitStatus> {
    let mut prune = None;
    let mut names = Vec::new();
    let mut options = true;
    for arg in args {
        match arg {
            b"--" if options => options = false,
            b"-p" | b"--prune" if options => prune = Some("--prune"),
            b"--no-prune" if options => prune = Some("--no-prune"),
            [b'-', ..] => return Ok(ExitStatus::Usage),
            _ => names.push(arg),
        }
    }
    let mut fetch: Vec<OsString> = prune.into_iter().map(OsString::from).collect();
    if verbose {
        fetch.push("-v".into());
    }
    fetch.push("--multiple".into());
    if names.is_empty() {
        names.push(b"default");
    }
    if names.last().is_some_and(|n| *n == b"default") && ctx.repo.config.raw("remotes.default").is_none() {
        names.pop();
        fetch.push("--all".into());
    }
    fetch.extend(names.into_iter().map(|name| std::ffi::OsStr::from_bytes(name).to_owned()));
    // Git runs fetch as a child and reports its nonzero status as failure.
    match crate::fetch::run(ctx, &fetch) {
        Ok(ExitStatus::Success) => Ok(ExitStatus::Success),
        Ok(_) => Ok(ExitStatus::Failure),
        Err(error) if matches!(error.reason(), fori_core::Reason::Invalid(_)) => {
            eprintln!("fatal: {error}");
            Ok(ExitStatus::Failure)
        }
        Err(error) => Err(error),
    }
}

fn usage(command: Option<&[u8]>) -> ExitStatus {
    let text = match command {
        Some(b"add") => {
            "add [<options>] <name> <url>

    -f, --[no-]fetch      fetch the remote branches
    --[no-]tags           import all tags and associated objects when fetching
                          or do not fetch any tag at all (--no-tags)
    -t, --[no-]track <branch>
                          branch(es) to track
    -m, --[no-]master <branch>
                          master branch
    --[no-]mirror[=(push|fetch)]
                          set up remote as a mirror to push to or fetch from"
        }
        Some(b"set-head") => {
            "set-head <name> (-a | --auto | -d | --delete | <branch>)\n\n    -a, --[no-]auto       set refs/remotes/<name>/HEAD according to remote\n    -d, --[no-]delete     delete refs/remotes/<name>/HEAD"
        }
        Some(b"rename") => {
            "rename [--[no-]progress] <old> <new>

    --[no-]progress       force progress reporting"
        }
        Some(b"remove" | b"rm") => "remove <name>",
        Some(b"get-url") => {
            "get-url [--push] [--all] <name>

    --[no-]push           query push URLs rather than fetch URLs
    --[no-]all            return all URLs"
        }
        Some(b"set-branches") => "set-branches [--add] <name> <branch>...",
        Some(b"set-url") => {
            "set-url [--push] <name> <newurl> [<oldurl>]
   or: git remote set-url --add <name> <newurl>
   or: git remote set-url --delete <name> <url>

    --[no-]push           manipulate push URLs
    --[no-]add            add URL
    --[no-]delete         delete URLs"
        }
        _ => return ExitStatus::Usage,
    };
    eprintln!("usage: git remote {text}\n");
    ExitStatus::Usage
}

fn exists(name: &[u8]) -> ExitStatus {
    eprintln!("error: remote {} already exists.", String::from_utf8_lossy(name));
    ExitStatus::AlreadyExists
}

fn missing(name: &[u8]) -> ExitStatus {
    eprintln!("error: No such remote '{}'", String::from_utf8_lossy(name));
    ExitStatus::NoMatch
}

pub(crate) fn validate(name: &[u8]) -> Result<()> {
    fori_refs::RefName::qualified(&[b"refs/remotes/", name, b"/HEAD"].concat())
        .map(|_| ())
        .map_err(|_| Error::invalid(format!("'{}' is not a valid remote name", String::from_utf8_lossy(name))))
}

// Like remote_is_configured(remote, 1), only repository configuration
// establishes ownership. A global remote.<name>.prune is just a default.
fn configured(ctx: &Context<'_>, name: &[u8]) -> bool {
    ctx.repo.config.entries().any(|(source, key, _)| {
        matches!(source.scope, fori_repo::Scope::Local | fori_repo::Scope::Worktree)
            && key.strip_prefix(b"remote.").and_then(|k| k.rsplitn(2, |&b| b == b'.').nth(1)) == Some(name)
    })
}

fn set_branches<'a>(ctx: &Context<'_>, args: impl Iterator<Item = &'a [u8]>) -> Result<ExitStatus> {
    let mut append = false;
    let mut options = true;
    let mut words = Vec::new();
    for arg in args {
        match arg {
            b"--" if options => options = false,
            b"--add" | b"--no-add" if options => append = arg == b"--add",
            [b'-', ..] if options => return Ok(ExitStatus::Usage),
            _ => words.push(arg),
        }
    }
    let Some((&name, branches)) = words.split_first() else { return Ok(ExitStatus::Usage) };
    if !configured(ctx, name) {
        return Ok(missing(name));
    }
    let mappings = branch_specs(name, branches, mirror(&ctx.repo.config, name)?)?;
    if !append {
        config::set_local(ctx, &[b"remote.", name, b".fetch"].concat(), None)?;
    }
    append_specs(ctx, name, &mappings)?;
    Ok(ExitStatus::Success)
}

fn mirror(config: &fori_repo::Config, name: &[u8]) -> Result<bool> {
    let key = [b"remote.", name, b".mirror"].concat();
    config
        .entries()
        .rev()
        .find(|(_, k, _)| *k == key)
        .map_or(Ok(false), |(_, _, value)| fori_repo::config_boolean(value))
}

fn branch_specs(name: &[u8], branches: &[&[u8]], mirror: bool) -> Result<Vec<Vec<u8>>> {
    let mut mappings = Vec::new();
    for &branch in branches {
        let spec = if mirror {
            [b"+refs/", branch, b":refs/", branch].concat()
        } else {
            [b"+refs/heads/", branch, b":refs/remotes/", name, b"/", branch].concat()
        };
        crate::transfer::refspec::Spec::fetch(&spec)?;
        mappings.push(spec);
    }
    Ok(mappings)
}

fn append_specs(ctx: &Context<'_>, name: &[u8], mappings: &[Vec<u8>]) -> Result<()> {
    let key = [b"remote.", name, b".fetch"].concat();
    for spec in mappings {
        config::edit_local(
            ctx,
            config::Request::Pair {
                key: &key,
                value: Some(spec),
                matcher: config::Matcher::Any,
                all: false,
                append: true,
            },
        )?;
    }
    Ok(())
}

fn add(ctx: &mut Context<'_>, args: &[&[u8]]) -> Result<ExitStatus> {
    use fori_refs::RefName;
    let mut tags = None;
    let mut fetch = false;
    let (mut mirror_fetch, mut mirror_push) = (false, false);
    let mut tracking = Vec::new();
    let mut head = None;
    let mut positional = Vec::new();
    let mut args = args.iter().copied();
    const LONG: &[&[u8]] = &[b"--fetch", b"--tags", b"--track", b"--master", b"--mirror"];
    while let Some(arg) = args.next() {
        let (word, value) = crate::options::long_spelling(arg, LONG)?;
        if value.is_some() && (matches!(word, b"--fetch" | b"--tags") || word.starts_with(b"--no-")) {
            let key = word.strip_prefix(b"--").unwrap_or(word);
            return crate::options::no_value(key.strip_prefix(b"no-").unwrap_or(key), !key.starts_with(b"no-"));
        }
        match word {
            b"--" | b"--end-of-options" => {
                positional.extend(args);
                break;
            }
            b"--no-tags" | b"--tags" => tags = Some(word),
            b"--no-no-tags" => {
                eprintln!("error: unknown option `no-no-tags'");
                return Ok(ExitStatus::Usage);
            }
            b"-f" | b"--fetch" => fetch = true,
            b"--no-fetch" => fetch = false,
            b"--mirror" => match value {
                None => {
                    eprintln!(
                        "warning: --mirror is dangerous and deprecated; please\n\t use --mirror=fetch or --mirror=push instead"
                    );
                    (mirror_fetch, mirror_push) = (true, true);
                }
                Some(b"fetch") => (mirror_fetch, mirror_push) = (true, false),
                Some(b"push") => (mirror_fetch, mirror_push) = (false, true),
                Some(_) => return Err(Error::invalid("invalid remote mirror mode")),
            },
            b"--no-mirror" => (mirror_fetch, mirror_push) = (false, false),
            b"-t" | b"--track" => {
                tracking.push(value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing branch to track"))?)
            }
            b"-m" | b"--master" => {
                head = Some(value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing remote branch"))?)
            }
            b"--no-master" => head = None,
            b"--no-track" => tracking.clear(),
            [b'-', ..] => return Err(Error::unsupported("remote add option")),
            _ => positional.push(arg),
        }
    }
    let &[name, url] = positional.as_slice() else { return Ok(ExitStatus::Usage) };
    if (mirror_fetch || mirror_push) && head.is_some() {
        return Err(Error::invalid("specifying a master branch makes no sense with --mirror"));
    }
    if mirror_push && !mirror_fetch && !tracking.is_empty() {
        return Err(Error::invalid("specifying branches to track makes sense only with fetch mirrors"));
    }
    if configured(ctx, name) {
        return Ok(exists(name));
    }
    validate(name)?;
    let nested = |a: &[u8], b: &[u8]| a.strip_prefix(b).is_some_and(|rest| rest.starts_with(b"/"));
    for other in crate::transfer::config::ordered_names(&ctx.repo.config) {
        let relation = if nested(name, other) {
            "subset"
        } else if nested(other, name) {
            "superset"
        } else {
            continue;
        };
        return Err(Error::invalid(format!(
            "remote name '{}' is a {relation} of existing remote '{}'",
            String::from_utf8_lossy(name),
            String::from_utf8_lossy(other)
        )));
    }
    let prefix = [b"refs/remotes/", name, b"/"].concat();
    let symbolic = [prefix.as_slice(), b"HEAD"].concat();
    let target = head.map(|branch| [prefix.as_slice(), branch].concat());
    let target = target.as_deref().map(RefName::qualified).transpose()?;
    let symbolic = RefName::qualified(&symbolic)?;
    if tracking.is_empty() && (!mirror_push || mirror_fetch) {
        tracking.push(b"*");
    }
    let mappings = branch_specs(name, &tracking, mirror_fetch)?;
    if fetch {
        crate::fetch::preflight_recursion(ctx, None)?;
        let remote = crate::transfer::config::remote_for_head(&ctx.repo.config, None, Some(url))?
            .ok_or_else(|| Error::invalid("no remote configured"))?;
        crate::transfer::check_url(&ctx.repo.config, &remote.url)?;
        ctx.repo.config.boolean("fetch.writecommitgraph", false)?;
    }
    let set = |field: &[u8], value: &[u8]| config::set_local(ctx, &[b"remote.", name, field].concat(), Some(value));
    set(b".url", url)?;
    append_specs(ctx, name, &mappings)?;
    if mirror_push {
        set(b".mirror", b"true")?;
    }
    if let Some(tags) = tags {
        set(b".tagOpt", tags)?;
    }
    if fetch {
        ctx.line(&[b"Updating ".as_slice(), name].concat())?;
        let repo = fori_repo::Repository::discover_with(
            &ctx.cwd,
            &fori_repo::DiscoverOptions {
                git_dir: ctx.git_dir.as_deref().map(std::path::Path::new),
                worktree: ctx.repo.layout.worktree.as_deref(),
                overrides: &ctx.overrides,
            },
        )?;
        if repo.layout.git_dir != ctx.repo.layout.git_dir {
            return Err(Error::invalid("repository changed during remote add"));
        }
        ctx.repo = repo;
        let arg = std::ffi::OsStr::from_bytes(name).to_owned();
        if crate::fetch::run(ctx, &[arg])? != ExitStatus::Success {
            return Ok(ExitStatus::Failure);
        }
    }
    if let Some(target) = target {
        match ctx.repo.layout.format {
            fori_core::Format::Sha1 => set_head::<fori_core::Sha1>(ctx, symbolic, target)?,
            fori_core::Format::Sha256 => set_head::<fori_core::Sha256>(ctx, symbolic, target)?,
        }
    }
    Ok(ExitStatus::Success)
}

fn set_head<H: fori_core::HashKind>(
    ctx: &Context<'_>,
    name: fori_refs::RefName<'_>,
    target: fori_refs::RefName<'_>,
) -> Result<()> {
    use crate::effects::refs;
    use fori_refs::{Change, Edit, Expected, Follow};
    let refs = refs::store::<H>(ctx)?;
    let edit = Edit {
        name,
        change: Change::Symbolic(target),
        expected: Expected::Any,
        follow: Follow::NoDeref,
        message: b"remote add",
    };
    refs::publish(ctx, &*refs, &[edit], false)
}

fn set_url(ctx: &Context<'_>, mut args: &[&[u8]]) -> Result<ExitStatus> {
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
    let matcher = if let Some(pattern) = if delete { Some(*url) } else { tail.first().copied() } {
        let invalid = || Error::invalid(format!("Invalid old URL pattern: {}", String::from_utf8_lossy(pattern)));
        let text = std::str::from_utf8(pattern).map_err(|_| invalid())?;
        let regex = regex::bytes::RegexBuilder::new(text)
            .unicode(false)
            .dot_matches_new_line(true)
            .build()
            .map_err(|_| invalid())?;
        let mut values = ctx.repo.config.entries().filter_map(|(_, k, v)| (k == key).then_some(v).flatten());
        if delete && !push && values.all(|v| regex.is_match(v)) {
            return Err(Error::invalid("Will not delete all non-push URLs"));
        }
        if !delete && !values.any(|v| regex.is_match(v)) {
            return Err(Error::invalid(format!("No such URL found: {}", String::from_utf8_lossy(pattern))));
        }
        config::Matcher::Pattern { regex, negate: false }
    } else {
        config::Matcher::Any
    };
    let request = config::Request::Pair { key: &key, value: (!delete).then_some(*url), matcher, all: delete, append };
    match config::edit_local(ctx, request)? {
        config::Outcome::Multiple => Err(Error::invalid("multiple remote URLs match")),
        _ => Ok(ExitStatus::Success),
    }
}

// A pathname unlink after copying the config could delete a replacement.
fn migrate_legacy(ctx: &Context<'_>, name: &[u8], new: &[u8]) -> Result<bool> {
    use rustix::{
        fs::{self, AtFlags, Mode, OFlags},
        io::Errno,
    };
    use std::os::unix::fs::MetadataExt;
    if name.is_empty() || name.contains(&b'/') || matches!(name, b"." | b"..") {
        return Ok(false);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for directory in ["remotes", "branches"] {
        let path = ctx.repo.layout.common_dir.join(directory);
        let dir = match fs::open(&path, flags, Mode::empty()) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => continue,
            Err(_) => return Err(Error::unsupported("cannot safely inspect legacy remote directory")),
        };
        let entry = match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => continue,
            Ok(entry) => entry,
            Err(e) => return Err(Error::io("inspect legacy remote", path, e.into())),
        };
        if name != new || fs::FileType::from_raw_mode(entry.st_mode) != fs::FileType::RegularFile {
            return Err(Error::unsupported("legacy rename requires a regular file and the same name"));
        }
        validate(name)?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let file = std::fs::File::from(
            fs::openat(&dir, name, flags, Mode::empty())
                .map_err(|e| Error::io("open legacy remote", &path, e.into()))?,
        );
        let original = file.metadata().map_err(|e| Error::io("stat legacy remote", &path, e))?;
        if !original.is_file() || original.nlink() != 1 || original.ino() != entry.st_ino {
            return Err(Error::unsupported("unstable or shared legacy remote"));
        }
        let Some((remote, source)) =
            crate::transfer::config::legacy::parse(&file, &path, directory, &ctx.repo.layout, &ctx.repo.config, name)?
        else {
            return Err(Error::unsupported("empty legacy remote"));
        };
        let section = [b"remote.", name].concat();
        let fields = [(b"url".as_slice(), remote.urls.as_slice()), (b"push", &remote.push), (b"fetch", &remote.fetch)];
        let request = config::Request::AddSection { name: &section, fields: &fields };
        crate::effects::config::migrate_legacy(ctx, request, &path, &dir, name, &file, (&original, &source))?;
        return Ok(true);
    }
    Ok(false)
}

fn change(ctx: &Context<'_>, old: &[u8], new: Option<&[u8]>, progress: bool) -> Result<ExitStatus> {
    if !configured(ctx, old) {
        if let Some(new) = new
            && migrate_legacy(ctx, old, new)?
        {
            return Ok(ExitStatus::Success);
        }
        eprintln!("error: No such remote: '{}'", String::from_utf8_lossy(old));
        return Ok(ExitStatus::NoMatch);
    }
    validate(old)?;
    if let Some(new) = new {
        validate(new)?;
        if configured(ctx, new) {
            return Ok(exists(new));
        }
    }
    let section = [b"remote.", old].concat();
    let fetch = [&section[..], b".fetch"].concat();
    let mut destinations = Vec::new();
    let prefix = [b"refs/remotes/", old, b"/"].concat();
    let mut tracking = false;
    let mut mappings = Vec::new();
    let mut push_default = false;
    let mut settings = Vec::new();
    for (source, key, value) in ctx.repo.config.entries() {
        if key == fetch {
            if let Some(new) = new {
                let raw = value.ok_or_else(|| Error::invalid("missing fetch refspec"))?;
                let spec = crate::transfer::refspec::Spec::fetch_in(raw, Some(ctx.repo.layout.format))?;
                if let Some(suffix) = spec.destination.and_then(|d| d.strip_prefix(&prefix[..])) {
                    let source = raw.split(|&c| c == b':').next().unwrap_or_default();
                    mappings.push([source, b":refs/remotes/", new, b"/", suffix].concat());
                    tracking = true;
                } else {
                    eprintln!(
                        "warning: Not updating non-default fetch refspec\n\t{}\n\tPlease update the configuration manually if necessary.",
                        String::from_utf8_lossy(raw)
                    );
                    mappings.push(raw.to_vec());
                }
            } else {
                tracking = true;
            }
        }
        if new.is_none() && key.starts_with(b"remote.") && key.ends_with(b".fetch") {
            use crate::transfer::refspec::Spec;
            let raw = value.ok_or_else(|| Error::invalid("missing fetch refspec"))?;
            let spec = Spec::fetch_in(raw, Some(ctx.repo.layout.format))?;
            if let Some(source) = spec.destination {
                destinations.push((key == fetch, Spec { source, ..spec }));
            }
        }
        if value != Some(old) {
            continue;
        }
        if key == b"remote.pushdefault" {
            push_default = matches!(source.scope, fori_repo::Scope::Local | fori_repo::Scope::Worktree);
        } else if key.starts_with(b"branch.")
            && let Some(branch) = key.strip_suffix(b".pushremote")
        {
            settings.push([branch, if new.is_some() { b".pushRemote" } else { b".pushremote" }].concat());
        } else if key.starts_with(b"branch.")
            && let Some(branch) = key.strip_suffix(b".remote")
        {
            settings.push(key.to_vec());
            if new.is_none() {
                settings.push([branch, b".merge"].concat());
            }
        }
    }
    let before = || -> Result<()> {
        if let Some(new) = new {
            let renamed = [b"remote.", new].concat();
            let request = config::Request::Section { old: &section, new: Some(&renamed) };
            if config::edit_local(ctx, request)? != config::Outcome::Changed {
                return Err(Error::invalid("remote section changed during rename"));
            }
        } else {
            for key in &settings {
                config::set_local(ctx, key, None)?;
            }
        }
        Ok(())
    };
    let rewrite = || -> Result<()> {
        if let Some(new) = new {
            if tracking {
                let key = [b"remote.", new, b".fetch"].concat();
                // Upstream removes the old multivar then appends its replacements.
                config::set_local(ctx, &key, None)?;
                append_specs(ctx, new, &mappings)?;
            }
            for key in &settings {
                config::set_local(ctx, key, Some(new))?;
            }
        }
        Ok(())
    };
    if tracking {
        let target = new.map(|name| [b"refs/remotes/", name, b"/"].concat());
        let _region = progress.then(|| fori_core::trace::region("progress", "Renaming remote references"));
        let moved = match ctx.repo.layout.format {
            fori_core::Format::Sha1 => {
                move_tracking::<fori_core::Sha1>(ctx, &prefix, target.as_deref(), &destinations, before, rewrite)
            }
            fori_core::Format::Sha256 => {
                move_tracking::<fori_core::Sha256>(ctx, &prefix, target.as_deref(), &destinations, before, rewrite)
            }
        };
        if let Err(error) = moved {
            if let Some(target) = &target
                && (target.starts_with(&prefix) || prefix.starts_with(target))
                && (matches!(error.reason(), fori_core::Reason::Io { source, .. } if source.kind() == io::ErrorKind::NotADirectory)
                    || matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg.contains(" exists; cannot create '")))
            {
                eprintln!("error: renaming remote references failed: {error}");
                eprintln!(
                    "hint: The remote you are trying to rename has conflicting references in the\n\
                     hint: new target refspec. This is most likely caused by you trying to nest\n\
                     hint: a remote into itself, e.g. by renaming 'parent' into 'parent/child'\n\
                     hint: or by unnesting a remote, e.g. the other way round.\n\
                     hint:\n\
                     hint: If that is the case, you can address this by first renaming the\n\
                     hint: remote to a different name."
                );
                return Ok(ExitStatus::Code(128));
            }
            return Err(error);
        }
    } else {
        before()?;
        rewrite()?;
    }
    if new.is_none() {
        config::remove_local(ctx, &section)?;
    }
    if push_default && (tracking || new.is_none()) {
        config::set_local(ctx, b"remote.pushDefault", new)?;
    }
    Ok(ExitStatus::Success)
}

fn move_tracking<H: fori_core::HashKind>(
    ctx: &Context<'_>,
    prefix: &[u8],
    target: Option<&[u8]>,
    destinations: &[(bool, crate::transfer::refspec::Spec<'_>)],
    before: impl FnOnce() -> Result<()>,
    rewrite: impl FnOnce() -> Result<()>,
) -> Result<()> {
    use crate::effects::refs;
    use fori_refs::{Change, Edit, Expected, Follow, RefName};
    let store = refs::store::<H>(ctx)?;
    let mut arena = Vec::new();
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let mut record = |raw: &[u8], sym: Option<&[u8]>, id| -> Result<()> {
        if target.is_none() {
            // Only delete remote-tracking names exclusively owned by this remote.
            let matches = |ours| destinations.iter().any(|(owner, spec)| *owner == ours && spec.matches(raw));
            if !matches(true) || matches(false) {
                return Ok(());
            }
            if !raw.starts_with(b"refs/remotes/") {
                if let Some(branch) = raw.strip_prefix(b"refs/heads/") {
                    skipped.push(branch.to_vec());
                }
                return Ok(());
            }
        }
        let mut save = |name: &[u8]| -> Result<_> {
            let start = arena.len();
            arena.extend_from_slice(name);
            let end = arena.len();
            if let Some(target) = target {
                let suffix =
                    name.strip_prefix(prefix).ok_or_else(|| Error::unsupported("external remote symbolic target"))?;
                arena.extend_from_slice(target);
                arena.extend_from_slice(suffix);
            }
            Ok((start..end, end..arena.len()))
        };
        let symbolic = sym.map(&mut save).transpose()?;
        let (old, new) = save(raw)?;
        let start = arena.len();
        if target.is_some() {
            arena.extend_from_slice(b"remote: renamed ");
            arena.extend_from_within(old.clone());
            arena.extend_from_slice(b" to ");
            arena.extend_from_within(new.clone());
        }
        rows.push(((old, new), symbolic, id, start..arena.len()));
        Ok(())
    };
    let head = [prefix, b"HEAD"].concat();
    let mut listed_head = false;
    crate::ranges::ref_pages(&*store, if target.is_some() { prefix } else { b"refs/" }, |page| {
        for row in page.rows() {
            listed_head |= row.name == head;
            record(row.name, row.symbolic, row.id)?;
        }
        Ok(())
    })?;
    // The resolved enumeration omits an unborn remote HEAD. Move the
    // symbolic ref itself, guarded by its immediate target, without an ID.
    if !listed_head && let Some(fori_refs::Target::Symbolic(sym)) = store.read(RefName::qualified(&head)?)? {
        record(&head, Some(&sym), fori_core::Id::<H>::null())?;
    }
    let name = |range| RefName::qualified(arena.get(range).ok_or_else(|| Error::invalid("invalid tracking name"))?);
    let mut edits = Vec::new();
    for ((old, new), symbolic, id, message) in rows {
        let expected = match &symbolic {
            Some((old, _)) => Expected::Symbolic(name(old.clone())?),
            None => Expected::Id(id),
        };
        let message_delete: &[u8] = if target.is_none() { b"remote: remove" } else { b"" };
        edits.push(Edit {
            name: name(old)?,
            change: Change::Delete,
            expected,
            follow: Follow::NoDeref,
            message: message_delete,
        });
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
                message: arena.get(message).ok_or_else(|| Error::invalid("invalid relocation message"))?,
            });
        }
    }
    before()?;
    if target.is_some() && !edits.is_empty() {
        return refs::relocate_with(ctx, &edits, rewrite);
    }
    if target.is_some() || !edits.is_empty() {
        refs::publish_with(ctx, &*store, &edits, false, rewrite)?;
    }
    if !skipped.is_empty() {
        if skipped.len() == 1 {
            eprintln!("Note: A branch outside the refs/remotes/ hierarchy was not removed;\nto delete it, use:");
        } else {
            eprintln!(
                "Note: Some branches outside the refs/remotes/ hierarchy were not removed;\nto delete them, use:"
            );
        }
        for branch in skipped {
            eprintln!("  git branch -d {}", String::from_utf8_lossy(&branch));
        }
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
