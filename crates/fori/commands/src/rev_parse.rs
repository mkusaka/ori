//! Layout queries do not open the object store. Verification delays output until the last argument.
pub(super) mod parseopt;
use crate::{
    Context, ExitStatus,
    revision::{self, ambiguity::Hint},
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{ffi::OsString, os::unix::ffi::OsStrExt, path::Path};

// Git environment.c:local_repo_env.
pub(crate) const LOCAL_ENV: &[u8] = b"GIT_ALTERNATE_OBJECT_DIRECTORIES\nGIT_CONFIG\nGIT_CONFIG_PARAMETERS\nGIT_CONFIG_COUNT\nGIT_OBJECT_DIRECTORY\nGIT_DIR\nGIT_WORK_TREE\nGIT_IMPLICIT_WORK_TREE\nGIT_GRAFT_FILE\nGIT_INDEX_FILE\nGIT_NO_REPLACE_OBJECTS\nGIT_REPLACE_REF_BASE\nGIT_PREFIX\nGIT_SHALLOW_FILE\nGIT_COMMON_DIR\n";

fn git_dir(cwd: &Path, arg: Option<&OsString>) -> Result<std::path::PathBuf> {
    let path = arg.ok_or_else(|| Error::invalid("--resolve-git-dir requires an argument"))?;
    fori_repo::Repository::resolve_git_dir(cwd, Path::new(path))?
        .ok_or_else(|| Error::invalid(format!("not a gitdir '{}'", path.to_string_lossy())))
}

// Git builtin/rev-parse.c: these arguments precede setup_git_directory().
pub(super) fn early(
    cwd: &Path,
    args: &mut std::slice::Iter<'_, OsString>,
    out: &mut dyn std::io::Write,
) -> Result<bool> {
    if args.as_slice().is_empty() {
        return Ok(false);
    }
    if args.as_slice().first().is_some_and(|a| a == "--sq-quote") {
        args.next();
        let mut line = Vec::new();
        for word in args {
            line.push(b' ');
            parseopt::quote(&mut line, word.as_bytes());
        }
        line.push(b'\n');
        out.write_all(&line).map_err(crate::output_error)?;
        return Ok(true);
    }
    while let Some(arg) = args.as_slice().first() {
        match arg.as_bytes() {
            b"--local-env-vars" => {
                args.next();
                out.write_all(LOCAL_ENV).map_err(crate::output_error)?;
            }
            b"--resolve-git-dir" => {
                args.next();
                let dir = git_dir(cwd, args.next())?;
                out.write_all(dir.as_os_str().as_bytes())
                    .and_then(|()| out.write_all(b"\n"))
                    .map_err(crate::output_error)?;
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, PartialEq)]
enum Names {
    Id,
    Symbolic,
    Full,
    Abbrev,
}

// Git path.c: common_list. Match components without changing the caller's
// spelling; the lock next to a file always belongs to the same directory.
fn shared_path(name: &[u8]) -> bool {
    let mut parts = name.strip_suffix(b".lock").unwrap_or(name).split(|&b| b == b'/').filter(|p| !p.is_empty());
    let top = parts.next();
    let next = parts.next();
    match (top, next) {
        (Some(b"config" | b"gc.pid" | b"packed-refs" | b"shallow"), None) => true,
        (Some(b"info"), Some(b"sparse-checkout")) | (Some(b"logs"), Some(b"HEAD")) => false,
        (Some(b"refs"), sub) => !matches!(sub, Some(b"bisect" | b"rewritten" | b"worktree")),
        (Some(b"logs"), Some(b"refs")) => !matches!(parts.next(), Some(b"bisect" | b"rewritten" | b"worktree")),
        (
            Some(
                b"branches" | b"common" | b"hooks" | b"info" | b"logs" | b"lost-found" | b"objects" | b"remotes"
                | b"worktrees" | b"rr-cache" | b"svn",
            ),
            _,
        ) => true,
        _ => false,
    }
}

pub(super) fn relative(cwd: &Path, target: &Path) -> Vec<u8> {
    let mut result = Vec::new();
    for parent in cwd.ancestors() {
        if let Ok(rest) = target.strip_prefix(parent) {
            result.extend_from_slice(rest.as_os_str().as_bytes());
            if result.is_empty() {
                result.extend_from_slice(b"./");
            }
            return result;
        }
        result.extend_from_slice(b"../");
    }
    target.as_os_str().as_bytes().to_vec()
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    // The single object-name query needs neither a pending argument nor
    // output buffering. Unborn HEAD still needs DWIM and path diagnostics.
    if matches!(args,[name] if name == "HEAD") || matches!(args,[verify,name] if verify=="--verify" && name=="HEAD") {
        let head = match ctx.repo.layout.format {
            Format::Sha1 => {
                revision::initial_head(ctx, &*revision::refs::<Sha1>(&ctx.repo.layout)?)?.id.map(|id| id.hex())
            }
            Format::Sha256 => {
                revision::initial_head(ctx, &*revision::refs::<Sha256>(&ctx.repo.layout)?)?.id.map(|id| id.hex())
            }
        };
        if let Some(hex) = head {
            ctx.line(hex.as_bytes())?;
            return Ok(ExitStatus::Success);
        }
    }
    let mut output = Vec::new();
    let mut line = |value: &[u8]| {
        output.extend_from_slice(value);
        output.push(b'\n');
    };
    // A single tree:path query is also used to check for an optional
    // gitlink. With --revs-only, a missing path contributes no output.
    let revs_only = matches!(args, [flag, spec] if flag == "--revs-only" && !spec.as_bytes().starts_with(b"-") && spec.as_bytes().contains(&b':'));
    let mut verify = false;
    let mut names = Names::Id;
    let mut quiet = false;
    let mut absolute = None;
    let mut end = false;
    let mut negate = false;
    let mut short = None;
    let mut pending = None;
    let mut fallback = None;
    let (mut sha1_index, mut sha256_index) = (Lookup::default(), Lookup::default());
    let separator = args.iter().any(|arg| arg == "--");
    let mut paths = false;
    let mut output_prefix = None;
    let mut args = args.iter();
    let mut exclusions = crate::ranges::groups::Exclusions::default();
    while let Some(arg) = args.next() {
        let layout = &ctx.repo.layout;
        let filename = |path: &[u8]| match output_prefix {
            Some(prefix) if !path.starts_with(b"/") => [prefix, path].concat(),
            _ => path.to_vec(),
        };
        // After --end-of-options even a flag-shaped name is a revision.
        match if end && arg != "--" { b"".as_slice() } else { arg.as_bytes() } {
            b"--" => {
                if !verify {
                    if let Some(spec) = fallback.take() {
                        emit_default(ctx, spec, short, names, negate, &mut line)?;
                    }
                    line(b"--");
                    for path in args {
                        line(&filename(path.as_bytes()));
                    }
                }
                break;
            }
            _ if paths => {
                let path = filename(arg.as_bytes());
                line(&path);
                if !is_path(ctx, &path, output_prefix.is_some()) {
                    ctx.out.write_all(&output).map_err(crate::output_error)?;
                    return Err(Error::invalid(format!("{}: no such path in the working tree", arg.to_string_lossy())));
                }
            }
            b"--revs-only" if revs_only => (),
            b"--verify" => verify = true,
            b"--default" => {
                fallback =
                    Some(args.next().ok_or_else(|| Error::invalid("--default requires an argument"))?.as_bytes());
            }
            b"--end-of-options" => {
                end = true;
                if !verify {
                    line(arg.as_bytes());
                }
            }
            b"-q" | b"--quiet" => quiet = true,
            b"--not" => negate = !negate,
            opt if !verify && (opt.starts_with(b"--exclude=") || opt.starts_with(b"--exclude-hidden=")) => {
                exclusions.push(ctx, opt)?
            }
            group
                if !verify
                    && (matches!(group, b"--bisect" | b"--all" | b"--branches" | b"--tags" | b"--remotes")
                        || [b"--branches=".as_slice(), b"--tags=", b"--remotes=", b"--glob="]
                            .iter()
                            .any(|k| group.starts_with(k))) =>
            {
                fallback = None;
                if exclusions.incompatible(group) {
                    return Ok(ExitStatus::Negative);
                }
                match layout.format {
                    Format::Sha1 => group_refs::<Sha1>(ctx, group, names, negate, &exclusions, &mut line)?,
                    Format::Sha256 => group_refs::<Sha256>(ctx, group, names, negate, &exclusions, &mut line)?,
                }
                exclusions = crate::ranges::groups::Exclusions::default();
            }
            b"--prefix" => {
                let prefix = args.next().ok_or_else(|| Error::invalid("--prefix requires an argument"))?.as_bytes();
                ctx.repo.layout.prefix = prefix.to_vec();
                output_prefix = Some(prefix);
            }
            b"--path-format" => return Err(Error::invalid("--path-format requires an argument")),
            b"--path-format=absolute" => absolute = Some(true),
            b"--path-format=relative" => absolute = Some(false),
            b"--symbolic" => names = Names::Symbolic,
            b"--symbolic-full-name" => names = Names::Full,
            b"--abbrev-ref" | b"--abbrev-ref=strict" => names = Names::Abbrev,
            b"--git-common-dir" => {
                // commondir is resolved against the gitfile's target, not cwd.
                let common = ctx.repo.local_env("GIT_COMMON_DIR");
                let resolved = common.as_deref().map_or_else(
                    || {
                        layout.git_dir != layout.common_dir
                            || layout.worktree.as_ref().is_some_and(|root| root.join(".git").is_file())
                            || ctx.git_dir.as_deref().is_some_and(|p| Path::new(p).is_absolute())
                    },
                    |p| Path::new(p).is_absolute(),
                );
                if absolute.unwrap_or(resolved) {
                    line(layout.common_dir.as_os_str().as_bytes());
                } else {
                    line(&relative(&ctx.cwd, &layout.common_dir));
                }
            }
            b"--shared-index-path" => {
                fn shared<H: HashKind>(ctx: &Context<'_>) -> Result<Option<std::path::PathBuf>> {
                    let snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
                    Ok(snapshot
                        .index
                        .shared_base()
                        .map(|base| ctx.repo.layout.git_dir.join(format!("sharedindex.{}", base.checksum()))))
                }
                let path = match layout.format {
                    Format::Sha1 => shared::<Sha1>(ctx)?,
                    Format::Sha256 => shared::<Sha256>(ctx)?,
                };
                if let Some(path) = path {
                    if absolute == Some(true) {
                        line(path.as_os_str().as_bytes());
                    } else {
                        line(&relative(&ctx.cwd, &path));
                    }
                }
            }
            b"--git-dir" if absolute == Some(true) => line(layout.git_dir.as_os_str().as_bytes()),
            b"--git-dir" if absolute == Some(false) => line(&relative(&ctx.cwd, &layout.git_dir)),
            b"--local-env-vars" if !end => line(LOCAL_ENV.trim_ascii_end()),
            b"--resolve-git-dir" if !end => line(git_dir(&ctx.cwd, args.next())?.as_os_str().as_bytes()),
            b"--git-path" => {
                let path = args.next().ok_or_else(|| Error::invalid("--git-path requires an argument"))?;
                if let Some(rest) = path.as_bytes().strip_prefix(b"hooks")
                    && (rest.is_empty() || rest.starts_with(b"/"))
                    && let Some(hooks) = ctx.repo.config.path("core.hookspath")?
                {
                    // Git substitutes the configured prefix verbatim before path formatting.
                    let mut raw = hooks.into_os_string();
                    raw.push(std::ffi::OsStr::from_bytes(rest));
                    let base = layout.worktree.as_ref().unwrap_or(&layout.git_dir);
                    let target = base.join(&raw);
                    if absolute == Some(true) {
                        let clean: std::path::PathBuf = target.components().collect();
                        line(clean.as_os_str().as_bytes());
                    } else if absolute.is_none() && Path::new(&raw).is_absolute() {
                        line(raw.as_bytes());
                    } else {
                        line(&relative(&ctx.cwd, &target));
                    }
                    continue;
                }
                let common = std::env::var_os("GIT_COMMON_DIR");
                if Path::new(path) == Path::new("info/grafts")
                    && let Some(grafts) = std::env::var_os("GIT_GRAFT_FILE")
                {
                    let base = layout.worktree.as_ref().unwrap_or(&layout.git_dir);
                    let target = base.join(&grafts);
                    if absolute.unwrap_or(Path::new(&grafts).is_absolute()) {
                        line(target.as_os_str().as_bytes());
                    } else {
                        line(&relative(&ctx.cwd, &target));
                    }
                    continue;
                }
                let target = match path.as_bytes() {
                    b"index" => layout.index_file.clone(),
                    b"objects" => layout.objects_dir.clone(),
                    p if p.starts_with(b"objects/") => layout
                        .objects_dir
                        .join(std::ffi::OsStr::from_bytes(p.strip_prefix(b"objects/").unwrap_or_default())),
                    _ if shared_path(path.as_bytes()) => layout.common_dir.join(path),
                    _ => layout.git_dir.join(path),
                };
                // Linked worktrees resolve the gitfile before constructing
                // paths. Only an explicit relative format rebases them.
                let linked = layout.git_dir != layout.common_dir && common.is_none();
                let absolute_common =
                    common.as_ref().is_some_and(|dir| Path::new(dir).is_absolute()) && shared_path(path.as_bytes());
                let resolved = if path == "index" {
                    ctx.repo.local_env("GIT_INDEX_FILE").map_or_else(
                        || {
                            layout.worktree.as_ref().is_some_and(|root| root.join(".git").is_file())
                                || ctx.git_dir.as_ref().is_some_and(|dir| Path::new(dir).is_absolute())
                        },
                        |index| Path::new(&index).is_absolute(),
                    )
                } else {
                    linked || absolute_common
                };
                if absolute.unwrap_or(resolved) {
                    line(target.as_os_str().as_bytes());
                } else {
                    let mut result = relative(&ctx.cwd, &target);
                    if path.as_bytes().ends_with(b"/") && !result.ends_with(b"/") {
                        result.push(b'/');
                    }
                    line(&result);
                }
            }
            bytes if bytes == b"--short" || bytes.starts_with(b"--short=") => {
                verify = true;
                short = Some(bytes.strip_prefix(b"--short=").map(revision::number).transpose()?);
            }
            b"--git-dir" => {
                let path = if let Some(dir) = &ctx.git_dir {
                    // A gitfile points at the directory the caller must enter.
                    if ctx.cwd.join(dir).is_file() { layout.git_dir.as_os_str().as_bytes() } else { dir.as_bytes() }
                } else if ctx.repo.dot_git_here() {
                    b".git"
                } else if layout.git_dir == ctx.cwd {
                    b"."
                } else {
                    layout.git_dir.as_os_str().as_bytes()
                };
                line(path);
            }
            b"--show-toplevel" => {
                let path = layout
                    .worktree
                    .as_ref()
                    .ok_or_else(|| Error::invalid("this operation must be run in a work tree"))?
                    .clone();
                if absolute == Some(false) {
                    line(&relative(&ctx.cwd, &path));
                } else {
                    line(path.as_os_str().as_bytes());
                }
            }
            b"--absolute-git-dir" => line(layout.git_dir.as_os_str().as_bytes()),
            b"--show-prefix" => line(&layout.prefix),
            b"--show-cdup" => {
                if let Some(root) = &layout.worktree
                    && !ctx.cwd.starts_with(root)
                {
                    line(root.as_os_str().as_bytes());
                } else {
                    line(&b"../".repeat(layout.prefix.iter().filter(|&&c| c == b'/').count()));
                }
            }
            b"--is-inside-git-dir" => line(if ctx.cwd.starts_with(&layout.git_dir) { b"true" } else { b"false" }),
            b"--is-shallow-repository" => {
                let shallow = ctx
                    .repo
                    .local_env("GIT_SHALLOW_FILE")
                    .map(|path| if path.is_empty() { None } else { Some(ctx.cwd.join(path)) })
                    .unwrap_or_else(|| Some(layout.common_dir.join("shallow")));
                let present = shallow.is_some_and(|path| path.is_file());
                line(if present { b"true" } else { b"false" });
            }
            b"--show-superproject-working-tree" => {
                if let Some(root) = superproject(ctx)? {
                    line(root.as_os_str().as_bytes());
                }
            }
            b"--is-bare-repository" => {
                let bare = layout.worktree.is_none() && ctx.repo.config.boolean("core.bare", true)?;
                line(if bare { b"true" } else { b"false" });
            }
            b"--show-object-format"
            | b"--show-object-format=storage"
            | b"--show-object-format=input"
            | b"--show-object-format=output" => {
                line(match layout.format {
                    Format::Sha1 => b"sha1",
                    Format::Sha256 => b"sha256",
                });
            }
            b"--show-object-format=compat" => {
                line(ctx.repo.config.get("extensions.compatobjectformat").unwrap_or_default())
            }
            value if let Some(mode) = value.strip_prefix(b"--show-object-format=") => {
                return Err(Error::invalid(format!(
                    "unknown mode for --show-object-format: {}",
                    String::from_utf8_lossy(mode)
                )));
            }
            value
                if let Some(raw) = value
                    .strip_prefix(b"--since=")
                    .or_else(|| value.strip_prefix(b"--after="))
                    .or_else(|| value.strip_prefix(b"--until="))
                    .or_else(|| value.strip_prefix(b"--before=")) =>
            {
                let seconds = crate::rev_list::time(raw)?;
                let key = if value.starts_with(b"--since=") || value.starts_with(b"--after=") {
                    "max-age"
                } else {
                    "min-age"
                };
                line(format!("--{key}={seconds}").as_bytes());
            }
            b"--show-object-storage-format" => {
                let format = ctx.repo.config.entries().rev().find_map(|(source, key, value)| {
                    (source.scope == fori_repo::Scope::Local && key == b"extensions.objectstorage")
                        .then_some(value)
                        .flatten()
                });
                line(format.filter(|v| *v != b"files://").unwrap_or(b"files"));
            }
            b"--show-ref-format" | b"--show-ref-storage-format" => {
                let scheme: &[u8] = match layout.ref_storage {
                    fori_repo::RefStorage::Files => b"files",
                    fori_repo::RefStorage::Reftable => b"reftable",
                };
                if let Some(path) = &layout.ref_payload {
                    line(&[scheme, b"://", path.as_os_str().as_bytes()].concat());
                } else {
                    line(scheme);
                }
            }
            b"--is-inside-work-tree" => {
                let inside = layout.worktree.as_ref().is_some_and(|p| ctx.cwd.starts_with(p));
                line(if inside { b"true" } else { b"false" });
            }
            bytes if bytes.starts_with(b"--disambiguate=") => {
                let prefix = bytes.strip_prefix(b"--disambiguate=").unwrap_or_default();
                match layout.format {
                    Format::Sha1 => matching::<Sha1>(ctx, prefix, &mut line)?,
                    Format::Sha256 => matching::<Sha256>(ctx, prefix, &mut line)?,
                }
            }
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("rev-parse option")),
            _ => {
                let spec = arg.as_bytes();
                if !verify
                    && !spec.contains(&b':')
                    && spec != b".."
                    && let Some(i) = spec.windows(2).position(|w| w == b"..")
                {
                    let (left, tail) = spec.split_at(i);
                    fallback = None;
                    let right = tail.strip_prefix(b"..").unwrap_or_default();
                    let symmetric = right.starts_with(b".");
                    let right = right.strip_prefix(b".").unwrap_or(right);
                    let left = if left.is_empty() { b"HEAD" } else { left };
                    let right = if right.is_empty() { b"HEAD" } else { right };
                    for (name, exclude) in [(right, negate), (left, negate == symmetric)] {
                        let mut value = resolve(ctx, name, short, names, Hint::Committish, !quiet)?;
                        if !value.is_empty() {
                            if exclude {
                                value.insert(0, b'^');
                            }
                            line(&value);
                        }
                    }
                    if symmetric && !matches!(names, Names::Abbrev | Names::Full) {
                        match layout.format {
                            Format::Sha1 => bases::<Sha1>(ctx, left, right, negate, &mut line)?,
                            Format::Sha256 => bases::<Sha256>(ctx, left, right, negate, &mut line)?,
                        }
                    }
                    continue;
                }
                if !verify && !spec.contains(&b':') && !spec.starts_with(b"^") {
                    let selected = crate::ranges::parent_range(spec)?;
                    if let Some(name) = selected
                        .map(|(name, _)| name)
                        .or_else(|| spec.strip_suffix(b"^!"))
                        .or_else(|| spec.strip_suffix(b"^@"))
                    {
                        let count = match layout.format {
                            Format::Sha1 => parent_count::<Sha1>(ctx, name)?,
                            Format::Sha256 => parent_count::<Sha256>(ctx, name)?,
                        };
                        if selected.is_some_and(|(_, i)| i >= count) {
                            return Err(Error::invalid("invalid parent number"));
                        }
                        let exclude = !spec.ends_with(b"^@");
                        let mut emit = |name: &[u8], negative: bool| -> Result<()> {
                            fallback = None;
                            let mut value = resolve(ctx, name, short, names, Hint::Committish, !quiet)?;
                            if !value.is_empty() {
                                if negative != negate {
                                    value.insert(0, b'^');
                                }
                                line(&value);
                            }
                            Ok(())
                        };
                        if exclude {
                            emit(name, false)?;
                        }
                        for i in 0..count {
                            if selected.is_none_or(|(_, index)| index == i) {
                                emit(&[name, format!("^{}", i + 1).as_bytes()].concat(), exclude)?;
                            }
                        }
                        continue;
                    }
                }
                let arg_spec = spec.strip_prefix(b"^").unwrap_or(spec);
                let resolved = match ctx.repo.layout.format {
                    Format::Sha1 => render::<Sha1>(ctx, arg_spec, short, names, Hint::Any, !quiet, &mut sha1_index),
                    Format::Sha256 => {
                        render::<Sha256>(ctx, arg_spec, short, names, Hint::Any, !quiet, &mut sha256_index)
                    }
                };
                let mut value = match resolved.or_else(|err| {
                    if short.is_some() || names != Names::Id || !matches!(err.reason(), fori_core::Reason::Missing(_)) {
                        return Err(err);
                    }
                    match ctx.repo.layout.format {
                        Format::Sha1 => cached_ancestor::<Sha1>(ctx, spec, err, verify),
                        Format::Sha256 => cached_ancestor::<Sha256>(ctx, spec, err, verify),
                    }
                }) {
                    Ok(value) => value,
                    Err(e) if verify && matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                        // Prompt clients need the preceding repository facts even
                        // when HEAD is unborn. Never flush on an unsupported query.
                        ctx.out.write_all(&output).map_err(crate::output_error)?;
                        if !quiet {
                            return Err(e);
                        }
                        // A missing name is a failed lookup; an out-of-range log index is fatal even with -q.
                        return Ok(
                            if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("log for '")) {
                                ExitStatus::Fatal
                            } else {
                                ExitStatus::Failure
                            },
                        );
                    }
                    Err(e)
                        if !verify
                            && matches!(e.reason(), fori_core::Reason::Invalid(message) if message == "Needed a single revision") =>
                    {
                        if revs_only {
                            continue;
                        }
                        if separator {
                            return Err(Error::invalid(format!("bad revision '{}'", arg.to_string_lossy())));
                        }
                        let path = filename(spec);
                        if is_path(ctx, &path, output_prefix.is_some()) {
                            if let Some(spec) = fallback.take() {
                                emit_default(ctx, spec, short, names, negate, &mut line)?;
                            }
                            paths = true;
                            line(&path);
                            continue;
                        }
                        if !spec.contains(&b':') && !spec.windows(2).any(|s| s == b"@{") {
                            line(spec);
                            ctx.out.write_all(&output).map_err(crate::output_error)?;
                            return Err(Error::invalid(format!(
                                "ambiguous argument '{}': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
                                arg.to_string_lossy()
                            )));
                        }
                        let mut parts = spec.splitn(2, |&b| b == b':');
                        if let (Some(name), Some(path)) = (parts.next(), parts.next()) {
                            let diagnosis = match ctx.repo.layout.format {
                                Format::Sha1 => diagnose::<Sha1>(ctx, name, path, sha1_index.index.as_ref()),
                                Format::Sha256 => diagnose::<Sha256>(ctx, name, path, sha256_index.index.as_ref()),
                            };
                            if diagnosis
                                .as_ref()
                                .is_err_and(|err| matches!(err.reason(), fori_core::Reason::Invalid(_)))
                            {
                                line(spec);
                                ctx.out.write_all(&output).map_err(crate::output_error)?;
                            }
                            diagnosis?;
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                fallback = None;
                if !value.is_empty() && negate != spec.starts_with(b"^") {
                    value.insert(0, b'^');
                }
                if verify {
                    if pending.replace(value).is_some() {
                        if quiet {
                            return Ok(ExitStatus::Failure);
                        }
                        return Err(Error::invalid("Needed a single revision"));
                    }
                } else if !value.is_empty() {
                    line(&value);
                }
            }
        }
    }
    if pending.is_none()
        && let Some(spec) = fallback
    {
        emit_default(ctx, spec, short, names, negate, &mut |value| {
            if verify {
                pending = Some(value.to_vec());
            } else {
                line(value);
            }
        })?;
    }
    if verify {
        if quiet && pending.is_none() {
            return Ok(ExitStatus::Failure);
        }
        let value = pending.ok_or_else(|| Error::invalid("Needed a single revision"))?;
        if !value.is_empty() {
            line(&value);
        }
    }
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn emit_default(
    ctx: &Context<'_>,
    spec: &[u8],
    short: Option<Option<usize>>,
    names: Names,
    negate: bool,
    line: &mut impl FnMut(&[u8]),
) -> Result<()> {
    match resolve(ctx, spec, short, names, Hint::Any, false) {
        Ok(mut value) => {
            if negate {
                value.insert(0, b'^');
            }
            line(&value);
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => (),
        Err(e) => return Err(e),
    }
    Ok(())
}

fn group_refs<H: HashKind>(
    ctx: &Context<'_>,
    group: &[u8],
    names: Names,
    negate: bool,
    exclusions: &crate::ranges::groups::Exclusions,
    line: &mut impl FnMut(&[u8]),
) -> Result<()> {
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let mut parts = group.splitn(2, |&b| b == b'=');
    let group = parts.next().unwrap_or_default();
    let glob = parts.next();
    let mut visit = |prefix: &[u8], exclude: bool| {
        let pattern = glob.map(|g| crate::ranges::groups::pattern(prefix, g));
        crate::ranges::ref_pages(store.as_ref(), prefix, |page| {
            for row in page.rows() {
                let name = if matches!(group, b"--branches" | b"--tags" | b"--remotes") {
                    row.name.strip_prefix(prefix).unwrap_or(row.name)
                } else {
                    row.name
                };
                if exclusions.excludes(name) || pattern.as_ref().is_some_and(|p| !p.matches(row.name)) {
                    continue;
                }
                let mut value = match names {
                    Names::Id => row.id.hex().as_bytes().to_vec(),
                    Names::Full => row.name.to_vec(),
                    Names::Symbolic => name.to_vec(),
                    Names::Abbrev => render::<H>(ctx, row.name, None, names, Hint::Any, false, &mut Lookup::default())?,
                };
                if exclude != negate {
                    value.insert(0, b'^');
                }
                line(&value);
            }
            Ok(())
        })
    };
    match group {
        b"--branches" => visit(b"refs/heads/", false),
        b"--remotes" => visit(b"refs/remotes/", false),
        b"--tags" => visit(b"refs/tags/", false),
        b"--all" | b"--glob" => visit(b"refs/", false),
        _ => {
            let terms = crate::ranges::optional(&ctx.repo.layout.git_dir.join("BISECT_TERMS"))?;
            let mut terms = terms.split(|&b| b == b'\n').filter(|s| !s.is_empty());
            for (default, exclude) in [(b"bad".as_slice(), false), (b"good", true)] {
                let term = terms.next().unwrap_or(default);
                visit(&[b"refs/bisect/".as_slice(), term].concat(), exclude)?;
            }
            Ok(())
        }
    }
}

pub(super) fn superproject(ctx: &Context<'_>) -> Result<Option<std::path::PathBuf>> {
    fn tracked<H: HashKind>(index: &Path, name: &[u8]) -> Result<bool> {
        let base = crate::stage::Snapshot::<H>::read_for_lookup(index)?;
        let mut cursor = base.index.cursor();
        for stage in 0..=3 {
            if cursor.get(name, stage)?.is_some_and(|entry| entry.mode == 0o160000) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let Some(worktree) = ctx.repo.layout.worktree.as_ref() else { return Ok(None) };
    let Some(parent) = worktree.parent() else { return Ok(None) };
    let repo = match fori_repo::Repository::discover_superproject(parent, &ctx.overrides) {
        Ok(Some(repo)) => repo,
        Ok(None) => return Ok(None),
        Err(e) if matches!(e.reason(),fori_core::Reason::Invalid(s) if s=="not a git repository") => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(root) = repo.layout.worktree else { return Ok(None) };
    let Ok(relative) = worktree.strip_prefix(&root) else { return Ok(None) };
    let name = relative.as_os_str().as_bytes();
    if name.is_empty() {
        return Ok(None);
    }
    let found = match repo.layout.format {
        Format::Sha1 => tracked::<Sha1>(&repo.layout.index_file, name)?,
        Format::Sha256 => tracked::<Sha256>(&repo.layout.index_file, name)?,
    };
    Ok(found.then_some(root))
}

fn diagnose<H: HashKind>(
    ctx: &Context<'_>,
    name: &[u8],
    raw: &[u8],
    index: Option<&crate::stage::Snapshot<H>>,
) -> Result<()> {
    if name.is_empty() && raw.starts_with(b"/") {
        return Ok(());
    }
    if name.is_empty() {
        return revision::diagnose_index(ctx, raw, index);
    }
    let path = revision::revision_path(ctx, raw)?;
    let text = String::from_utf8_lossy(&path);
    let object = String::from_utf8_lossy(name);
    let prefix = &ctx.repo.layout.prefix;
    let relative = revision::prefix_path(prefix, &path)?;
    let qualified = String::from_utf8_lossy(&relative);
    let reason = {
        if let Err(err) = revision::resolve::<H>(ctx, name) {
            if !matches!(err.reason(), fori_core::Reason::Invalid(_)) {
                return Err(err);
            }
            return Err(Error::invalid(format!("invalid object name '{object}'.")));
        }
        if !prefix.is_empty() && revision::resolve::<H>(ctx, &[name, b":", &relative].concat()).is_ok() {
            return Err(Error::invalid(format!(
                "path '{qualified}' exists, but not '{text}'\nhint: Did you mean '{object}:{qualified}' aka '{object}:./{text}'?"
            )));
        }
        format!("in '{object}'")
    };
    let on_disk = ctx
        .repo
        .layout
        .worktree
        .as_ref()
        .is_some_and(|root| root.join(std::ffi::OsStr::from_bytes(&path)).symlink_metadata().is_ok());
    if on_disk {
        return Err(Error::invalid(format!("path '{text}' exists on disk, but not {reason}")));
    }
    Err(Error::invalid(format!("path '{text}' does not exist {reason}")))
}

fn is_path(ctx: &Context<'_>, arg: &[u8], prefixed: bool) -> bool {
    let mut bytes = arg.iter();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' => {
                bytes.next();
            }
            b'?' | b'*' | b'[' => return true,
            _ => (),
        }
    }
    let base = if prefixed { ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.cwd) } else { &ctx.cwd };
    std::fs::symlink_metadata(base.join(std::ffi::OsStr::from_bytes(arg))).is_ok()
}

fn bases<H: HashKind>(ctx: &Context<'_>, a: &[u8], b: &[u8], negate: bool, line: &mut impl FnMut(&[u8])) -> Result<()> {
    let store = ctx.objects::<H>()?;
    let mut history = crate::ranges::history(ctx, &store)?;
    let left = crate::ranges::commit(ctx, &store, a)?;
    let right = crate::ranges::commit(ctx, &store, b)?;
    for id in history.merge_bases(left, &[right])? {
        let mut value = id.hex().as_bytes().to_vec();
        if !negate {
            value.insert(0, b'^');
        }
        line(&value);
    }
    Ok(())
}

fn matching<H: HashKind>(ctx: &Context<'_>, prefix: &[u8], line: &mut impl FnMut(&[u8])) -> Result<()> {
    for id in revision::ambiguity::candidates(&ctx.objects::<H>()?, prefix)? {
        line(id.hex().as_bytes());
    }
    Ok(())
}
// Only rev-parse's display path may recover a missing intermediate commit
// from a stale graph. Keep the shared resolver strict for mutating callers.
fn cached_ancestor<H: HashKind>(ctx: &Context<'_>, spec: &[u8], err: Error, verify: bool) -> Result<Vec<u8>> {
    let fori_core::Reason::Missing(missing) = err.reason() else { return Err(err) };
    let Some(at) = spec.iter().position(|b| matches!(b, b'~' | b'^')) else { return Err(err) };
    let (base, suffix) = spec.split_at(at);
    let depth = if suffix.iter().all(|&b| b == b'^') {
        suffix.len()
    } else if let Some(digits) = suffix.strip_prefix(b"~")
        && !digits.is_empty()
        && digits.iter().all(u8::is_ascii_digit)
    {
        revision::number(digits)?
    } else {
        return Err(err);
    };
    let store = ctx.objects::<H>()?;
    let mut history = crate::ranges::history(ctx, &store)?;
    if !history.graph().is_some_and(fori_history::Graph::verify_checksums) {
        return Err(err);
    }
    let tip = revision::resolve::<H>(ctx, base)?.id;
    let mut pos = history.position(tip)?;
    let mut seen = std::collections::HashSet::new();
    let mut recovered = false;
    for _ in 0..depth {
        if !seen.insert(pos) {
            return Err(err);
        }
        let id = history.id(pos)?;
        let Some(&next) = history.get(pos)?.parents.first() else { return Err(err) };
        if id.hex().as_bytes() == missing.as_bytes() {
            recovered = true;
            if let Some(value) = ctx.repo.local_env("GIT_COMMIT_GRAPH_PARANOIA")
                && fori_repo::config_boolean(Some(value.as_encoded_bytes()))?
            {
                // Without --verify, Git also retries the argument as a
                // revision before diagnosing a possible pathname.
                for _ in 0..if verify { 1 } else { 2 } {
                    eprintln!("error: commit {id} exists in commit-graph but not in the object database");
                }
                return Err(Error::invalid("Needed a single revision"));
            }
        }
        pos = next;
    }
    if !recovered {
        return Err(err);
    }
    Ok(history.id(pos)?.hex().as_bytes().to_vec())
}

fn parent_count<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<usize> {
    let store = ctx.objects::<H>()?;
    let tip = crate::ranges::commit(ctx, &store, name)?;
    let mut history = crate::ranges::history(ctx, &store)?;
    let pos = history.position(tip)?;
    Ok(history.get(pos)?.parents.len())
}

fn resolve(
    ctx: &Context<'_>,
    spec: &[u8],
    short: Option<Option<usize>>,
    names: Names,
    hint: Hint,
    report: bool,
) -> Result<Vec<u8>> {
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, spec, short, names, hint, report, &mut Lookup::default()),
        Format::Sha256 => render::<Sha256>(ctx, spec, short, names, hint, report, &mut Lookup::default()),
    }
}

#[derive(Default)]
struct Lookup<H: HashKind> {
    index: Option<crate::stage::Snapshot<H>>,
    graph_loaded: bool,
}

fn render<H: HashKind>(
    ctx: &Context<'_>,
    spec: &[u8],
    short: Option<Option<usize>>,
    names: Names,
    hint: Hint,
    report: bool,
    lookup: &mut Lookup<H>,
) -> Result<Vec<u8>> {
    let rev = match spec.strip_prefix(b":") {
        Some(path) => revision::index_path(ctx, path, &mut lookup.index)?,
        None => revision::parse_arg::<H>(ctx, spec, hint, report, &mut lookup.graph_loaded)?,
    };
    if report
        && spec.len() >= 4
        && spec.iter().all(u8::is_ascii_hexdigit)
        && ctx.repo.config.boolean("core.warnambiguousrefs", true)?
    {
        let ambiguous = if spec.len() == 2 * H::LEN {
            let refs = revision::refs::<H>(&ctx.repo.layout)?;
            let mut found = false;
            for prefix in [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/", b"refs/"] {
                if refs.read(fori_refs::RefName::new(&[prefix, spec].concat())?)?.is_some() {
                    found = true;
                    break;
                }
            }
            found
        } else {
            rev.name.is_some() && !matches!(ctx.objects::<H>()?.find_prefix(spec)?, fori_odb::Prefix::None)
        };
        if ambiguous {
            eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(spec));
        }
    }
    if (spec.starts_with(b"main-worktree/") || spec.starts_with(b"worktrees/"))
        && let Ok(reference) = fori_refs::RefName::new(spec)
        && matches!(reference.split_scope().0, fori_refs::Scope::Main | fori_refs::Scope::Linked(_))
        && ctx.repo.config.boolean("core.warnambiguousrefs", true)?
    {
        let store = revision::refs::<H>(&ctx.repo.layout)?;
        let branch = [b"refs/heads/".as_slice(), spec].concat();
        if store.resolve(reference)?.id.is_some() && store.resolve(fori_refs::RefName::new(&branch)?)?.id.is_some() {
            eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(spec));
        }
    }
    if names == Names::Symbolic {
        return Ok(spec.to_vec());
    }
    if names == Names::Full {
        return Ok(rev.name.unwrap_or_default());
    }
    if names == Names::Abbrev {
        let Some(name) = rev.name else { return Ok(Vec::new()) };
        for prefix in [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/"] {
            if let Some(rest) = name.strip_prefix(prefix) {
                use fori_refs::RefName;
                let store = revision::refs::<H>(&ctx.repo.layout)?;
                for other in [b"".as_slice(), b"refs/", b"refs/tags/", b"refs/heads/", b"refs/remotes/"] {
                    if other == prefix {
                        continue;
                    }
                    let candidate = [other, rest].concat();
                    if let Ok(reference) = RefName::new(&candidate)
                        && store.read(reference)?.is_some()
                    {
                        return Ok(name.strip_prefix(b"refs/").unwrap_or(&name).to_owned());
                    }
                }
                return Ok(rest.to_owned());
            }
        }
        return Ok(name);
    }
    let hex = rev.id.hex();
    let bytes = hex.as_bytes();
    if let Some(n) = short {
        let objects = ctx.objects::<H>()?;
        let minimum = match n {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, &objects)?,
        };
        return Ok(revision::abbreviated(&objects, rev.id, &hex, minimum)?.to_owned());
    }
    Ok(bytes.to_owned())
}
