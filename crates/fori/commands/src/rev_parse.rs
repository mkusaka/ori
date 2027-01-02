//! Layout queries do not open the object store. Verification delays output until the last argument.
mod output;
pub(super) mod parseopt;
mod paths;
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
            parseopt::quote(&mut line, word.as_bytes(), true);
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
    Loose,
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
    crate::refs::default_config(ctx)?;
    match ctx.repo.layout.format {
        Format::Sha1 => parse::<Sha1>(ctx, args),
        Format::Sha256 => parse::<Sha256>(ctx, args),
    }
}

fn parse<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    // The single object-name query needs neither a pending argument nor
    // output buffering. Unborn HEAD still needs DWIM and path diagnostics.
    if matches!(args,[name] if name == "HEAD") || matches!(args,[verify,name] if verify=="--verify" && name=="HEAD") {
        let head = revision::initial_head(ctx, &*revision::refs::<H>(&ctx.repo.layout)?)?.id.map(|id| id.hex());
        if let Some(hex) = head {
            ctx.line(hex.as_bytes())?;
            return Ok(ExitStatus::Success);
        }
    }
    let mut output = Vec::new();
    let mut select = output::Selection::default();
    let mut verify = false;
    let mut names = Names::Id;
    let mut quiet = false;
    let mut absolute = None;
    let mut end = false;
    let mut negate = false;
    let mut short = None;
    let mut pending = None;
    let mut fallback: Option<&[u8]> = None;
    let mut lookup = Lookup::<H>::default();
    let mut multiple = false;
    let mut symbolic = false;
    let separator = args.iter().any(|arg| arg == "--");
    let mut paths = false;
    let mut output_prefix = None;
    let mut args = args.iter();
    let mut exclusions = crate::ranges::groups::Exclusions::default();
    while let Some(arg) = args.next() {
        let layout = &ctx.repo.layout;
        // Repository facts are raw lines even when argument output is quoted.
        let mut line = |value: &[u8]| {
            output.extend_from_slice(value);
            output.push(b'\n');
        };
        let filename = |path: &[u8]| match output_prefix {
            Some(prefix) if !path.starts_with(b"/") => [prefix, path].concat(),
            _ => path.to_vec(),
        };
        // After --end-of-options even a flag-shaped name is a revision.
        match if end && arg != "--" { b"".as_slice() } else { arg.as_bytes() } {
            _ if paths => {
                if !select.files() {
                    continue;
                }
                let path = filename(arg.as_bytes());
                select.show(&mut output, &path);
                if arg.as_bytes().starts_with(b"-") {
                    ctx.out.write_all(&output).map_err(crate::output_error)?;
                    return Err(Error::invalid(format!(
                        "option '{}' must come before non-option arguments",
                        arg.to_string_lossy()
                    )));
                }
                if !is_path(ctx, &path, output_prefix.is_some()) {
                    ctx.out.write_all(&output).map_err(crate::output_error)?;
                    return Err(missing_path(arg));
                }
            }
            b"--" | b"--end-of-options" => {
                if (!select.no_revs || !select.no_flags || (arg == "--" && args.len() != 0))
                    && let Some(spec) = fallback.take()
                {
                    emit_default::<H>(ctx, spec, short, names, &mut |v| select.revision(&mut output, v, negate))?;
                }
                if select.separator() {
                    select.show(&mut output, arg.as_bytes());
                }
                if arg == "--" {
                    if select.files() {
                        for path in args {
                            select.show(&mut output, &filename(path.as_bytes()));
                        }
                    }
                    break;
                }
                end = true;
            }
            b"--revs-only" => select.revs_only = true,
            b"--no-revs" => select.no_revs = true,
            b"--flags" => select.flags_only = true,
            b"--no-flags" => select.no_flags = true,
            b"--sq" => select.quoted = true,
            b"--verify" => {
                select.verify();
                verify = true;
            }
            b"--default" => {
                fallback =
                    Some(args.next().ok_or_else(|| Error::invalid("--default requires an argument"))?.as_bytes());
            }
            b"-n" => {
                let Some(limit) = args.next() else {
                    ctx.out.write_all(&output).map_err(crate::output_error)?;
                    return Err(Error::invalid("-n requires an argument"));
                };
                if select.revision_flags() {
                    select.show(&mut output, b"-n");
                    select.show(&mut output, limit.as_bytes());
                }
            }
            b"-q" | b"--quiet" => quiet = true,
            b"--not" => negate = !negate,
            opt if opt.starts_with(b"--exclude=") || opt.starts_with(b"--exclude-hidden=") => {
                exclusions.push(ctx, opt)?
            }
            group
                if matches!(group, b"--bisect" | b"--all" | b"--branches" | b"--tags" | b"--remotes")
                    || [b"--branches=".as_slice(), b"--tags=", b"--remotes=", b"--glob="]
                        .iter()
                        .any(|k| group.starts_with(k)) =>
            {
                if exclusions.incompatible(group) {
                    return Ok(ExitStatus::Negative);
                }
                let mut emit = |value: &[u8], negative| {
                    if select.no_revs {
                        return;
                    }
                    fallback = None;
                    select.revision(&mut output, value, negative != negate);
                };
                let (mode, width) = if select.no_revs { (Names::Id, None) } else { (names, short) };
                group_refs::<H>(ctx, group, mode, width, &exclusions, &mut emit)?;
                exclusions = crate::ranges::groups::Exclusions::default();
            }
            b"--prefix" => {
                let prefix = args.next().ok_or_else(|| Error::invalid("--prefix requires an argument"))?.as_bytes();
                ctx.repo.layout.prefix = prefix.to_vec();
                output_prefix = Some(prefix);
            }
            b"--path-format" => {
                ctx.out.write_all(&output).map_err(crate::output_error)?;
                return Err(Error::invalid("--path-format requires an argument"));
            }
            b"--path-format=absolute" => absolute = Some(true),
            b"--path-format=relative" => absolute = Some(false),
            value if let Some(mode) = value.strip_prefix(b"--path-format=") => {
                ctx.out.write_all(&output).map_err(crate::output_error)?;
                return Err(Error::invalid(format!(
                    "unknown argument to --path-format: {}",
                    String::from_utf8_lossy(mode)
                )));
            }
            b"--symbolic" | b"--symbolic-full-name" => {
                symbolic = true;
                if !matches!(names, Names::Loose | Names::Abbrev) {
                    names = if arg == "--symbolic" { Names::Symbolic } else { Names::Full };
                }
            }
            b"--abbrev-ref" if !ctx.repo.config.boolean("core.warnambiguousrefs", true)? => names = Names::Loose,
            b"--abbrev-ref" | b"--abbrev-ref=strict" => names = Names::Abbrev,
            b"--abbrev-ref=loose" => names = Names::Loose,
            b"--git-common-dir" | b"--git-path" => {
                let path = if arg == "--git-path" {
                    let Some(name) = args.next() else {
                        ctx.out.write_all(&output).map_err(crate::output_error)?;
                        return Err(Error::invalid("--git-path requires an argument"));
                    };
                    Some(name.as_bytes())
                } else {
                    None
                };
                match paths::display(ctx, path, absolute) {
                    Ok(value) => line(&value),
                    Err(error) => {
                        if matches!(error.reason(), fori_core::Reason::Invalid(_) | fori_core::Reason::Io { .. }) {
                            ctx.out.write_all(&output).map_err(crate::output_error)?;
                        }
                        return Err(error);
                    }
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
                let path = shared::<H>(ctx)?;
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
            bytes if bytes == b"--short" || bytes.starts_with(b"--short=") => {
                select.verify();
                verify = true;
                short = Some(bytes.strip_prefix(b"--short=").map(|raw| {
                    let width = revision::abbreviation_value(raw) as i32;
                    (width.max(4) as usize).min(2 * H::LEN)
                }));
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
                    if absolute == Some(false) {
                        line(&relative(&ctx.cwd, &root));
                    } else {
                        line(root.as_os_str().as_bytes());
                    }
                }
            }
            b"--is-bare-repository" => {
                let bare = layout.worktree.is_none() && ctx.repo.config.boolean("core.bare", true)?;
                line(if bare { b"true" } else { b"false" });
            }
            b"--output-object-format" => return Err(Error::invalid("no object format specified")),
            bytes if let Some(mode) = bytes.strip_prefix(b"--output-object-format=") => {
                if mode != b"storage"
                    && !matches!((layout.format, mode), (Format::Sha1, b"sha1") | (Format::Sha256, b"sha256"))
                {
                    return Err(Error::invalid(format!(
                        "unsupported object format: {}",
                        String::from_utf8_lossy(mode)
                    )));
                }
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
                if !select.revision_flags() {
                    continue;
                }
                let seconds = crate::rev_list::time(raw)?;
                let key = if value.starts_with(b"--since=") || value.starts_with(b"--after=") {
                    "max-age"
                } else {
                    "min-age"
                };
                select.show(&mut output, format!("--{key}={seconds}").as_bytes());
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
                let store = ctx.objects::<H>()?;
                let ids = store.prefix_matches(prefix)?;
                if !select.no_revs && !ids.is_empty() {
                    fallback = None;
                    let mut widths = Vec::new();
                    if let Some(limit) = short {
                        let minimum = match limit {
                            Some(n) => n,
                            None => revision::minimum(&ctx.repo.config, &store)?,
                        };
                        widths.resize(ids.len(), 0);
                        store.abbreviations(&ids, minimum, &mut widths)?;
                    }
                    for (index, id) in ids.iter().enumerate() {
                        let hex = id.hex();
                        let width = widths.get(index).copied().unwrap_or(2 * H::LEN);
                        let value =
                            hex.as_bytes().get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))?;
                        select.revision(&mut output, value, negate);
                    }
                }
            }
            bytes if let Some(mode) = bytes.strip_prefix(b"--abbrev-ref=") => {
                return Err(Error::invalid(format!(
                    "unknown mode for --abbrev-ref: {}",
                    String::from_utf8_lossy(mode)
                )));
            }
            bytes if bytes.starts_with(b"-") => {
                if select.flag(bytes) {
                    select.show(&mut output, bytes);
                }
            }
            _ => {
                let spec = arg.as_bytes();
                let arg_spec = spec.strip_prefix(b"^").unwrap_or(spec);
                let expanded = expand::<H>(ctx, spec, names, symbolic, short, !quiet, |value, negative| {
                    if !select.no_revs {
                        fallback = None;
                        select.revision(&mut output, value, negative != negate);
                    }
                });
                let resolved = match expanded {
                    Ok(true) => continue,
                    Ok(false) => lookup.resolve(ctx, arg_spec, Hint::Any, !quiet),
                    Err(e) if mark_failure(&e) => {
                        ctx.out.write_all(&output).map_err(crate::output_error)?;
                        return Err(e);
                    }
                    Err(e) if verify && matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                        Err(Error::invalid("Needed a single revision"))
                    }
                    Err(e) => return Err(e),
                };
                let value = match resolved.or_else(|err| {
                    if short.is_some() || names != Names::Id || !matches!(err.reason(), fori_core::Reason::Missing(_)) {
                        return Err(err);
                    }
                    cached_ancestor::<H>(ctx, spec, err, verify).map(|rev| (rev, false))
                }) {
                    Ok(value) => value,
                    Err(e) if verify && matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                        // Prompt clients need the preceding repository facts even
                        // when HEAD is unborn. Never flush on an unsupported query.
                        ctx.out.write_all(&output).map_err(crate::output_error)?;
                        if !quiet || mark_failure(&e) && nested_mark(arg_spec) {
                            return Err(e);
                        }
                        // Empty and exhausted reflogs are fatal even with -q, unlike missing names.
                        return Ok(
                            if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("log for ")) {
                                ExitStatus::Fatal
                            } else {
                                ExitStatus::Failure
                            },
                        );
                    }
                    Err(e)
                        if !verify
                            && (matches!(e.reason(), fori_core::Reason::Invalid(message) if message == "Needed a single revision")
                                || quiet && mark_failure(&e) && !nested_mark(arg_spec)) =>
                    {
                        if separator {
                            ctx.out.write_all(&output).map_err(crate::output_error)?;
                            return Err(Error::invalid(format!("bad revision '{}'", arg.to_string_lossy())));
                        }
                        if let Some(default) = fallback.take() {
                            emit_default::<H>(ctx, default, short, names, &mut |v| {
                                select.revision(&mut output, v, negate)
                            })?;
                        }
                        paths = true;
                        if !select.files() {
                            continue;
                        }
                        let path = filename(spec);
                        select.show(&mut output, &path);
                        if is_path(ctx, &path, output_prefix.is_some()) {
                            continue;
                        }
                        if spec.starts_with(b":/") || revision::split_path(spec).1.is_none() {
                            ctx.out.write_all(&output).map_err(crate::output_error)?;
                            if spec.starts_with(b"-") {
                                return Err(Error::invalid(format!(
                                    "option '{}' must come before non-option arguments",
                                    arg.to_string_lossy()
                                )));
                            }
                            return Err(revision::unknown_argument(arg.as_bytes()));
                        }
                        if let (name, Some(path)) = revision::split_path(spec) {
                            let diagnosis = diagnose::<H>(ctx, name, path, lookup.index.as_ref());
                            if diagnosis
                                .as_ref()
                                .is_err_and(|err| matches!(err.reason(), fori_core::Reason::Invalid(_)))
                            {
                                ctx.out.write_all(&output).map_err(crate::output_error)?;
                            }
                            diagnosis?;
                        }
                        return Err(e);
                    }
                    Err(e) => {
                        if mark_failure(&e) {
                            ctx.out.write_all(&output).map_err(crate::output_error)?;
                        }
                        return Err(e);
                    }
                };
                let negative = spec.starts_with(b"^");
                if verify {
                    // Options after the argument still affect rendering and failure status.
                    multiple |= pending.replace((value, negative, arg_spec)).is_some();
                } else if !select.no_revs {
                    fallback = None;
                    let rendered = render(ctx, arg_spec, value, short, names)?;
                    select.revision(&mut output, &rendered, negative != negate);
                }
            }
        }
    }
    let mut valid = false;
    if let Some((value, negative, original)) = pending {
        valid = !multiple;
        if valid && !select.no_revs {
            let rendered = render(ctx, original, value, short, names)?;
            select.revision(&mut output, &rendered, negative != negate);
        }
    } else if let Some(spec) = fallback {
        emit_default::<H>(ctx, spec, short, names, &mut |value| {
            valid = true;
            select.revision(&mut output, value, negate);
        })?;
    }
    if verify && !valid {
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        if quiet {
            return Ok(ExitStatus::Failure);
        }
        return Err(Error::invalid("Needed a single revision"));
    }
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn emit_default<H: HashKind>(
    ctx: &Context<'_>,
    spec: &[u8],
    short: Option<Option<usize>>,
    names: Names,
    line: &mut impl FnMut(&[u8]),
) -> Result<()> {
    match Lookup::<H>::default().resolve(ctx, spec, Hint::Any, false) {
        Ok(rev) => line(&render(ctx, spec, rev, short, names)?),
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => (),
        Err(e) => return Err(e),
    }
    Ok(())
}

