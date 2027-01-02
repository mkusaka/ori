use crate::{Context, config::editor, merge::preflight, ranges, revision, stage};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use std::io::Write;

/// Resolve one selected tip and its exclusions without touching the refs.
pub(super) fn squash_range<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    args: &[&[u8]],
) -> Result<(Id<H>, Vec<Id<H>>)> {
    let resolve = |name: &[u8]| ranges::commit(ctx, store, if name.is_empty() { b"HEAD" } else { name });
    let mut tips = Vec::new();
    let mut exclude = Vec::new();
    for &arg in args {
        if let Some(i) = arg.windows(2).position(|p| p == b"..") {
            if arg[i + 2..].starts_with(b".") {
                return Err(Error::unsupported("history squash symmetric range"));
            }
            exclude.push(resolve(&arg[..i])?);
            tips.push(resolve(&arg[i + 2..])?);
        } else if let Some(base) = arg.strip_prefix(b"^") {
            exclude.push(resolve(base)?);
        } else if arg.ends_with(b"^!") && args.len() == 1 {
            return Err(Error::invalid("the revision range holds a single commit; nothing to squash"));
        } else {
            tips.push(resolve(arg)?);
        }
    }
    if exclude.is_empty() || tips.is_empty() {
        return Err(Error::invalid("not a revision range"));
    }
    let mut graph = ranges::history(ctx, store)?;
    let mut tip = tips[0];
    for other in tips.into_iter().skip(1) {
        if graph.is_ancestor(tip, other)? {
            tip = other;
        } else if !graph.is_ancestor(other, tip)? {
            return Err(Error::invalid("the revision range contains more than one tip commit"));
        }
    }
    let opts = fori_history::Options {
        order: fori_history::Order::Topo,
        reverse: true,
        full_history: true,
        ..Default::default()
    };
    let range = graph.excluding(&[tip], &exclude, opts)?.collect::<Result<Vec<_>>>()?;
    if range.len() < 2 {
        return Err(Error::invalid(if range.is_empty() {
            "the revision range is empty"
        } else {
            "the revision range holds a single commit; nothing to squash"
        }));
    }
    let mut allowed = std::collections::BTreeSet::new();
    let mut raw = Vec::new();
    for (i, id) in range.iter().enumerate() {
        raw.clear();
        store.read(id, &mut raw)?;
        let c = Commit::<H>::parse(&raw)?;
        if c.parents().next().is_none() {
            return Err(Error::invalid("cannot squash down to root commit"));
        }
        if i == 0 {
            allowed.extend(c.parents());
        } else if let Some(parent) = c.parents().find(|p| !allowed.contains(p)) {
            return Err(Error::invalid(format!("parent {parent} of commit {id} is outside the revision range")));
        }
        allowed.insert(*id);
    }
    Ok((tip, range))
}

pub(super) fn edit_message<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    action: &str,
    parent: Option<Id<H>>,
    tree: Id<H>,
    body: Vec<u8>,
) -> Result<Vec<u8>> {
    let previous = parent.map(|p| revision::tree(store, p, &mut Vec::new())).transpose()?;
    edit_trees(ctx, &crate::show::Trees::new(store), action, previous, tree, body)
}

pub(super) fn edit_trees<H: HashKind>(
    ctx: &Context<'_>,
    source: &impl fori_diff::ReadTrees<H>,
    action: &str,
    previous: Option<Id<H>>,
    tree: Id<H>,
    mut body: Vec<u8>,
) -> Result<Vec<u8>> {
    let comment = editor::comment(ctx)?;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut listing = Vec::new();
    fori_diff::tree_to_tree(source, previous, Some(tree), |change| {
        let label = match (change.before, change.after) {
            (None, Some(_)) => b"new file:   ".as_slice(),
            (Some(_), None) => b"deleted:    ",
            (Some(a), Some(b)) if a.mode & 0o170000 != b.mode & 0o170000 => b"typechange: ",
            _ => b"modified:   ",
        };
        listing.extend_from_slice(comment);
        listing.push(b'\t');
        listing.extend_from_slice(label);
        fori_diff::quote_path(&mut listing, change.path, high);
        listing.push(b'\n');
        Ok(())
    })?;
    let prefix = String::from_utf8_lossy(comment);
    writeln!(body, "\n{prefix} Please enter the commit message for the {action} changes. Lines starting\n{prefix} with '{prefix}' will be ignored, and an empty message aborts the commit.")
        .map_err(crate::output_error)?;
    if !listing.is_empty() {
        writeln!(body, "{prefix} Changes to be committed:").map_err(crate::output_error)?;
        body.extend(listing);
        writeln!(body, "{prefix}").map_err(crate::output_error)?;
    }
    let output = editor::edit(ctx, "COMMIT_EDITMSG", &body)?;
    body.clear();
    editor::strip(&output, Some(comment), &mut body);
    if body.is_empty() {
        return Err(Error::invalid("Aborting commit due to empty commit message."));
    }
    Ok(body)
}

