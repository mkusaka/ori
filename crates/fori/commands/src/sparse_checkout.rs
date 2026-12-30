mod clean;
pub(crate) use clean::expansion_advice;
mod cleanup;
pub(super) use cleanup::current_repo;
mod cone;
mod convert;
pub(crate) use convert::{SparseTree, expand_snapshot, read_expanded};
mod metadata;
mod modify;
mod reapply;
use modify::Operation;

use crate::{Context, ExitStatus, hash_object::unquote, output_error};
use cone::Cone;
use fori_core::{Error, Result};
use fori_repo::Ignore;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) struct Rules(Matcher);

enum Matcher {
    Cone(Cone),
    Patterns(Ignore),
}

impl Rules {
    pub(crate) fn open(ctx: &Context<'_>) -> Result<Option<Self>> {
        Self::from_repo(&ctx.repo)
    }
    pub(super) fn from_repo(repo: &fori_repo::Repository) -> Result<Option<Self>> {
        Ok(Self::snapshot(repo)?.map(|(rules, _)| rules))
    }

    pub(crate) fn snapshot(repo: &fori_repo::Repository) -> Result<Option<(Self, Vec<u8>)>> {
        repo.config.boolean("core.sparsecheckout", false)?.then(|| Self::load(repo)).transpose()
    }

    pub(crate) fn load(repo: &fori_repo::Repository) -> Result<(Self, Vec<u8>)> {
        let data = read_metadata(&repo.layout.git_dir)?;
        let rules = Self::patterns(
            &data,
            repo.config.boolean("core.sparsecheckoutcone", false)?,
            repo.config.boolean("core.ignorecase", false)?,
        );
        Ok((rules, data))
    }

    fn patterns(data: &[u8], cone: bool, fold: bool) -> Self {
        if cone {
            let lines: Vec<_> = pattern_lines(data).collect();
            if let Some(parsed) = Cone::parse(&lines, fold) {
                return Self(Matcher::Cone(parsed));
            }
            let _ = writeln!(io::stderr(), "warning: disabling cone pattern matching");
        }
        let mut matcher = Ignore::new(fold);
        matcher.push(b"", PathBuf::new(), data);
        Self(Matcher::Patterns(matcher))
    }

    // A non-cone pattern may include descendants of an excluded parent.
    pub(crate) fn descend(&self, directory_with_slash: &[u8]) -> bool {
        match &self.0 {
            Matcher::Cone(cone) => cone.includes(directory_with_slash),
            Matcher::Patterns(_) => true,
        }
    }

    pub(crate) fn covers_subtree(&self, path: &[u8]) -> bool {
        matches!(&self.0, Matcher::Cone(cone) if cone.covers(path))
    }

    pub(crate) fn includes(&self, path: &[u8]) -> bool {
        self.includes_entry(path, false)
    }

    pub(crate) fn includes_entry(&self, path: &[u8], gitlink: bool) -> bool {
        match &self.0 {
            Matcher::Cone(cone) => cone.includes(path),
            Matcher::Patterns(patterns) => {
                // A direct match overrides inherited directory membership.
                let mut name = path;
                // A gitlink has a file-like name but matches directory-only patterns.
                let mut directory = gitlink;
                loop {
                    if let Some(rule) = patterns.direct(name, directory) {
                        return rule.ignored;
                    }
                    let Some(end) = name.iter().rposition(|&c| c == b'/') else { return false };
                    name = name.split_at(end).0;
                    directory = true;
                }
            }
        }
    }
}

pub(super) fn advise_expansion(ctx: &Context<'_>) -> Result<bool> {
    crate::advice(&ctx.repo.config, "advice.sparseindexexpanded")
}

/// Git advice.c:advise_on_updating_sparse_paths. The names are original
/// pathspecs, separated by newlines, not the matched worktree entries.
pub(super) fn rejected(ctx: &Context<'_>, names: &[u8]) -> Result<()> {
    let advice = crate::advice(&ctx.repo.config, "advice.updatesparsepath")?;
    let mut err = io::stderr().lock();
    writeln!(err, "The following paths and/or pathspecs matched paths that exist\noutside of your sparse-checkout definition, so will not be\nupdated in the index:").map_err(output_error)?;
    err.write_all(names).map_err(output_error)?;
    writeln!(err).map_err(output_error)?;
    if advice {
        writeln!(err, "hint: If you intend to update such entries, try one of the following:\nhint: * Use the --sparse option.\nhint: * Disable or modify the sparsity rules.").map_err(output_error)?;
        if ctx.repo.config.raw("advice.updatesparsepath").is_none() {
            writeln!(err, "hint: Disable this message with \"git config set --global advice.updateSparsePath false\"")
                .map_err(output_error)?;
        }
    }
    Ok(())
}

pub(crate) fn verify_patterns(ctx: &Context<'_>, before: Option<&[u8]>, operation: &str) -> Result<()> {
    if let Some(before) = before
        && read_metadata(&ctx.repo.layout.git_dir)? != before
    {
        return Err(Error::invalid(format!("sparse checkout patterns changed during {operation}")));
    }
    Ok(())
}

// Never block on a replacement pipe or follow a redirected rules file while
// holding the index lock. Explicit --rules-file inputs are not repository metadata.
fn read_metadata(git: &Path) -> Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let info = git.join("info");
    let dir =
        fori_core::open_parent_nofollow(&info).map_err(|e| Error::io("open sparse-checkout directory", &info, e))?;
    let path = info.join("sparse-checkout");
    let fd = openat(&dir, "sparse-checkout", flags | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open sparse-checkout patterns", &path, e.into()))?;
    let file = fs::File::from(fd);
    if !file.metadata().map_err(|e| Error::io("stat", &path, e))?.is_file() {
        return Err(Error::invalid("expected regular sparse-checkout patterns"));
    }
    read_contents(file, &path)
}

