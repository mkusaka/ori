//! Check future mail dependencies without installing rules or writing blobs.
use super::{
    Attributes, Context, Image, MailSeries, Options, Snapshot, Whitespace, files, obstructions::parents, parse::Patch,
};
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_odb::ObjectStore;
use fori_work::checkout::Smudge;
use std::collections::HashMap;

// None retains the old isolated-letter behavior: a failed hunk can still
// leave a resumable session, but no dependent path may assume its result.
#[derive(Default)]
pub(crate) struct Changes {
    layers: HashMap<Vec<u8>, Layer>,
    bytes: usize,
}

struct Layer {
    dir: Vec<u8>,
    data: Option<Vec<u8>>,
}

fn unknown() -> Error {
    Error::unsupported("am path below changed attributes")
}

pub(super) fn is_rule(name: &[u8]) -> bool {
    name.rsplit(|&b| b == b'/').next().is_some_and(|leaf| leaf.eq_ignore_ascii_case(b".gitattributes"))
}

struct Preview<'a, H: HashKind> {
    index: &'a Snapshot<H>,
    store: &'a ObjectStore<H>,
    current: Attributes,
}

impl MailSeries {
    pub(super) fn preview<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        opts: &Options,
        index: &Snapshot<H>,
        store: &ObjectStore<H>,
        patches: &[Patch<'_>],
        current: Attributes,
    ) -> Result<()> {
        let changes = &mut self.attributes;
        let mut preview = Preview { index, store, current };
        if !changes.layers.is_empty() {
            preview.check(ctx, opts, changes, patches, None)?;
        }
        let mut cursor = index.index.cursor();
        let mut changed = HashMap::new();
        for patch in patches {
            let name = patch.name()?;
            if !is_rule(name) {
                continue;
            }
            let dir = parents(name).last().unwrap_or_default();
            let key = dir.to_ascii_lowercase();
            if changed.insert(key.clone(), 0usize).is_some() {
                return Err(unknown());
            }
            let entry = cursor.get(name, 0)?;
            let project = || -> Result<Option<Vec<u8>>> {
                if name.rsplit(|&b| b == b'/').next() != Some(b".gitattributes")
                    || patch.binary.is_some()
                    || opts.rules.whitespace == Whitespace::Fix
                    || preview.current.text.contains_key(name)
                    || self.after_skip
                    || self.interactive
                    || entry.is_some_and(|e| e.flags.skip_worktree || e.mode == 0o120000)
                    || ctx.repo.config.boolean("core.sparsecheckout", false)?
                {
                    return Ok(None);
                }
                let mut base = Vec::new();
                let before = if let Some(previous) = changes.layers.get(&key) {
                    previous.data.as_deref().ok_or_else(unknown)?
                } else {
                    if let Some(e) = entry {
                        let (kind, size) = store.header(&e.id)?;
                        if kind != ObjectKind::Blob || size > 1 << 20 {
                            return Ok(None);
                        }
                        store.read(&e.id, &mut base)?;
                    }
                    if patch.old.is_some() != entry.is_some() {
                        return Ok(None);
                    }
                    &base
                };
                let mut image = Image::new(before);
                for hunk in &patch.hunks {
                    if !image.apply(hunk, &opts.rules)? {
                        return Ok(None);
                    }
                }
                let data = image.finish();
                if patch.new.is_none() && !data.is_empty() || data.len() > 1 << 20 {
                    return Ok(None);
                }
                Ok(Some(data))
            };
            let data = project()?;
            if data.is_none() && (opts.three || changes.layers.contains_key(&key)) {
                return Err(unknown());
            }
            changes.bytes += data.as_ref().map_or(0, Vec::len);
            if changes.bytes > 64 << 20 {
                return Err(unknown());
            }
            changes.layers.insert(key, Layer { dir: dir.to_vec(), data });
        }
        // The real apply uses the pre-letter stack. Also validate the stack
        // exposed to subsequent letters and to refresh after publication.
        if !changed.is_empty() {
            // A direct edit with no other path in its scope needs no
            // prediction. Preserve isolated rules even for opaque hunks.
            for path in patches.iter().flat_map(Patch::paths) {
                for dir in std::iter::once(b"".as_slice()).chain(parents(path)) {
                    if let Some(count) = changed.get_mut(&dir.to_ascii_lowercase()) {
                        *count += 1;
                    }
                }
            }
            changed.retain(|_, count| opts.three || *count > 1);
            if !changed.is_empty() {
                preview.check(ctx, opts, changes, patches, Some(&changed))?;
            }
        }
        Ok(())
    }
}

