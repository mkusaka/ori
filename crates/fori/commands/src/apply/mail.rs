use super::{Options, Target, execute, options, parse};
use crate::{Context, ExitStatus, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use std::{collections::HashSet, ffi::OsString};

pub(crate) fn validate_mail_options(ctx: &Context<'_>, args: &[OsString]) -> Result<()> {
    let (_, files) = options(&ctx.repo.config, args)?;
    if !files.is_empty() {
        return Err(Error::unsupported("am patch operands"));
    }
    Ok(())
}

// Rebase plans against private trees, not the worktree index. A context
// miss leaves the caller's three-way plan intact.
pub(crate) fn replay<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    args: &[OsString],
    [base, ours, target]: [fori_core::Id<H>; 3],
    pending: &fori_diff::merge::Plan<H>,
    minimum: usize,
) -> Result<Option<fori_diff::merge::Merged<H>>> {
    use fori_core::{ObjectKind, hash_object};
    use fori_diff::{TreeIter, append_entry};
    let (opts, _) = options(&ctx.repo.config, args)?;
    let mut raw = Vec::new();
    crate::diff_tree::LogDiff::parse(
        ctx,
        &["-p".into(), "--full-index".into(), "--no-renames".into(), "--default-prefix".into()],
    )?
    .render(store, minimum, Some(base), target, &mut raw)?;
    let patches = parse::parse(&raw, &opts)?;
    let [patch] = patches.as_slice() else { return Err(Error::unsupported("multi-path rebase patch options")) };
    let name = patch.name()?;
    if name.contains(&b'/')
        || patch.new.is_none()
        || patch.binary.is_some()
        || patch.gitlink()
        || patch.after.is_some() && patch.before != patch.after && patch.old.is_some()
    {
        return Err(Error::unsupported("special rebase patch options"));
    }
    // A merge of the original trees cannot represent a rewritten incoming blob.
    let miss = || match opts.rules.whitespace {
        super::Whitespace::Fix | super::Whitespace::Error => {
            Err(Error::unsupported("three-way rebase with whitespace changes"))
        }
        _ => Ok(None),
    };
    let create = patch.old.is_none();
    if create && ours != base {
        return miss();
    }
    let root = if create { target } else { ours };
    let mut buf = Vec::new();
    let data = if let Some(data) = pending.trees.get(&root) {
        data
    } else {
        store.read(&root, &mut buf)?;
        &buf
    };
    let mut out = Vec::new();
    let mut plan = fori_diff::merge::Plan::default();
    for entry in TreeIter::<H>::new(data) {
        let mut entry = entry?;
        if entry.name == name {
            if !matches!(entry.item.mode, 0o100644 | 0o100755) {
                return Err(Error::unsupported("non-file rebase patch"));
            }
            let mut blob = Vec::new();
            if !create {
                if let Some(bytes) = pending.blobs.get(&entry.item.id) {
                    blob.extend_from_slice(bytes);
                } else {
                    store.read(&entry.item.id, &mut blob)?;
                }
            }
            let mut image = super::Image::new(&blob);
            for hunk in &patch.hunks {
                if !image.apply(hunk, &opts.rules)? {
                    return miss();
                }
            }
            if image.errors != 0 && opts.rules.whitespace == super::Whitespace::Error {
                return Err(Error::unsupported("rebase whitespace rejection"));
            }
            let bytes = image.finish();
            entry.item.id = hash_object(ObjectKind::Blob, &bytes)?;
            plan.blobs.insert(entry.item.id, bytes);
            plan.checkout.insert(name.to_vec(), Some(entry.item));
        }
        append_entry(&mut out, entry)?;
    }
    if plan.checkout.is_empty() {
        return miss();
    }
    let root = hash_object(ObjectKind::Tree, &out)?;
    plan.trees.insert(root, out);
    Ok(Some(fori_diff::merge::Merged { root, plan }))
}