pub(crate) fn read_rules(path: &Path) -> Result<Vec<u8>> {
    let file = fs::File::open(path).map_err(|e| Error::io("open sparse-checkout patterns", path, e))?;
    read_contents(file, path)
}

fn read_contents(file: fs::File, path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    const LIMIT: u64 = 100 * 1024 * 1024;
    file.take(LIMIT).read_to_end(&mut data).map_err(|e| Error::io("read sparse-checkout patterns", path, e))?;
    if data.len() as u64 >= LIMIT {
        return Err(Error::invalid("sparse-checkout rules too large"));
    }
    Ok(data)
}

fn pattern_lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    data.split(|&c| c == b'\n').filter_map(|line| {
        let mut line = line.strip_suffix(b"\r").unwrap_or(line);
        while let Some(trimmed) = line.strip_suffix(b" ") {
            if trimmed.iter().rev().take_while(|&&c| c == b'\\').count() % 2 != 0 {
                break;
            }
            line = trimmed;
        }
        (!line.is_empty() && !line.starts_with(b"#")).then_some(line)
    })
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((command, args)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    match command.as_bytes() {
        b"init" => modify::run(ctx, Operation::Init, args),
        b"set" => modify::run(ctx, Operation::Set, args),
        b"add" => modify::run(ctx, Operation::Add, args),
        b"disable" => modify::run(ctx, Operation::Disable, args),
        b"list" if args.is_empty() => list(ctx),
        b"reapply" => modify::run(ctx, Operation::Reapply, args),
        b"check-rules" => check(ctx, args),
        b"clean" => clean::run(ctx, args),
        _ => Err(Error::unsupported("sparse-checkout subcommand or option")),
    }
}

fn list(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    ctx.root()?;
    if !ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::invalid("this worktree is not sparse"));
    }
    let file = ctx.repo.layout.git_dir.join("info/sparse-checkout");
    let data = match read_rules(&file) {
        Ok(data) => data,
        Err(e) if e.is_not_found() => {
            let _ = writeln!(io::stderr(), "warning: this worktree is not sparse (sparse-checkout file may not exist)");
            return Ok(ExitStatus::Success);
        }
        Err(e) => return Err(e),
    };
    let mut lines: Vec<_> = pattern_lines(&data).collect();
    if ctx.repo.config.boolean("core.sparsecheckoutcone", false)? {
        if let Some(cone) = Cone::parse(&lines, false) {
            let high = ctx.repo.config.boolean("core.quotepath", true)?;
            let mut quoted = Vec::new();
            for dir in cone.dirs {
                quoted.clear();
                fori_diff::quote_path(&mut quoted, &dir, high);
                ctx.line(&quoted)?;
            }
            return Ok(ExitStatus::Success);
        }
        let _ = writeln!(io::stderr(), "warning: disabling cone pattern matching");
    }
    for line in lines.drain(..) {
        ctx.line(line)?;
    }
    Ok(ExitStatus::Success)
}

fn check(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut file = None;
    let mut cone = None;
    let mut zero = false;
    while let Some(arg) = args.next() {
        match arg {
            b"-z" => zero = true,
            b"--cone" => cone = Some(true),
            b"--no-cone" => cone = Some(false),
            b"--rules-file" => {
                let Some(path) = args.next() else { return Ok(ExitStatus::Usage) };
                file = Some(path);
            }
            value if value.starts_with(b"--rules-file=") => file = value.strip_prefix(b"--rules-file="),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let config = &ctx.repo.config;
    let fold = config.boolean("core.ignorecase", false)?;
    let rules = if let Some(path) = file {
        let data = read_rules(&ctx.cwd.join(OsStr::from_bytes(path)))?;
        if cone.unwrap_or(true) {
            Rules(Matcher::Cone(Cone::from_paths(&data, fold)?))
        } else {
            Rules::patterns(&data, false, fold)
        }
    } else if cone.is_none() && config.boolean("core.sparsecheckout", false)? {
        Rules::open(ctx)?.ok_or_else(|| Error::invalid("missing sparse-checkout patterns"))?
    } else {
        let data = read_rules(&ctx.repo.layout.git_dir.join("info/sparse-checkout"))?;
        Rules::patterns(&data, cone.unwrap_or(true), fold)
    };
    let high = config.boolean("core.quotepath", true)?;
    let delimiter = if zero { 0 } else { b'\n' };
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    let mut decoded = Vec::new();
    let mut quoted = Vec::new();
    loop {
        line.clear();
        if input.read_until(delimiter, &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        let raw = line.strip_suffix(&[delimiter]).unwrap_or(&line);
        let path = if zero { raw } else { unquote(raw.strip_suffix(b"\r").unwrap_or(raw), &mut decoded)? };
        if !rules.includes(path) {
            continue;
        }
        if zero {
            ctx.out.write_all(path).map_err(output_error)?;
            ctx.out.write_all(&[0]).map_err(output_error)?;
        } else {
            quoted.clear();
            fori_diff::quote_path(&mut quoted, path, high);
            ctx.line(&quoted)?;
        }
    }
    Ok(ExitStatus::Success)
}
