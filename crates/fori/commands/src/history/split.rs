use crate::{Context, add::patch, output_error, revision, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_diff::{Item, merge::Plan, text::Workspace};
use fori_odb::ObjectStore;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

/// Select from two immutable trees. Neither an alternate on-disk index nor
/// the current worktree is needed to apply the accepted hunks.
pub(super) fn select<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    (base, original): (Option<Id<H>>, Id<H>),
    specs: &[&[u8]],
    pending: &mut Plan<H>,
) -> Result<Id<H>> {
    let args = specs.iter().map(|p| OsStr::from_bytes(p).to_owned()).collect::<Vec<_>>();
    let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &args)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("attribute pathspec in history split"));
    }
    let mut entries = BTreeMap::new();
    let trees = crate::show::Trees::new(store);
    crate::read_tree::unpack(&trees, base, |path, item| {
        entries.insert(path.to_vec(), item);
        Ok(())
    })?;
    let unified = patch::configured(ctx)?;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let paint = patch::paint::Paint::new(ctx)?;
    let minimum = revision::minimum(&ctx.repo.config, store)?;
    let mut reader = store.reader();
    let (mut before, mut after, mut text) = (Vec::new(), Vec::new(), Vec::new());
    // Refuse unsupported inputs before printing the first prompt.
    let mut changes = Vec::new();
    fori_diff::tree_to_tree(&trees, base, Some(original), |change| {
        if spec.matches(change.path, None)? {
            for item in change.before.into_iter().chain(change.after) {
                before.clear();
                if !matches!(item.mode, 0o100644 | 0o100755) {
                    return Err(Error::unsupported("special file in history split"));
                }
                if reader.read(&item.id, &mut before)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected split blob"));
                }
                if fori_diff::text::is_binary(&before) {
                    return Err(Error::unsupported("binary history split"));
                }
            }
            changes.push((change.path.to_vec(), change.before, change.after));
        }
        Ok(())
    })?;
    let mut workspace = Workspace::default();
    let mut input = io::stdin().lock();
    for (name, old, new) in changes {
        let change = fori_diff::Change { path: &name, before: old, after: new, unmerged: false };
        for (item, data) in [(old, &mut before), (new, &mut after)] {
            data.clear();
            if let Some(item) = item {
                reader.read(&item.id, data)?;
            }
        }
        text.clear();
        workspace.unified(&before, &after, unified, &mut text)?;
        let (mut header, a, b) = patch::file_header(change.path, high);
        let old_mode = change.before.map(|i| i.mode);
        let new_mode = change.after.map(|i| i.mode);
        let mode = match (old_mode, new_mode) {
            (None, Some(mode)) => {
                writeln!(header, "new file mode {mode:o}").map_err(output_error)?;
                None
            }
            (Some(mode), None) => {
                writeln!(header, "deleted file mode {mode:o}").map_err(output_error)?;
                None
            }
            (Some(old), Some(new)) if old != new => Some(format!("old mode {old:o}\nnew mode {new:o}\n").into_bytes()),
            _ => None,
        };
        if before != after || old_mode.is_none() || new_mode.is_none() {
            header.extend_from_slice(b"index ");
            for (i, item) in [change.before, change.after].into_iter().enumerate() {
                if i != 0 {
                    header.extend_from_slice(b"..");
                }
                if let Some(item) = item {
                    header.extend_from_slice(revision::abbreviated(store, item.id, &item.id.hex(), minimum)?);
                } else {
                    header.extend(std::iter::repeat_n(b'0', minimum));
                }
            }
            if let (Some(old), Some(new)) = (old_mode, new_mode)
                && old == new
            {
                write!(header, " {old:o}").map_err(output_error)?;
            }
            header.push(b'\n');
        }
        if !text.is_empty() {
            patch::patch_labels(&mut header, old_mode.map(|_| a.as_slice()), new_mode.map(|_| b.as_slice()));
        }
        let prompt = if old_mode.is_none() {
            "Stage addition"
        } else if new_mode.is_none() {
            "Stage deletion"
        } else {
            "Stage this hunk"
        };
        let mut pieces = patch::pieces::Pieces::new(&text, mode, prompt, false);
        pieces.for_private_index();
        pieces.decorate(ctx, &paint, &mut header)?;
        ctx.out.write_all(&header).map_err(output_error)?;
        let quit = pieces.interact(&ctx.repo, ctx.out, &mut input, patch::Edit::<H>::Restore(&before))?;
        ctx.line(b"")?;
        if pieces.any_selected() {
            if new_mode.is_none() {
                entries.remove(change.path);
            } else {
                let chosen = pieces.assemble()?;
                let bytes = if chosen == text {
                    after.clone()
                } else {
                    crate::apply::selected(&before, &chosen, false, true)?
                        .ok_or_else(|| Error::invalid("selected split hunks do not apply"))?
                };
                let id = hash_object::<H>(ObjectKind::Blob, &bytes)?;
                let mode = if pieces.mode_selected() || old_mode.is_none() { new_mode } else { old_mode };
                entries.insert(
                    change.path.to_vec(),
                    Item { id, mode: mode.ok_or_else(|| Error::invalid("missing split mode"))? },
                );
                if change.before.is_none_or(|i| i.id != id) && change.after.is_none_or(|i| i.id != id) {
                    pending.blobs.entry(id).or_insert(bytes);
                }
            }
        }
        if quit {
            break;
        }
    }
    let edits = entries
        .iter()
        .map(|(path, item)| {
            fori_index::Edit::Put(fori_index::Entry {
                path,
                stage: 0,
                mode: item.mode,
                id: item.id,
                flags: Default::default(),
                stat: Default::default(),
            })
        })
        .collect::<Vec<_>>();
    let index = fori_index::Index::empty();
    let scratch =
        stage::PrivateTrees { store: stage::Store(store), trees: Default::default(), blobs: Some(&pending.blobs) };
    let (root, _) = fori_diff::trees_for_splice(&scratch, &index.splice(&edits, &Default::default())?)?;
    pending.trees.extend(scratch.trees.into_inner());
    if base == Some(root) || base.is_none() && entries.is_empty() {
        return Err(Error::invalid("split commit is empty"));
    }
    if root == original {
        return Err(Error::invalid("split commit tree matches original commit"));
    }
    Ok(root)
}