// The synthetic merge base for am contains the original patch path. Follow
// an exact first-parent rename only when both sides are unambiguous.
fn follow_rename<H: HashKind>(
    ctx: &Context<'_>,
    index: &Snapshot<H>,
    store: &fori_odb::ObjectStore<H>,
    patch: &mut parse::Patch<'_>,
) -> Result<()> {
    let (Some(old), Some((prefix, _))) = (&patch.old, patch.index) else { return Ok(()) };
    if patch.old != patch.new
        || patch.gitlink()
        || index.index.cursor().get(old, 0)?.is_some()
        || prefix.len() < 4
        || prefix.len() > 2 * H::LEN
    {
        return Ok(());
    }
    let fori_odb::Prefix::One(id) = store.find_prefix(prefix)? else { return Ok(()) };
    let Ok(parent) = crate::revision::resolve_in(ctx, b"HEAD^", store) else { return Ok(()) };
    let mut source = false;
    let mut destination = None;
    let mut ambiguous = false;
    crate::stage::changes(store, Some(parent.id), &index.index, false, |change| {
        match (change.before, change.after) {
            (Some(entry), None) if entry.id == id => {
                ambiguous |= change.path != old;
                source |= change.path == old;
            }
            (None, Some(entry)) if entry.id == id && matches!(entry.mode, 0o100644 | 0o100755) => {
                ambiguous |= destination.replace(change.path.to_vec()).is_some();
            }
            _ => (),
        }
        Ok(())
    })?;
    if source && !ambiguous && destination.is_some() {
        patch.old = destination.clone();
        patch.new = destination;
    }
    Ok(())
}

pub(crate) enum MailResult {
    Direct(ExitStatus),
    ThreeWay(ExitStatus, Progress),
}

// The published index loses the distinction between a clean merge, an
// already-applied edit and an unchanged preimage. Keep it during replay.
pub(super) enum Review {
    Modified,
    Merged { addition: bool, binary: bool, conflicted: bool },
    ModeConflict,
    Deleted,
}

