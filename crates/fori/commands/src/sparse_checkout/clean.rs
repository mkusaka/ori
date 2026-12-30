//! An explicit clean removes untracked files only from directories that
//! could be collapsed to a single sparse entry. A materialized tracked file
//! protects the entire directory, even when its skip bit is still on disk.
use super::{Matcher, Rules, cleanup::Cleanup, read_expanded};
use crate::{Context, ExitStatus, effects::index::LockedIndex, output_error};
use fori_core::{Error, Format, HashKind, RepoPath, Result, Sha1, Sha256};
use fori_work::checkout::{Decision, Mode, Worktree, plan};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    if !config.boolean("core.sparsecheckout", false)? {
        return Err(Error::invalid("must be in a sparse-checkout to clean directories"));
    }
    if !config.boolean("core.sparsecheckoutcone", false)? {
        return Err(Error::invalid("must be in a cone-mode sparse-checkout to clean directories"));
    }
    let mut dry = false;
    let mut force = false;
    let mut verbose = false;
    for arg in args {
        match arg.as_bytes() {
            b"--dry-run" => dry = true,
            b"--force" => force = true,
            b"--verbose" => verbose = true,
            short if short.starts_with(b"-") && short.len() > 1 => {
                for c in short.iter().skip(1) {
                    match c {
                        b'n' => dry = true,
                        b'f' => force = true,
                        b'v' => verbose = true,
                        _ => return Err(Error::unsupported("sparse-checkout clean option")),
                    }
                }
            }
            _ => return Err(Error::unsupported("sparse-checkout clean argument")),
        }
    }
    if !dry && !force && config.boolean("clean.requireforce", true)? {
        return Err(Error::invalid("for safety, refusing to clean without one of --force or --dry-run"));
    }
    let (Rules(Matcher::Cone(cone)), patterns) = Rules::load(&ctx.repo)? else {
        return Err(Error::invalid("invalid sparse-checkout cone"));
    };
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &cone, &patterns, dry, force, verbose),
        Format::Sha256 => execute::<Sha256>(ctx, &cone, &patterns, dry, force, verbose),
    }
}

fn execute<H: HashKind>(
    ctx: &mut Context<'_>,
    cone: &super::Cone,
    patterns: &[u8],
    dry: bool,
    force: bool,
    verbose: bool,
) -> Result<ExitStatus> {
    let (base, sparse) = read_expanded::<H>(ctx)?;
    let mut expanded = false;
    if base.index.conflicts().len() != 0 {
        return Err(Error::invalid("failed to convert index to a sparse index; resolve merge conflicts and try again"));
    }
    let mut tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let mut cleanup = Cleanup::default();
    let mut output = Vec::new();
    let mut previous = &[][..];
    let mut cursor = base.index.cursor();
    let mut children = Vec::new();
    let mut report = |name: &[u8]| {
        output.extend_from_slice(if dry { b"Would remove " } else { b"Removing " });
        output.extend_from_slice(name);
        output.push(b'\n');
    };
    'dirs: for slot in base.index.slots() {
        let path = base.index.path(slot)?;
        if !previous.is_empty() && path.starts_with(previous) {
            continue;
        }
        let Some(dir) = super::cleanup::excluded(cone, path) else { continue };
        previous = dir;
        let Some(raw) = dir.strip_suffix(b"/") else { continue };
        let root = RepoPath::new(raw)?;
        let Some(stat) = tree.stat(root)? else { continue };
        if stat.mode & 0o170000 != 0o040000 {
            continue;
        }
        expanded |= sparse;
        let range = base.index.directory(raw);
        if range.is_empty() {
            return Err(Error::invalid("empty sparse directory range"));
        }
        for pos in range {
            let entry = base
                .index
                .entry(base.index.slot(pos).ok_or_else(|| Error::corrupt("invalid sparse directory range"))?)?;
            if !entry.flags.skip_worktree
                || entry.flags.intent_to_add
                || entry.mode == 0o160000
                || cone.includes(entry.path)
            {
                continue 'dirs;
            }
        }
        if tree.is_cwd(root)? {
            return Err(Error::unsupported("sparse clean current directory"));
        }
        children.clear();
        tree.displace(root, &mut children)?;
        for (child, _) in &children {
            if cursor.get(child, 0)?.is_some() {
                continue 'dirs;
            }
        }
        if !verbose {
            report(dir);
        }
        for (child, actual) in children.drain(..) {
            if actual.mode & 0o170000 == 0o040000 {
                if tree.is_cwd(RepoPath::new(&child)?)? {
                    return Err(Error::unsupported("sparse clean current directory"));
                }
            } else if verbose {
                report(&child);
            }
            cleanup.names.push(child);
            cleanup.before.push(actual);
        }
        cleanup.names.push(raw.to_vec());
        cleanup.before.push(stat);
    }
    let advice = expanded && super::advise_expansion(ctx)?;
    if !dry && !cleanup.names.is_empty() {
        let Decision::Ready(mut removals) = plan::<H>(std::iter::empty(), Mode::Discard)? else {
            return Err(Error::invalid("invalid sparse cleanup plan"));
        };
        cleanup.include(&mut removals, Vec::new())?;
        let held = LockedIndex::reserve(ctx, &base)?;
        let verify = || {
            let config = super::cleanup::current_repo(ctx)?.config;
            if !config.boolean("core.sparsecheckout", false)?
                || !config.boolean("core.sparsecheckoutcone", false)?
                || !force && config.boolean("clean.requireforce", true)?
            {
                return Err(Error::invalid("sparse clean settings changed during checkout"));
            }
            super::verify_patterns(ctx, Some(patterns), "sparse clean")
        };
        verify()?;
        cleanup.save(ctx, &mut tree, &removals)?;
        let result = tree
            .execute(&removals, |_| Err(Error::invalid("unexpected writes during sparse clean")))
            .and_then(|_| verify());
        let result = match result {
            Err(error) => {
                tree.restore_unopened();
                Err(error)
            }
            Ok(()) => held.release_submodule().inspect_err(|_| {
                // A failed unlock can still have let a different writer in.
                if let Ok(_guard) = LockedIndex::reserve(ctx, &base) {
                    tree.restore_unopened();
                }
            }),
        };
        crate::restore::finish_inputs(&mut tree, false, result)?;
    }
    if advice {
        super::expansion_advice(ctx);
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

/// Call after preflighting advice.sparseIndexExpanded and publishing the change.
pub(crate) fn expansion_advice(ctx: &Context<'_>) {
    // Git sparse-index.c: ADVICE_MSG.
    eprintln!(
        "hint: The sparse index is expanding to a full index, a slow operation.\nhint: Your working directory likely has contents that are outside of\nhint: your sparse-checkout patterns. Use 'git sparse-checkout list' to\nhint: see your sparse-checkout definition and compare it to your working\nhint: directory contents. Cleaning up any merge conflicts or staged\nhint: changes before running 'git sparse-checkout clean' or 'git\nhint: sparse-checkout reapply' may assist in this cleanup."
    );
    if ctx.repo.config.raw("advice.sparseindexexpanded").is_none() {
        eprintln!("hint: Disable this message with \"git config set --global advice.sparseIndexExpanded false\"");
    }
}