impl<H: HashKind> Preview<'_, H> {
    fn check(
        &mut self,
        ctx: &Context<'_>,
        opts: &Options,
        changes: &Changes,
        patches: &[Patch<'_>],
        after: Option<&HashMap<Vec<u8>, usize>>,
    ) -> Result<()> {
        let mut cursor = self.index.index.cursor();
        let mut stack = fori_repo::Attributes::open(&ctx.repo)?;
        let mut active = Vec::new();
        let mut root = false;
        for name in patches.iter().flat_map(Patch::paths) {
            if !std::iter::once(b"".as_slice()).chain(parents(name)).any(|dir| {
                let key = dir.to_ascii_lowercase();
                match after {
                    Some(changed) => changed.contains_key(&key),
                    None => changes.layers.contains_key(&key),
                }
            }) {
                continue;
            }
            while !active.is_empty() && !name.strip_prefix(active.as_slice()).is_some_and(|s| s.starts_with(b"/")) {
                stack.pop();
                active.truncate(active.iter().rposition(|&b| b == b'/').unwrap_or(0));
            }
            for dir in std::iter::once(b"".as_slice()).chain(parents(name)) {
                if dir.is_empty() && root || !dir.is_empty() && dir.len() <= active.len() {
                    continue;
                }
                root = true;
                active.clear();
                active.extend_from_slice(dir);
                if !dir.is_empty() && stack.resume(dir) {
                    continue;
                }
                if let Some(layer) = changes.layers.get(&dir.to_ascii_lowercase()) {
                    if layer.dir != dir {
                        return Err(unknown());
                    }
                    stack.push(dir, layer.data.as_deref().ok_or_else(unknown)?);
                } else {
                    let path =
                        if dir.is_empty() { b".gitattributes".to_vec() } else { [dir, b"/.gitattributes"].concat() };
                    let mut bytes = Vec::new();
                    if let Some(stat) = files::stat(ctx.root()?, &path)? {
                        bytes = files::read(ctx.root()?, &path, stat)?;
                    } else if let Some(e) = cursor.get(&path, 0)? {
                        self.store.read(&e.id, &mut bytes)?;
                    }
                    stack.push(dir, &bytes);
                }
            }
            let attrs = stack.query(name, false);
            super::path_rules(ctx, opts, &attrs)?;
            let recipe = Smudge::select(&attrs, &ctx.repo.policies()?.conversion)?;
            if matches!(attrs.get(b"filter"), fori_repo::Attribute::Value(_)) || self.current.filters.contains_key(name)
            {
                return Err(unknown());
            }
            if recipe.is_some() && is_rule(name) {
                return Err(unknown());
            }
            if after.is_some() {
                // A racy refresh must be able to clean the old checkout
                // image with the newly installed rules.
                if matches!(attrs.get(b"working-tree-encoding"), fori_repo::Attribute::Value(_))
                    || self.current.text.get(name).is_some_and(|old| Some(old) != recipe.as_ref())
                {
                    return Err(unknown());
                }
            } else if let Some(recipe) = recipe {
                self.current.text.insert(name.clone(), recipe);
            } else {
                self.current.text.remove(name);
            }
        }
        Ok(())
    }
}
