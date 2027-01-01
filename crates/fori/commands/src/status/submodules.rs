//! Gitlinks name commits in the child store. Never ask the superproject
//! for a child's history, even while preparing a status summary.
use super::{Options, Record, Untracked};
use crate::submodule::children::{Check, Child};
use crate::{Context, output_error, revision};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{Commit, History, Need, Page};
use fori_repo::{Config, Scope, Source};
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Ignore {
    None,
    Untracked,
    Dirty,
    All,
}
impl Ignore {
    pub(super) fn listing(self, untracked: Untracked, explicit: Option<Self>) -> Untracked {
        // An explicit --ignore-submodules=none overrides -uno for the child.
        match (explicit, self) {
            (_, Self::Untracked) => Untracked::No,
            (Some(Self::None), _) => Untracked::Normal,
            _ => untracked,
        }
    }

    pub(crate) fn parse(s: &[u8]) -> Result<Self> {
        match s {
            b"none" => Ok(Self::None),
            b"untracked" => Ok(Self::Untracked),
            b"dirty" => Ok(Self::Dirty),
            b"all" => Ok(Self::All),
            _ => Err(Error::invalid("invalid ignore-submodules setting")),
        }
    }
}

pub(crate) fn manifest<H: HashKind>(ctx: &Context<'_>, index: &fori_index::Image<H>) -> Result<Config> {
    manifest_mode(ctx, index, false)
}

fn manifest_mode<H: HashKind>(ctx: &Context<'_>, index: &fori_index::Image<H>, observing: bool) -> Result<Config> {
    let mut modules = Config::default();
    let mut data = Vec::new();
    // An unmerged .gitmodules can contain conflict markers, not config.
    let mut unmerged = false;
    for slot in index.conflicts() {
        match index.path(slot)?.cmp(b".gitmodules") {
            std::cmp::Ordering::Less => continue,
            std::cmp::Ordering::Equal => unmerged = true,
            std::cmp::Ordering::Greater => (),
        }
        break;
    }
    if !unmerged {
        let mut cleaner = fori_work::Cleaner::new(&ctx.repo, index)?;
        let regular = if observing {
            cleaner.read_raw_observed(b".gitmodules", &mut data)?.is_some_and(|stat| stat.mode & 0o170000 == 0o100000)
        } else {
            cleaner.read_raw(b".gitmodules", &mut data)?
        };
        if regular {
            modules.parse(Source { scope: Scope::Local, file: Some(ctx.root()?.join(".gitmodules")) }, &data)?;
        }
    }
    Ok(modules)
}

pub(super) fn policy<H: HashKind>(
    ctx: &Context<'_>,
    index: &fori_index::Image<H>,
    path: &[u8],
    explicit: Option<Ignore>,
    observing: bool,
) -> Result<Ignore> {
    if let Some(ignore) = explicit {
        return Ok(ignore);
    }
    let modules = manifest_mode(ctx, index, observing)?;
    let config = &ctx.repo.config;
    let name = config
        .entries()
        .rev()
        .chain(modules.entries().rev())
        .find_map(|(_, key, value)| {
            let n = key.strip_prefix(b"submodule.")?.strip_suffix(b".path")?;
            (value == Some(path)).then_some(n)
        })
        .unwrap_or(path);
    let value = config.entries().rev().chain(modules.entries().rev()).find_map(|(_, key, value)| {
        let n = key.strip_prefix(b"submodule.")?.strip_suffix(b".ignore")?;
        (n == name).then_some(value).flatten()
    });
    Ignore::parse(value.or_else(|| config.get("diff.ignoresubmodules")).unwrap_or(b"none"))
}

// diff-lib.c:run_diff_files obtains the disk mode from the first stage, then
// compares the worktree to stage two, never the last stage in the group.
pub(super) fn conflict<H: HashKind>(
    ctx: &Context<'_>,
    index: &fori_index::Image<H>,
    opts: &Options,
    first: fori_index::Entry<'_, H>,
    ours: fori_diff::Item<H>,
    directory: bool,
    disk: u32,
) -> Result<(u32, [u8; 4])> {
    let path = first.path;
    let observing = !opts.removing_worktree;
    let mut gitlink = directory && first.mode == 0o160000;
    if directory && !gitlink {
        let cwd = ctx.root()?.join(OsStr::from_bytes(path));
        if fori_repo::Repository::resolve_child_git_dir(&cwd)?.is_some() {
            let child = Child::open(&cwd, ctx.repo.layout.format, &ctx.overrides, Check::Worktree("submodule layout"))?;
            gitlink = revision::head::<H>(&child.repo.layout)?.id.is_some();
        }
    }
    if !gitlink {
        let sub = if !directory
            && ours.mode == 0o160000
            && policy(ctx, index, path, opts.ignore, observing)? != Ignore::All
        {
            *b"S..."
        } else {
            *b"N..."
        };
        return Ok((disk, sub));
    }
    let sub = if ours.mode == 0 {
        *b"S..."
    } else if ours.mode != 0o160000 {
        *b"SC.."
    } else {
        let ignore = policy(ctx, index, path, opts.ignore, observing)?;
        if ignore == Ignore::All {
            *b"S..."
        } else {
            super::submodule(
                ctx,
                path,
                ours.id,
                ignore.listing(opts.untracked, opts.ignore),
                ignore == Ignore::Dirty,
                observing,
            )?
        }
    };
    Ok((0o160000, sub))
}

