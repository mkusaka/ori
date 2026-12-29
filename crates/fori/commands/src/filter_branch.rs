//! Single-branch history filtering without a shell. Map parents before
//! children, omit empty commits, and publish the tip then its backup.
//! A successful rewrite preserves the tip tree, so no checkout is required.
use crate::{
    Context, ExitStatus, diff_tree,
    effects::refs,
    output_error, ranges,
    stage::Snapshot,
    working::{LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::{Commit, Options, Order};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{collections::HashMap, ffi::OsString, os::unix::ffi::OsStrExt, time::Instant};

struct Filter<'a> {
    force: bool,
    prune: bool,
    branch: &'a [u8],
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut filter = Filter { force: false, prune: false, branch: b"HEAD" };
    let mut literal = false;
    let mut named = false;
    for arg in args {
        match arg.as_bytes() {
            b"-f" | b"--force" if !literal => filter.force = true,
            b"--prune-empty" if !literal => filter.prune = true,
            b"--" if !literal => literal = true,
            name if !named && !name.starts_with(b"-") => {
                filter.branch = name;
                named = true;
            }
            option if !literal && option.starts_with(b"-") => {
                return Err(Error::refused_option("filter-branch", option));
            }
            _ => return Err(Error::refused("filter-branch: expected one branch")),
        }
    }
    // Do not silently bypass the destructive rewrite warning and grace
    // period. Only handle invocations that explicitly suppress it.
    if !["FILTER_BRANCH_SQUELCH_WARNING", "GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        return Err(Error::refused("filter-branch without FILTER_BRANCH_SQUELCH_WARNING"));
    }
    let layout = &ctx.repo.layout;
    if !layout.prefix.is_empty() {
        return Err(Error::refused("filter-branch outside the worktree root"));
    }
    if layout.common_dir.join("shallow").exists() {
        return Err(Error::refused("filter-branch in a shallow repository"));
    }
    if layout.common_dir.join("info/grafts").exists() {
        return Err(Error::refused("filter-branch with info/grafts"));
    }
    if layout.partial_clone.is_some() {
        return Err(Error::refused("filter-branch with extensions.partialClone"));
    }
    if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::refused("filter-branch with core.sparseCheckout"));
    }
    if ctx.repo.config.get("i18n.commitencoding").is_some() {
        return Err(Error::refused("filter-branch with i18n.commitEncoding"));
    }
    if layout.worktree.is_some() {
        // git-sh-setup's require_clean_work_tree checks the two layers
        // independently, even when the worktree matches HEAD again.
        let mut changed = |args: &[&str]| -> Result<bool> {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            Ok(diff_tree::capture_diff(ctx, &args, &mut Vec::new())? != ExitStatus::Success)
        };
        let unstaged = changed(&["--quiet", "--ignore-submodules", "--"])?;
        let staged = changed(&["--cached", "--quiet", "--ignore-submodules", "HEAD", "--"])?;
        if unstaged || staged {
            match ctx.repo.layout.format {
                Format::Sha1 => report_conflicts::<Sha1>(ctx)?,
                Format::Sha256 => report_conflicts::<Sha256>(ctx)?,
            }
        }
        if unstaged {
            eprintln!("Cannot rewrite branches: You have unstaged changes.");
        }
        if staged {
            if unstaged {
                eprintln!("Additionally, your index contains uncommitted changes.");
            } else {
                eprintln!("Cannot rewrite branches: Your index contains uncommitted changes.");
            }
        }
        if unstaged || staged {
            return Ok(ExitStatus::Failure);
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => rewrite::<Sha1>(ctx, filter),
        Format::Sha256 => rewrite::<Sha256>(ctx, filter),
    }
}

// The quiet refresh in require_clean_work_tree still reports unmerged paths.
fn report_conflicts<H: HashKind>(ctx: &mut Context<'_>) -> Result<()> {
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut previous = None;
    for slot in base.index.conflicts() {
        let path = base.index.path(slot)?;
        if previous != Some(path) {
            ctx.out.write_all(path).map_err(output_error)?;
            ctx.line(b": needs merge")?;
            previous = Some(path);
        }
    }
    Ok(())
}