fn group_refs<H: HashKind>(
    ctx: &Context<'_>,
    group: &[u8],
    names: Names,
    short: Option<Option<usize>>,
    exclusions: &crate::ranges::groups::Exclusions,
    line: &mut impl FnMut(&[u8], bool),
) -> Result<()> {
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let objects = if names == Names::Id && short.is_some() { Some(ctx.objects::<H>()?) } else { None };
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
                let value = match names {
                    Names::Id if let Some(store) = &objects => object_name(ctx, store, row.id, short)?,
                    Names::Id => row.id.hex().as_bytes().to_vec(),
                    Names::Symbolic => name.to_vec(),
                    _ => output::group_name(
                        store.as_ref(),
                        name,
                        names,
                        ctx.repo.config.boolean("core.warnambiguousrefs", true)?,
                    )?,
                };
                line(&value, exclude);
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

pub(super) fn diagnose<H: HashKind>(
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
        if let Err(err) = revision::resolve_as::<H>(ctx, name, Hint::Treeish, false) {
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

pub(super) fn missing_path(arg: &std::ffi::OsStr) -> Error {
    Error::invalid(format!(
        "{}: no such path in the working tree.\nUse 'git <command> -- <path>...' to specify paths that do not exist locally.",
        arg.to_string_lossy()
    ))
}

/// Git setup.c:verify_filename: may this operand be a path without a "--" before it?
pub(super) fn is_path(ctx: &Context<'_>, arg: &[u8], prefixed: bool) -> bool {
    looks_like_pathspec(arg) || is_filename(ctx, arg, prefixed).unwrap_or(false)
}

pub(super) fn looks_like_pathspec(arg: &[u8]) -> bool {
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
    arg.starts_with(b":(")
}

/// Unlike the path fallback, revision/filename ambiguity requires a real file.
pub(super) fn is_filename(ctx: &Context<'_>, arg: &[u8], prefixed: bool) -> Result<bool> {
    if arg.is_empty() {
        // Git stats the cwd prefix for an empty word passed from below the root.
        return Ok(!prefixed && !ctx.repo.layout.prefix.is_empty());
    }
    let base = if prefixed { ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.cwd) } else { &ctx.cwd };
    let (base, arg) = if let Some(path) = arg.strip_prefix(b":/") {
        let path = path.strip_prefix(b"/").unwrap_or(path);
        (ctx.repo.layout.worktree.as_ref().unwrap_or(base), path)
    } else if let Some(path) = arg.strip_prefix(b":!").or_else(|| arg.strip_prefix(b":^")) {
        (base, path)
    } else {
        (base, arg)
    };
    if arg.is_empty() {
        return Ok(true);
    }
    let path = base.join(std::ffi::OsStr::from_bytes(arg));
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(Error::io("inspect revision path", path, e)),
    }
}

/// After command-specific options have been parsed, a path can start an
/// implicit `--` list only if the same operand did not resolve as a revision.
pub(super) fn implicit_path(ctx: &Context<'_>, arg: &[u8]) -> Result<bool> {
    implicit_path_at(ctx, arg, false)
}

pub(super) fn implicit_path_at(ctx: &Context<'_>, arg: &[u8], root: bool) -> Result<bool> {
    if arg.starts_with(b"-") || !is_path(ctx, arg, root) {
        return Ok(false);
    }
    if arg.is_empty() || arg == b".." {
        return Ok(true);
    }
    let name = arg.strip_prefix(b"^").unwrap_or(arg);
    let resolves = |name: &[u8]| crate::rev_list::resolves(ctx, if name.is_empty() { b"HEAD" } else { name });
    let range = if !crate::ranges::object_path(name)
        && let Some((left, right, _)) = crate::ranges::dots(name)
    {
        resolves(left)? && resolves(right)?
    } else {
        false
    };
    let name = name.strip_suffix(b"^!").or_else(|| name.strip_suffix(b"^@")).unwrap_or(name);
    if range || resolves(name)? {
        if ctx.repo.layout.worktree.is_some()
            && !ctx.cwd.starts_with(&ctx.repo.layout.git_dir)
            && is_filename(ctx, arg, root)?
        {
            return Err(revision::ambiguous_argument(arg, "both revision and filename"));
        }
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn verify_paths<'a>(ctx: &Context<'_>, paths: impl IntoIterator<Item = &'a [u8]>) -> Result<()> {
    verify_paths_at(ctx, paths, false)
}

pub(super) fn verify_paths_at<'a>(
    ctx: &Context<'_>,
    paths: impl IntoIterator<Item = &'a [u8]>,
    root: bool,
) -> Result<()> {
    for path in paths {
        if path.starts_with(b"-") {
            return Err(Error::invalid(format!(
                "option '{}' must come before non-option arguments",
                String::from_utf8_lossy(path)
            )));
        }
        if !is_path(ctx, path, root) {
            return Err(missing_path(std::ffi::OsStr::from_bytes(path)));
        }
    }
    Ok(())
}

pub(super) fn mark_failure(error: &Error) -> bool {
    matches!(error.reason(), fori_core::Reason::Invalid(msg)
        if msg == "HEAD does not point to a branch"
            || msg.starts_with("no such branch: '")
            || msg.starts_with("no upstream configured for branch '")
            || msg.starts_with("upstream branch '")
            || msg.starts_with("push refspecs for '")
            || msg.starts_with("push destination '")
            || msg.starts_with("push has no destination (")
            || msg.starts_with("cannot resolve 'simple' push"))
}

// object-name.c:reinterpret and repo_dwim_log resolve their inner branch
// mark without the outer verification's nonfatal dangling-mark option.
fn nested_mark(spec: &[u8]) -> bool {
    let (name, _) = revision::split_path(spec);
    let end = name.iter().position(|b| matches!(b, b'^' | b'~')).unwrap_or(name.len());
    let (base, suffix) = name.split_at(end);
    base.starts_with(b"@{-")
        || base.starts_with(b"@@{")
        || revision::branch_mark(revision::reflog::spelling(base))
        || !suffix.is_empty() && !suffix.starts_with(b"^{")
}

// Range expansions are immediate output, not candidates for --verify. Resolve
// each endpoint once so the printed tips and their ancestry cannot disagree.
fn expand<H: HashKind>(
    ctx: &Context<'_>,
    spec: &[u8],
    names: Names,
    symbolic: bool,
    short: Option<Option<usize>>,
    report: bool,
    mut emit: impl FnMut(&[u8], bool),
) -> Result<bool> {
    if spec.contains(&b':') && !revision::message_search(spec) || spec == b".." || spec.starts_with(b"^") {
        return Ok(false);
    }
    let mut lookup = Lookup::<H>::default();
    if let Some((left, right, symmetric)) = crate::ranges::dots(spec) {
        let left = if left.is_empty() { b"HEAD" } else { left };
        let right = if right.is_empty() { b"HEAD" } else { right };
        let pair = lookup
            .resolve(ctx, left, Hint::Committish, report)
            .and_then(|a| lookup.resolve(ctx, right, Hint::Committish, report).map(|b| (a, b)));
        let (a, b) = match pair {
            Ok(pair) => pair,
            Err(error) if revision::is_missing(&error) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let (first, second) = (a.0.id, b.0.id);
        emit(&render(ctx, right, b, short, names)?, false);
        emit(&render(ctx, left, a, short, names)?, !symmetric);
        if symmetric {
            let store = ctx.objects::<H>()?;
            let mut history = crate::ranges::history(ctx, &store)?;
            let peel =
                |id| crate::ranges::peel(&store, id, &mut Vec::new())?.ok_or_else(|| Error::invalid("expected commit"));
            for id in history.merge_bases(peel(first)?, &[peel(second)?])? {
                emit(&object_name(ctx, &store, id, short)?, true);
            }
        }
        return Ok(true);
    }
    let selected = crate::ranges::parent_range(spec).ok().flatten();
    let Some(name) =
        selected.map(|(name, _)| name).or_else(|| spec.strip_suffix(b"^!")).or_else(|| spec.strip_suffix(b"^@"))
    else {
        return Ok(false);
    };
    let rev = match lookup.resolve(ctx, name, Hint::Committish, report) {
        Ok(rev) => rev,
        Err(e) if revision::is_missing(&e) => return Ok(false),
        Err(e) => return Err(e),
    };
    let store = ctx.objects::<H>()?;
    let Some(tip) = crate::ranges::peel(&store, rev.0.id, &mut Vec::new())? else {
        return Ok(false);
    };
    let mut history = crate::ranges::history(ctx, &store)?;
    let pos = history.position(tip)?;
    let parents = history.get(pos)?.parents.to_vec();
    if selected.is_some_and(|(_, i)| i >= parents.len()) {
        return Ok(false);
    }
    let exclude = !spec.ends_with(b"^@");
    if exclude {
        emit(&render(ctx, name, rev, short, names)?, false);
    }
    for (i, parent) in parents.into_iter().enumerate() {
        if selected.is_some_and(|(_, index)| index != i) {
            continue;
        }
        if names == Names::Symbolic {
            emit(&[name, format!("^{}", i + 1).as_bytes()].concat(), exclude);
        } else if symbolic {
            // A generated parent has no full ref name but still consumes the default.
            emit(b"", exclude);
        } else {
            emit(&object_name(ctx, &store, history.id(parent)?, short)?, exclude);
        }
    }
    Ok(true)
}
// Only rev-parse's display path may recover a missing intermediate commit
// from a stale graph. Keep the shared resolver strict for mutating callers.
fn cached_ancestor<H: HashKind>(
    ctx: &Context<'_>,
    spec: &[u8],
    err: Error,
    verify: bool,
) -> Result<revision::Revision<H>> {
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
    Ok(revision::Revision { id: history.id(pos)?, name: None, mode: None })
}

#[derive(Default)]
struct Lookup<H: HashKind> {
    index: Option<crate::stage::Snapshot<H>>,
    graph_loaded: bool,
}

impl<H: HashKind> Lookup<H> {
    fn resolve(
        &mut self,
        ctx: &Context<'_>,
        spec: &[u8],
        hint: Hint,
        report: bool,
    ) -> Result<(revision::Revision<H>, bool)> {
        let (mut rev, mut ambiguous) = match spec.strip_prefix(b":") {
            Some(path) => (revision::index_path(ctx, path, &mut self.index)?, false),
            None => revision::parse_with_logs::<H>(
                ctx,
                spec,
                hint,
                report,
                &mut self.graph_loaded,
                revision::Logs::Listing,
            )?,
        };
        if !ambiguous && (4..=2 * H::LEN).contains(&spec.len()) && spec.iter().all(u8::is_ascii_hexdigit) {
            let warn = ctx.repo.config.boolean("core.warnambiguousrefs", true)?;
            let full = spec.len() == 2 * H::LEN;
            if full {
                // The ID wins for object output, but symbolic modes still resolve the spelling.
                let refs = revision::refs::<H>(&ctx.repo.layout)?;
                (rev.name, ambiguous) = output::resolve_name(refs.as_ref(), spec, warn)?;
            }
            if warn
                && rev.name.is_some()
                && (full || report && revision::ambiguity::lookup::<H>(ctx, spec, Hint::Any, false)?.is_some())
            {
                eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(spec));
                if full && crate::advice(&ctx.repo.config, "advice.objectnamewarning")? {
                    eprintln!(
                        "Git normally never creates a ref that ends with 40 hex characters\n\
                        because it will be ignored when you just specify 40-hex. These refs\n\
                        may be created by mistake. For example,\n\n  git switch -c $br $(git rev-parse ...)\n\n\
                        where \"$br\" is somehow empty and a 40-hex ref is created. Please\n\
                        examine these refs and maybe delete them. Turn this message off by\n\
                        running \"git config set advice.objectNameWarning false\""
                    );
                }
            }
        }
        Ok((rev, ambiguous))
    }
}

fn render<H: HashKind>(
    ctx: &Context<'_>,
    spec: &[u8],
    (rev, ambiguous): (revision::Revision<H>, bool),
    short: Option<Option<usize>>,
    names: Names,
) -> Result<Vec<u8>> {
    if names == Names::Symbolic {
        return Ok(spec.to_vec());
    }
    if names != Names::Id && ambiguous && rev.name.is_some() {
        eprintln!("error: refname '{}' is ambiguous", String::from_utf8_lossy(spec));
        return Ok(Vec::new());
    }
    if names == Names::Full {
        return Ok(rev.name.unwrap_or_default());
    }
    if matches!(names, Names::Abbrev | Names::Loose) {
        let Some(name) = rev.name else { return Ok(Vec::new()) };
        let store = revision::refs::<H>(&ctx.repo.layout)?;
        return output::shorten(store.as_ref(), &name, names);
    }
    if short.is_none() {
        return Ok(rev.id.hex().as_bytes().to_owned());
    }
    object_name(ctx, &ctx.objects::<H>()?, rev.id, short)
}

fn object_name<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    id: fori_core::Id<H>,
    short: Option<Option<usize>>,
) -> Result<Vec<u8>> {
    let hex = id.hex();
    let bytes = hex.as_bytes();
    if let Some(n) = short {
        let minimum = match n {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, objects)?,
        };
        return Ok(revision::abbreviated(objects, id, &hex, minimum)?.to_owned());
    }
    Ok(bytes.to_owned())
}