// Dry-run the simple two-tree update against the same index and worktree
// that will be checked again by checkout after the ref transaction.
pub(super) fn drop_safe<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    image: &stage::Snapshot<H>,
    [old, new]: [Id<H>; 2],
    plan: &fori_diff::merge::Plan<H>,
) -> Result<bool> {
    if ctx.repo.config.boolean("core.sparsecheckout", false)?
        || image.index.extension(b"sdir").is_some()
        || image.index.conflicts().next().is_some()
    {
        return Err(Error::unsupported("history drop with sparse or unmerged index"));
    }
    preflight::target(ctx, store, old, new, Some(plan))?;
    let source = preflight::Proposed { trees: &stage::Store(store).materialize(ctx)?, plan: Some(plan) };
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &image.index, |id, data| store.read(id, data).map(drop))?;
    let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let mut rows = image.index.cursor();
    let mut data = Vec::new();
    let mut safe = true;
    fori_diff::tree_to_tree(&source, Some(old), Some(new), |change| {
        let name = change.path;
        if change.before.into_iter().chain(change.after).any(|item| !matches!(item.mode, 0o100644 | 0o100755))
            || name.rsplit(|&b| b == b'/').next() == Some(b".gitattributes")
            || cleaner.would_convert_observed(name)?
        {
            return Err(Error::unsupported("history drop of a special or converted path"));
        }
        let path = fori_core::RepoPath::checked(name, true, true)?;
        let entry = rows.get(name, 0)?;
        if entry.is_some_and(|e| e.flags.assume_valid || e.flags.skip_worktree || e.flags.intent_to_add)
            || entry.map(|e| fori_diff::Item { mode: e.mode, id: e.id }) != change.before
            || work.blocker(path)?.is_some()
        {
            safe = false;
        } else if let Some(old) = change.before {
            if !cleaner.read_raw_observed(name, &mut data)?.is_some_and(|f| f.mode & 0o170100 == old.mode & 0o170100)
                || fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, &data)? != old.id
            {
                safe = false;
            }
        } else if work.stat(path)?.is_some() {
            safe = false;
        }
        Ok(())
    })?;
    Ok(safe && image.unchanged(&ctx.repo.layout.index_file))
}

pub(super) fn squash_message<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    range: &[Id<H>],
    edit: bool,
) -> Result<Vec<u8>> {
    let comment = String::from_utf8_lossy(editor::comment(ctx)?);
    let mut body = Vec::new();
    let mut raw = Vec::new();
    if edit {
        writeln!(body, "{comment} This is a combination of {} commits.", range.len()).map_err(crate::output_error)?;
    }
    for (i, id) in range.iter().enumerate() {
        raw.clear();
        store.read(id, &mut raw)?;
        let c = Commit::<H>::parse(&raw)?;
        let text = c.message().trim_ascii_start();
        if c.encoding().is_some()
            || [b"fixup! ".as_slice(), b"squash! ", b"amend! "].iter().any(|p| text.starts_with(p))
        {
            return Err(Error::unsupported("encoded or autosquash message in history squash"));
        }
        if edit {
            if i == 0 {
                writeln!(body, "{comment} This is the 1st commit message:\n").map_err(crate::output_error)?;
            } else {
                writeln!(body, "{comment} This is the commit message #{}:\n", i + 1).map_err(crate::output_error)?;
            }
        }
        if edit || i == 0 {
            body.extend_from_slice(text);
            if !body.ends_with(b"\n") {
                body.push(b'\n');
            }
        }
    }
    Ok(body)
}
