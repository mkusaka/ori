use super::{Change, Options, files, parse::Patch};
use crate::{
    Context,
    stage::Snapshot,
    working::{self, Action, LockedIndex, Updates},
};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_odb::ObjectStore;
use std::path::Path;

#[derive(Default, PartialEq, Clone, Copy)]
pub(super) enum Target {
    #[default]
    Worktree,
    Both,
    Cached,
}

pub(super) struct Source {
    pub identity: Option<files::Identity>,
    pub mode: Option<u32>,
    pub bytes: Vec<u8>,
}
impl Source {
    pub(super) fn load<H: HashKind>(
        root: &Path,
        index: &Snapshot<H>,
        store: &ObjectStore<H>,
        patch: &Patch<'_>,
        target: Target,
    ) -> Result<Option<Self>> {
        let mut cursor = index.index.cursor();
        if patch.old != patch.new
            && let Some(new) = &patch.new
            && (target != Target::Cached && files::stat(root, new)?.is_some()
                || target != Target::Worktree && cursor.get(new, 0)?.is_some())
        {
            return Ok(None);
        }
        let mut source = Self { identity: None, mode: None, bytes: Vec::new() };
        let Some(name) = &patch.old else { return Ok(Some(source)) };
        if target != Target::Cached {
            let Some(id) = files::stat(root, name)? else { return Ok(None) };
            source.bytes = files::read(root, name, id)?;
            source.identity = Some(id);
            source.mode = Some(id.mode());
        }
        if target != Target::Worktree {
            let Some(entry) = cursor.get(name, 0)? else { return Ok(None) };
            if entry.flags.skip_worktree || entry.flags.intent_to_add || !matches!(entry.mode, 0o100644 | 0o100755) {
                return Err(Error::unsupported("nonregular patch index entry"));
            }
            if target == Target::Cached {
                if store.read(&entry.id, &mut source.bytes)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected patch blob"));
                }
            } else if hash_object::<H>(ObjectKind::Blob, &source.bytes)? != entry.id || source.mode != Some(entry.mode)
            {
                return Ok(None);
            }
            source.mode = Some(entry.mode);
        }
        Ok(Some(source))
    }
}
fn worktree(root: &Path, changes: &[Change]) -> Result<()> {
    for change in changes {
        files::write(
            root,
            &change.name,
            change.expected,
            change.result.as_ref().map(|(body, mode)| (body.as_slice(), *mode)),
        )?;
    }
    Ok(())
}
pub(super) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    store: &ObjectStore<H>,
    opts: &Options,
    changes: &[Change],
) -> Result<()> {
    let root = ctx.root()?;
    if opts.target == Target::Worktree {
        return worktree(root, changes);
    }
    working::check_write_config(ctx)?;
    let mut updates = Updates::for_image(&base);
    let mut blobs = Vec::new();
    for change in changes {
        let action = if let Some((data, mode)) = &change.result {
            let id = hash_object::<H>(ObjectKind::Blob, data)?;
            blobs.push((id, data));
            Action::Stage(0, id, *mode, Default::default(), Default::default())
        } else {
            Action::Remove
        };
        updates.push(&change.name, action);
    }
    let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.publish_after(ctx, || {
        let mut tx = store.transaction();
        for (expected, bytes) in blobs {
            if tx.write(ObjectKind::Blob, bytes)? != expected {
                return Err(Error::corrupt("patch object changed"));
            }
        }
        tx.commit()?;
        if opts.target == Target::Both {
            worktree(root, changes)?;
        }
        Ok(())
    })
}