// A clean index can still have an invalid cache tree after a staged change
// was undone. Bind the payload to this snapshot, not the earlier clean check.
fn refresh<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    base: Snapshot<H>,
    undo: bool,
) -> Result<()> {
    crate::effects::index::check_write_config(ctx)?;
    let head = crate::revision::head::<H>(&ctx.repo.layout)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let tree = crate::revision::tree(objects, head, &mut Vec::new())?;
    let changed = || Error::invalid("index no longer matches HEAD during filter-branch");
    let mut slots = base.index.slots();
    let payload = crate::read_tree::unpack(&crate::stage::Store(objects), Some(tree), |path, item| {
        let entry = base.index.entry(slots.next().ok_or_else(changed)?)?;
        if entry.stage != 0 || entry.path != path || entry.id != item.id || entry.mode != item.mode {
            return Err(changed());
        }
        Ok(())
    })?;
    if slots.next().is_some() {
        return Err(changed());
    }
    if !base.index.racy().is_empty() {
        let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
        crate::effects::index::preflight_racy(&base, &mut cleaner)?;
    }
    let mut updates = Updates::for_image(&base);
    // read-tree -u -m HEAD also advances the index timestamp when the
    // entries and cache tree are identical. The next add observes this.
    updates.force_write = true;
    updates.updated_workdir = true;
    updates.discard_undo = undo;
    let mut checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.prime(ctx, &payload)?;
    checked.publish(ctx)
}

