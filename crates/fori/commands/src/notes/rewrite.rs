//! Copy notes in rewrite order. A squash can map several source commits
//! to the same new object, so each copy sees the previous one's result.
use super::{blob, tree};
use crate::{Context, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
use std::os::unix::ffi::OsStrExt;

enum Combine {
    Concatenate,
    Overwrite,
    Ignore,
    Sorted,
}

pub(crate) struct Rewrite {
    selected: Vec<Vec<u8>>,
    combine: Combine,
    amend: bool,
    rebase: bool,
}

impl Rewrite {
    pub(crate) fn prepare<H: HashKind>(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        objects: &ObjectStore<H>,
        enabled: &str,
    ) -> Result<Self> {
        let config = &ctx.repo.config;
        let mut result = Self {
            selected: Vec::new(),
            combine: Combine::Concatenate,
            rebase: config.boolean(enabled, true)?,
            amend: config.boolean("notes.rewrite.amend", true)?,
        };
        if !result.rebase && !result.amend {
            return Ok(result);
        }
        let spec = std::env::var_os("GIT_NOTES_REWRITE_REF");
        let mut patterns = Vec::new();
        let mut select = |name: &[u8]| -> Result<()> {
            if !name.starts_with(b"refs/notes/") {
                return Err(Error::unsupported("rewrite outside refs/notes"));
            }
            patterns.push(fori_repo::Pattern::new(name, false, false));
            Ok(())
        };
        if let Some(spec) = spec {
            for name in spec.as_bytes().split(|&b| b == b':').filter(|name| !name.is_empty()) {
                select(name)?;
            }
        } else {
            for item in config.all("notes.rewriteref") {
                select(item.ok_or_else(|| Error::invalid("missing notes.rewriteRef"))?)?;
            }
        }
        if patterns.is_empty() {
            return Ok(result);
        }
        let mode = std::env::var_os("GIT_NOTES_REWRITE_MODE");
        let mode = mode
            .as_deref()
            .map(OsStrExt::as_bytes)
            .or_else(|| config.get("notes.rewritemode"))
            .unwrap_or(b"concatenate");
        result.combine = match mode.to_ascii_lowercase().as_slice() {
            b"overwrite" => Combine::Overwrite,
            b"concatenate" => Combine::Concatenate,
            b"ignore" => Combine::Ignore,
            b"cat_sort_uniq" => Combine::Sorted,
            _ => return Err(Error::unsupported("notes rewrite mode")),
        };
        if config.get("i18n.commitencoding").is_some_and(|e| !e.eq_ignore_ascii_case(b"UTF-8")) {
            return Err(Error::unsupported("notes commit encoding"));
        }
        super::refs::log_policy(ctx)?;
        ranges::ref_pages(store, b"refs/notes/", |page| {
            for row in page.rows() {
                if !patterns.iter().any(|pattern| pattern.matches(row.name)) {
                    continue;
                }
                if row.symbolic.is_some() {
                    return Err(Error::unsupported("symbolic rewrite notes ref"));
                }
                tree::load(objects, Some(row.id))?;
                result.selected.push(row.name.to_vec());
            }
            Ok(())
        })?;
        Ok(result)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub(crate) fn publish<H: HashKind>(
        self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        objects: &ObjectStore<H>,
        mappings: &[u8],
        subject: &str,
    ) -> Result<()> {
        if self.rebase {
            self.copy(ctx, store, objects, mappings, subject, None)?;
        }
        Ok(())
    }

    pub(crate) fn amended<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        objects: &ObjectStore<H>,
        mapping: &[u8],
    ) {
        self.amended_as(ctx, store, objects, mapping, None);
    }

    pub(crate) fn amended_as<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        objects: &ObjectStore<H>,
        mapping: &[u8],
        author: Option<&[u8]>,
    ) {
        if self.amend
            && let Err(error) = self.copy(ctx, store, objects, mapping, "Notes added by 'git commit --amend'", author)
        {
            eprintln!("error: {error}");
        }
        let _ = ctx.hook(crate::effects::hooks::Hook::Rewrite(mapping));
    }

    fn copy<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        objects: &ObjectStore<H>,
        mappings: &[u8],
        subject: &str,
        author: Option<&[u8]>,
    ) -> Result<()> {
        for selected in &self.selected {
            // A fixup can already have copied a note during its amendment.
            // Read the current tree and use its parent as the CAS expectation.
            let name = RefName::new(selected)?;
            let Some(parent) = store.resolve(name)?.id else { continue };
            let mut notes = tree::load(objects, Some(parent))?;
            let mut dirty = false;
            for line in mappings.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
                let mut fields = line.split(u8::is_ascii_whitespace).filter(|part| !part.is_empty());
                let source = Id::<H>::parse(fields.next().unwrap_or_default())?;
                let target = Id::<H>::parse(fields.next().unwrap_or_default())?;
                let before = notes.get(&target).copied();
                let incoming = notes.get(&source).copied();
                if before.is_none() && incoming.is_none() {
                    continue;
                }
                dirty = true;
                match (before, incoming) {
                    (None, Some(id)) => {
                        notes.insert(target, id);
                    }
                    (Some(_), None) if matches!(self.combine, Combine::Overwrite) => {
                        notes.remove(&target);
                    }
                    (Some(old), Some(new)) if old != new => {
                        notes.insert(target, self.combine.apply(objects, old, new)?);
                    }
                    _ => (),
                }
            }
            if dirty {
                // A standalone amend exports its effective author to the notes writer.
                let fallback;
                let author = match author {
                    Some(author) => author,
                    None => {
                        fallback = ctx.repo.config.author()?;
                        &fallback
                    }
                };
                let committer = ctx.repo.config.committer()?;
                let tree = tree::write(objects, notes)?;
                super::publish(ctx, store, objects, (name, Some(parent)), tree, subject, (author, &committer))?;
            }
        }
        Ok(())
    }
}

impl Combine {
    fn apply<H: HashKind>(&self, objects: &ObjectStore<H>, old: Id<H>, new: Id<H>) -> Result<Id<H>> {
        let text = match self {
            Self::Ignore => return Ok(old),
            Self::Overwrite => return Ok(new),
            Self::Concatenate => {
                let mut previous = blob(objects, old)?;
                let next = blob(objects, new)?;
                if next.is_empty() {
                    return Ok(old);
                }
                if previous.is_empty() {
                    return Ok(new);
                }
                if previous.last() == Some(&b'\n') {
                    previous.pop();
                }
                previous.extend_from_slice(b"\n\n");
                previous.extend_from_slice(&next);
                previous
            }
            Self::Sorted => {
                let data = [blob(objects, old)?, blob(objects, new)?];
                let mut lines: Vec<_> =
                    data.iter().flat_map(|v| v.split(|&b| b == b'\n')).filter(|s| !s.is_empty()).collect();
                lines.sort_unstable();
                lines.dedup();
                let mut combined = Vec::new();
                for line in lines {
                    combined.extend_from_slice(line);
                    combined.push(b'\n');
                }
                combined
            }
        };
        objects.write(ObjectKind::Blob, &text)
    }
}