pub(super) fn summaries<H: HashKind>(
    ctx: &Context<'_>,
    index: &fori_index::Image<H>,
    opts: &Options,
    records: &[Record<H>],
    names: &[u8],
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if !opts.long || opts.ignore == Some(Ignore::All) {
        return Ok(out);
    }
    let Some(setting) = ctx.repo.config.raw("status.submodulesummary") else { return Ok(out) };
    let limit = match setting.and_then(|s| std::str::from_utf8(s).ok()?.parse::<i32>().ok()) {
        Some(0) => return Ok(out),
        Some(n) if n > 0 => n as usize,
        Some(_) => usize::MAX,
        None if fori_repo::config_boolean(setting)? => usize::MAX,
        None => return Ok(out),
    };
    for staged in [true, false] {
        let mut first = true;
        for r in records {
            if r.index.mode != 0o160000 || (if staged { r.x == b'.' } else { !matches!(r.sub, [b'S', b'C', _, _]) }) {
                continue;
            }
            let path = names.get(r.name.clone()).ok_or_else(|| Error::corrupt("gitlink path"))?;
            if policy(ctx, index, path, opts.ignore, !opts.removing_worktree)? == Ignore::All {
                continue;
            }
            let cwd = ctx.root()?.join(OsStr::from_bytes(path));
            if !cwd.join(".git").exists() {
                continue;
            }
            let check = Check::Worktree("submodule summary layout");
            let child = Child::open(&cwd, ctx.repo.layout.format, &ctx.overrides, check)?;
            let (old, new) = if staged {
                (r.head.id, r.index.id)
            } else {
                let Some(tip) = revision::head::<H>(&child.repo.layout)?.id else { continue };
                (r.index.id, tip)
            };
            if old == new {
                continue;
            }
            let mut child_out = std::io::sink();
            let child = child.context(cwd, &mut child_out);
            let store = child.objects::<H>()?;
            let mut history = crate::ranges::history(&child, &store)?;
            let (mut messages, mut count) = (Vec::new(), 0usize);
            if old.is_null() {
                let mut bytes = Vec::new();
                store.read(&new, &mut bytes)?;
                subject(&mut messages, b'>', Commit::<H>::parse(&bytes)?.message());
                count = 1;
            } else {
                for (tip, exclude, marker) in [(old, new, b'<'), (new, old, b'>')] {
                    count = count.saturating_add(side(
                        &mut history,
                        tip,
                        exclude,
                        marker,
                        limit.saturating_sub(count),
                        &mut messages,
                    )?);
                }
            }
            if first {
                out.extend_from_slice(if staged {
                    b"Submodule changes to be committed:\n\n"
                } else {
                    b"Submodules changed but not updated:\n\n"
                });
                first = false;
            }
            out.extend_from_slice(b"* ");
            out.extend_from_slice(path);
            writeln!(out, " {:.7}...{:.7} ({count}):", old.hex().as_str(), new.hex().as_str()).map_err(output_error)?;
            out.extend_from_slice(&messages);
            out.push(b'\n');
        }
    }
    Ok(out)
}
fn side<H: HashKind>(
    history: &mut History<'_, H>,
    tip: Id<H>,
    exclude: Id<H>,
    marker: u8,
    limit: usize,
    out: &mut Vec<u8>,
) -> Result<usize> {
    let mut walk = history.excluding(&[tip], &[exclude], Default::default())?;
    let mut page = Page::default();
    let mut n = 0usize;
    while walk.read_page(Need::Bodies, 32, &mut page)? {
        for (_, body) in page.bodies() {
            if n < limit {
                subject(out, marker, Commit::<H>::parse(body)?.message());
            }
            n = n.saturating_add(1);
        }
    }
    Ok(n)
}
fn subject(out: &mut Vec<u8>, marker: u8, msg: &[u8]) {
    out.extend_from_slice(&[b' ', b' ', marker, b' ']);
    out.extend_from_slice(msg.split(|&c| c == b'\n').next().unwrap_or_default());
    out.push(b'\n');
}