fn rewrite<H: HashKind>(ctx: &mut Context<'_>, filter: Filter<'_>) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    let name = match filter.branch {
        b"HEAD" => refs.resolve(RefName::new(b"HEAD")?)?.name,
        full if full.starts_with(b"refs/") => full.to_vec(),
        short => {
            if refs.resolve(RefName::qualified(&[b"refs/tags/".as_slice(), short].concat())?)?.id.is_some() {
                return Err(Error::refused("filter-branch: ambiguous or tagged target"));
            }
            [b"refs/heads/".as_slice(), short].concat()
        }
    };
    if !name.starts_with(b"refs/heads/") {
        return Err(Error::refused("filter-branch: target outside refs/heads"));
    }
    let branch = RefName::qualified(&name)?;
    let resolved = refs.resolve(branch)?;
    if resolved.name != name {
        return Err(Error::refused("filter-branch: symbolic target"));
    }
    let old = resolved.id.ok_or_else(|| Error::refused("filter-branch: missing target"))?;
    let backup = [b"refs/original/".as_slice(), &name].concat();
    let mut existing = None;
    ranges::ref_pages(&*refs, b"refs/original/", |page| {
        for row in page.rows() {
            if !filter.force {
                return Err(Error::invalid(
                    "Cannot create a new backup.\nA previous backup already exists in refs/original/\nForce overwriting the backup with -f",
                ));
            }
            if row.name != backup {
                return Err(Error::refused("filter-branch --force with unrelated refs/original backups"));
            }
            existing = Some(row.id);
        }
        Ok(())
    })?;
    ranges::ref_pages(&*refs, b"refs/replace/", |page| {
        if page.rows().next().is_some() { Err(Error::refused("filter-branch with refs/replace")) } else { Ok(()) }
    })?;
    let backup = RefName::qualified(&backup)?;
    let objects = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &objects)?;
    let order = Options { order: Order::Topo, reverse: true, ..Default::default() };
    let ids = history.walk(&[old], order)?.collect::<Result<Vec<_>>>()?;
    let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
    let mut mapped = HashMap::<Id<H>, Option<(Id<H>, Id<H>)>>::new();
    let mut pending = Vec::new();
    let mut raw = Vec::new();
    let mut progress = Vec::new();
    let start = Instant::now();
    let mut next = 0usize;
    let mut timing = String::new();
    for (i, &id) in ids.iter().enumerate() {
        if objects.read(&id, &mut raw)? != ObjectKind::Commit {
            return Err(Error::corrupt("non-commit in history"));
        }
        let commit = Commit::<H>::parse(&raw)?;
        if commit
            .headers()
            .any(|h| ![b"tree".as_slice(), b"parent", b"author", b"committer"].iter().any(|key| h.value(key).is_some()))
            || commit.message().contains(&0)
        {
            return Err(Error::refused("filter-branch: nonstandard commit headers or NUL in message"));
        }
        let parents = commit.parents().collect::<Vec<_>>();
        let mut updated = Vec::new();
        for parent in &parents {
            if let Some(pair) =
                *mapped.get(parent).ok_or_else(|| Error::refused("filter-branch: incomplete history"))?
                && !updated.contains(&pair)
            {
                updated.push(pair);
            }
        }
        let tree = commit.tree;
        let result = if filter.prune && updated.is_empty() && tree == empty {
            None
        } else if filter.prune
            && let [pair] = updated.as_slice()
            && pair.1 == tree
        {
            Some(*pair)
        } else if parents.iter().copied().eq(updated.iter().map(|pair| pair.0)) {
            Some((id, tree))
        } else {
            let begin = commit
                .headers()
                .find(|h| h.value(b"author").is_some())
                .ok_or_else(|| Error::corrupt("missing author"))?
                .range
                .start;
            let mut bytes = format!("tree {tree}\n").into_bytes();
            for (parent, _) in updated {
                bytes.extend_from_slice(format!("parent {parent}\n").as_bytes());
            }
            bytes.extend_from_slice(raw.get(begin..).ok_or_else(|| Error::corrupt("commit headers"))?);
            let new = hash_object::<H>(ObjectKind::Commit, &bytes)?;
            pending.push(bytes);
            Some((new, tree))
        };
        mapped.insert(id, result);
        let n = i + 1;
        if n > next {
            let elapsed = start.elapsed().as_secs();
            let left = (ids.len() - n) as u64;
            let remain = left.saturating_mul(elapsed) / (n as u64);
            next = if elapsed == 0 { n } else { n.saturating_add(n / usize::try_from(elapsed).unwrap_or(usize::MAX)) };
            timing = format!("({n}/{}) ({elapsed} seconds passed, remaining {remain} predicted)", ids.len());
        }
        progress.extend_from_slice(format!("\rRewrite {id} {timing}    ").as_bytes());
    }
    progress.push(b'\n');
    let (new, _) = mapped
        .get(&old)
        .copied()
        .flatten()
        .ok_or_else(|| Error::refused("filter-branch --prune-empty would delete the branch"))?;
    let mut edits = Vec::new();
    if new != old {
        edits.push(Edit {
            name: branch,
            change: Change::Set(new),
            expected: Expected::Id(old),
            follow: Follow::NoDeref,
            message: b"filter-branch: rewrite",
        });
        edits.push(Edit {
            name: backup,
            change: Change::Set(old),
            expected: existing.map_or(Expected::Missing, Expected::Id),
            follow: Follow::NoDeref,
            message: b"filter-branch: backup",
        });
    } else if let Some(previous) = existing {
        edits.push(Edit {
            name: backup,
            change: Change::Delete,
            expected: Expected::Id(previous),
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    // The final read-tree -u -m HEAD drops resolve-undo even when the
    // selected ref is unchanged. Never hold the index across ref hooks.
    if ctx.repo.layout.worktree.is_some() {
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let undo = base.index.extension(b"REUC").is_some();
        if undo && !edits.is_empty() {
            return Err(Error::refused("filter-branch ref rewrite with resolve-undo (REUC)"));
        }
        if edits.is_empty() {
            refresh(ctx, &objects, base, undo)?;
        }
    }
    if !edits.is_empty() {
        let actor = ctx.repo.config.committer()?;
        refs::log_policy(ctx)?;
        for bytes in pending {
            objects.write(ObjectKind::Commit, &bytes)?;
        }
        // Upstream uses distinct update-ref operations. This order is
        // observable through reference-transaction hooks and log tables.
        // Do not overwrite a concurrently created backup or roll back a
        // branch another writer may already have advanced.
        for (step, edit) in edits.iter().enumerate() {
            if let Err(err) = refs::publish_as(ctx, &*refs, std::slice::from_ref(edit), &actor) {
                if step != 0 {
                    eprintln!("Branch rewritten, but backup of original commit {old} failed.");
                }
                return Err(err);
            }
        }
    }
    ctx.out.write_all(&progress).map_err(output_error)?;
    let name = String::from_utf8_lossy(&name);
    if new == old {
        eprintln!("WARNING: Ref '{name}' is unchanged");
    } else {
        ctx.line(format!("Ref '{name}' was rewritten").as_bytes())?;
    }
    Ok(ExitStatus::Success)
}