#[derive(Default)]
pub(crate) struct Progress {
    pub(super) paths: std::collections::BTreeMap<Vec<u8>, Review>,
}
impl Progress {
    pub(crate) fn report(&self, ctx: &mut Context<'_>, subject: &[u8], status: ExitStatus, quiet: bool) -> Result<()> {
        use Review::*;
        let conflict =
            self.paths.values().any(|item| matches!(item, Merged { conflicted: true, .. } | ModeConflict | Deleted));
        if conflict {
            eprintln!("error: Failed to merge in the changes.");
        }
        if quiet {
            return Ok(());
        }
        ctx.line(b"Using index info to reconstruct a base tree...")?;
        let quote = ctx.repo.config.boolean("core.quotepath", true)?;
        for (path, item) in &self.paths {
            if !matches!(item, ModeConflict | Merged { addition: true, .. }) {
                let mut line = if matches!(item, Deleted) { b"A\t" } else { b"M\t" }.to_vec();
                fori_diff::quote_path(&mut line, path, quote);
                ctx.line(&line)?;
            }
        }
        if status == ExitStatus::Success || conflict {
            ctx.line(b"Falling back to patching base and 3-way merge...")?;
        }
        for (path, item) in &self.paths {
            match item {
                Modified => (),
                Deleted => ctx.line(
                    &[
                        b"CONFLICT (modify/delete): ".as_slice(),
                        path,
                        b" deleted in HEAD and modified in ",
                        subject,
                        b".  Version ",
                        subject,
                        b" of ",
                        path,
                        b" left in tree.",
                    ]
                    .concat(),
                )?,
                ModeConflict => ctx.line(&[b"CONFLICT (add/add): Merge conflict in ".as_slice(), path].concat())?,
                Merged { addition, binary, conflicted } => {
                    if *binary && *conflicted {
                        ctx.line(
                            &[b"warning: Cannot merge binary files: ".as_slice(), path, b" (HEAD vs. ", subject, b")"]
                                .concat(),
                        )?;
                    }
                    ctx.line(&[b"Auto-merging ".as_slice(), path].concat())?;
                    if *conflicted {
                        let kind: &[u8] = if *addition { b"add/add" } else { b"content" };
                        ctx.line(&[b"CONFLICT (", kind, b"): Merge conflict in ", path].concat())?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Validate every mail in the series before am owns state. Content matching
/// happens later: each image depends on the preceding message's result.
pub(crate) struct MailPatch<'a> {
    opts: Options,
    fallback: Option<Options>,
    patches: Result<Vec<parse::Patch<'a>>>,
}
#[derive(Default)]
pub(crate) struct MailSeries {
    pub after_skip: bool,
    pub dirty: bool,
    pub attributes: HashSet<Vec<u8>>,
}

impl<'a> MailPatch<'a> {
    pub(crate) fn check<H: HashKind>(ctx: &Context<'_>, raw: &'a [u8]) -> Result<Self> {
        Self::prepare::<H>(ctx, raw, false, None, &[], false)
    }
    pub(crate) fn for_am<H: HashKind>(
        ctx: &Context<'_>,
        raw: &'a [u8],
        three: bool,
        args: &[OsString],
        first: bool,
        series: &mut MailSeries,
    ) -> Result<Self> {
        Self::prepare::<H>(ctx, raw, three, Some(series), args, first)
    }
    fn prepare<H: HashKind>(
        ctx: &Context<'_>,
        raw: &'a [u8],
        three: bool,
        series: Option<&mut MailSeries>,
        args: &[OsString],
        first: bool,
    ) -> Result<Self> {
        let resumable = series.is_some();
        let after_skip = series.as_ref().is_some_and(|s| s.after_skip);
        let dirty = series.as_ref().is_some_and(|s| s.dirty);
        let mut attributes = series.map(|s| &mut s.attributes);
        let (mut opts, _) = options(&ctx.repo.config, args)?;
        opts.target = Target::Both;
        opts.am = resumable;
        opts.refresh_failed_mail = resumable && !three;
        let mut fallback = if three {
            opts.quiet = true;
            let mut fallback = args.to_vec();
            fallback.push("--3way".into());
            Some(options(&ctx.repo.config, &fallback)?.0)
        } else {
            None
        };
        // A nonempty mail part with no diff fails at application, leaving am resumable.
        let parser = fallback.as_mut().unwrap_or(&mut opts);
        parser.allow_empty = resumable;
        parser.am = resumable;
        let mut patches = if resumable {
            match parse::named(raw, parser, b".git/rebase-apply/patch") {
                Ok(patches) => patches,
                // Malformed input, unlike an unsupported operation, leaves an abortable session.
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                    return Ok(Self { opts, fallback, patches: Err(e) });
                }
                Err(e) => return Err(e),
            }
        } else {
            parse::parse(raw, parser)?
        };
        if (!resumable || parser.reject) && patches.iter().any(parse::Patch::gitlink) {
            return Err(Error::unsupported("am gitlink transition"));
        }
        parser.allow_empty = false;
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let store = ctx.objects::<H>()?;

        if first
            && three
            && opts.limits.is_empty()
            && let [patch] = patches.as_mut_slice()
        {
            follow_rename(ctx, &index, &store, patch)?;
        }
        // Check collapsed paths before am publishes its journal or an earlier letter.
        let index = if super::sparse_plan(ctx, &index, fallback.as_ref().unwrap_or(&opts), &patches)?.is_some() {
            if patches.iter().any(parse::Patch::gitlink) || opts.reject {
                return Err(Error::unsupported("complex sparse mail patch"));
            }
            crate::sparse_checkout::expand_snapshot(ctx, index)?.0
        } else {
            index
        };
        let mut cursor = index.index.cursor();
        let mut touched = HashSet::new();
        let mut deleted = HashSet::new();
        for patch in &patches {
            if patch.gitlink() {
                if !patch.simple_gitlink() || index.index.has_sparse_directories() {
                    return Err(Error::unsupported("complex gitlink patch"));
                }
                if patch.old.is_some() {
                    patch.link_id::<H>(true)?;
                }
                if patch.new.is_some() {
                    patch.link_id::<H>(false)?;
                }
            }
            if patch.copy {
                let old = patch.old.as_deref().ok_or_else(|| Error::invalid("copy without source"))?;
                if !resumable
                    || !first
                    || after_skip
                    || three
                    || opts.reject
                    || !cursor.get(old, 0)?.is_some_and(|e| matches!(e.mode, 0o100644 | 0o100755 | 0o120000))
                    || super::index::preimage(ctx.root()?, old, patch)?.is_none()
                {
                    return Err(Error::unsupported("am copy without a known file preimage"));
                }
            }
            for name in patch.paths() {
                for parent in super::obstructions::parents(name) {
                    if cursor.get(parent, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
                        return Err(Error::invalid("patch would enter a submodule"));
                    }
                }
                let entry = cursor.get(name, 0)?;
                if !patch.gitlink() && entry.as_ref().is_some_and(|e| e.mode == 0o160000) {
                    // A directory here is a child checkout, never a replaceable file.
                    super::files::stat(ctx.root()?, name)?;
                    return Err(Error::unsupported("am replacing a gitlink with a file"));
                }
                if opts.reject && cursor.get(&[name.as_slice(), b".rej"].concat(), 0)?.is_some() {
                    return Err(Error::invalid("tracked reject destination"));
                }
                if patch.new.is_none() && !patch.gitlink() {
                    deleted.insert(name);
                }
                let replacement = patch.gitlink() && patch.old.is_none() && deleted.remove(name);
                if !touched.insert(name) && !replacement {
                    return Err(Error::unsupported("am overlapping paths"));
                }
                // No later patch may depend on a rule we have not projected yet.
                if let Some(changed) = &attributes
                    && !changed.is_empty()
                    && (changed.contains(b"".as_slice())
                        || super::obstructions::parents(name).any(|dir| changed.contains(&dir.to_ascii_lowercase())))
                {
                    return Err(Error::unsupported("am path below changed attributes"));
                }
                if name.rsplit(|&b| b == b'/').next().is_some_and(|leaf| leaf.eq_ignore_ascii_case(b".gitattributes")) {
                    let Some(changed) = &mut attributes else {
                        return Err(Error::unsupported("patch changes attributes"));
                    };
                    let dir = super::obstructions::parents(name).last().unwrap_or_default();
                    if patches.iter().filter(|other| !std::ptr::eq(*other, patch)).flat_map(parse::Patch::paths).any(
                        |path| {
                            dir.is_empty()
                                || super::obstructions::parents(path).any(|parent| parent.eq_ignore_ascii_case(dir))
                        },
                    ) || patch.copy
                        || patch.rename
                        || patch.gitlink()
                        || three
                        || opts.reject
                        || patch.after == Some(0o120000)
                    {
                        return Err(Error::unsupported("am mixed or non-regular attributes change"));
                    }
                    changed.insert(dir.to_ascii_lowercase());
                }
                if let Some(entry) = entry {
                    // A dirty start saves the series for abort, but never applies it.
                    let link = entry.mode == 0o120000
                        && resumable
                        && !three
                        && !opts.reject
                        && !entry.flags.skip_worktree
                        && patch.old.as_ref() == Some(name)
                        && patch.link_source();
                    if entry.flags.intent_to_add && !dirty
                        || !link && !matches!(entry.mode, 0o100644 | 0o100755 | 0o160000)
                    {
                        return Err(Error::unsupported("am index entry"));
                    }
                    if entry.flags.skip_worktree {
                        if !resumable
                            || three
                            || opts.reject
                            || patch.copy
                            || patch.gitlink()
                            || !ctx.repo.config.boolean("core.sparsecheckout", false)?
                        {
                            return Err(Error::unsupported("am index entry"));
                        }
                        // Check the file type now; execution still verifies mode and canonical bytes.
                        super::files::stat(ctx.root()?, name)?;
                    }
                }
            }
        }
        super::preflight(ctx, fallback.as_ref().unwrap_or(&opts), &patches, &index, &store, after_skip)?;
        Ok(Self { opts, fallback, patches: Ok(patches) })
    }
    pub(crate) fn apply<H: HashKind>(self, ctx: &Context<'_>) -> Result<ExitStatus> {
        match self.apply_mail::<H>(ctx, b"")? {
            MailResult::Direct(status) | MailResult::ThreeWay(status, _) => Ok(status),
        }
    }
    pub(crate) fn apply_mail<H: HashKind>(self, ctx: &Context<'_>, subject: &[u8]) -> Result<MailResult> {
        let patches = match self.patches {
            Ok(patches) => patches,
            Err(error) => {
                eprintln!("error: {error}");
                return Ok(MailResult::Direct(ExitStatus::Failure));
            }
        };
        if patches.is_empty() {
            eprintln!("error: No valid patches in input (allow with \"--allow-empty\")");
            return Ok(MailResult::Direct(ExitStatus::Failure));
        }
        let status = execute::<H>(ctx, self.opts, &patches, None)?;
        if status == ExitStatus::Failure
            && let Some(mut opts) = self.fallback
        {
            opts.mail_subject = Some(subject.to_vec());
            opts.quiet = true;
            let mut progress = Progress::default();
            let status = execute::<H>(ctx, opts, &patches, Some(&mut progress))?;
            return Ok(MailResult::ThreeWay(status, progress));
        }
        Ok(MailResult::Direct(status))
    }
}
