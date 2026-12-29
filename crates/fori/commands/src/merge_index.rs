//! Pass the three numbered index stages to a merge program. The bundled
//! one-file strategy is handled here, not looked up on PATH.
use crate::{Context, ExitStatus, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, RepoPath, Result, Sha1, Sha256};
use fori_diff::Item;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Stages<H: HashKind>(pub(super) [Option<Item<H>>; 3]);
impl<H: HashKind> Stages<H> {
    pub(super) fn lookup(base: &Snapshot<H>, name: &[u8]) -> Result<Option<Self>> {
        let mut cursor = base.index.cursor();
        if cursor.get(name, 0)?.is_some() {
            return Ok(None);
        }
        let mut stages = [None; 3];
        for (stage, dst) in (1..=3).zip(&mut stages) {
            if let Some(e) = cursor.get(name, stage)? {
                *dst = Some(Item { id: e.id, mode: e.mode });
            }
        }
        if stages.iter().all(Option::is_none) {
            return Err(Error::invalid(format!("git merge-index: {} not in the cache", String::from_utf8_lossy(name))));
        }
        Ok(Some(Self(stages)))
    }
    pub(super) fn parse(ids: &[OsString], modes: &[OsString]) -> Result<Self> {
        let mut stages = [None; 3];
        for ((id, mode), dst) in ids.iter().zip(modes).zip(&mut stages) {
            if id.is_empty() && mode.is_empty() {
                continue;
            }
            let id = Id::<H>::from_hex(id.as_bytes()).ok_or_else(|| Error::invalid("invalid merge object name"))?;
            let mode = mode
                .to_str()
                .and_then(|v| u32::from_str_radix(v, 8).ok())
                .ok_or_else(|| Error::invalid("invalid merge mode"))?;
            *dst = Some(Item { id, mode });
        }
        Ok(Self(stages))
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut rest = args;
    let once = rest.first().is_some_and(|v| v == "-o");
    if once {
        rest = rest.get(1..).unwrap_or_default();
    }
    let quiet = rest.first().is_some_and(|v| v == "-q");
    if quiet {
        rest = rest.get(1..).unwrap_or_default();
    }
    let Some((program, paths)) = rest.split_first() else { return Ok(ExitStatus::Usage) };
    if paths.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let opts = Options { program, paths, once, quiet };
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts),
        Format::Sha256 => execute::<Sha256>(ctx, opts),
    }
}

struct Options<'a> {
    program: &'a OsStr,
    paths: &'a [OsString],
    once: bool,
    quiet: bool,
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("merge-index with sparse index"));
    }
    let mut paths = Vec::new();
    let mut flags = true;
    for arg in opts.paths {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-a" if flags => {
                let start = paths.len();
                for slot in base.index.slots() {
                    let entry = base.index.entry(slot)?;
                    if entry.stage != 0 && (paths.len() == start || paths.last() != Some(&entry.path)) {
                        paths.push(entry.path);
                    }
                }
            }
            opt if flags && opt.starts_with(b"-") => return Err(Error::invalid("git merge-index: unknown option")),
            path => {
                RepoPath::new(path)?;
                if Stages::lookup(&base, path)?.is_some() {
                    paths.push(path);
                }
            }
        }
    }
    if paths.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if opts.program == "git-merge-one-file" {
        let [name] = paths.as_slice() else { return Err(Error::unsupported("multiple one-file merges")) };
        let stages = Stages::lookup(&base, name)?.ok_or_else(|| Error::invalid("missing unmerged path"))?;
        let name = name.to_vec();
        return match crate::merge_one_file::apply(ctx, base, &name, stages)? {
            ExitStatus::Success => Ok(ExitStatus::Success),
            _ if opts.quiet => Ok(ExitStatus::Failure),
            _ => Err(Error::invalid("merge program failed")),
        };
    }
    if Path::new(opts.program).file_name().is_none_or(|p| p == "git" || p.as_bytes().starts_with(b"git-")) {
        return Err(Error::unsupported("merge-index Git helper"));
    }
    let root = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
    let mut failures = 0usize;
    for name in paths {
        let Some(stages) = Stages::lookup(&base, name)? else { continue };
        let mut cmd = Command::new(opts.program);
        ctx.repo.child_env(&mut cmd);
        cmd.current_dir(root);
        for item in stages.0 {
            if let Some(v) = item {
                cmd.arg(v.id.hex().as_str());
            } else {
                cmd.arg("");
            }
        }
        cmd.arg(OsStr::from_bytes(name));
        for item in stages.0 {
            cmd.arg(item.map(|v| format!("{:o}", v.mode)).unwrap_or_default());
        }
        if !fori_core::child::status(&mut cmd, "merge").is_ok_and(|s| s.success()) {
            failures = failures.saturating_add(1);
            if !opts.once {
                break;
            }
        }
    }
    if failures == 0 {
        Ok(ExitStatus::Success)
    } else if opts.quiet {
        // Only the low byte of the failure count reaches the parent.
        Ok(ExitStatus::Code(failures.to_le_bytes().first().copied().unwrap_or(1)))
    } else {
        Err(Error::invalid("merge program failed"))
    }
}
