use crate::{Context, ranges, revision};
use fori_core::{HashKind, Id, Result};
use fori_odb::ObjectStore;
use fori_refs::RefName;
use std::os::unix::ffi::OsStrExt;

const STANDARD: &[u8] = b"refs/notes/commits";

#[derive(Default)]
pub(crate) struct Selection {
    pub enabled: Option<bool>,
    pub defaults: bool,
    pub extra: Vec<Vec<u8>>,
}

impl Selection {
    pub(crate) fn add(&mut self, arg: &[u8]) {
        let full = if arg.starts_with(b"refs/notes/") {
            arg.to_vec()
        } else if arg.starts_with(b"notes/") {
            [b"refs/".as_slice(), arg].concat()
        } else {
            [b"refs/notes/".as_slice(), arg].concat()
        };
        self.extra.push(full);
        self.enabled = Some(true);
    }

    pub(crate) fn resolve<H: HashKind>(&self, ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<Vec<Source<H>>> {
        if self.enabled != Some(true) {
            return Ok(Vec::new());
        }
        self.resolve_with(ctx, store, &*revision::display_refs::<H>(&ctx.repo.layout)?)
    }

    pub(super) fn resolve_with<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        refs: &dyn fori_refs::RefStore<H>,
    ) -> Result<Vec<Source<H>>> {
        let mut result = Vec::new();
        if self.enabled != Some(true) {
            return Ok(result);
        }
        let mut data = Vec::new();
        let mut add = |name: &[u8], id| -> Result<()> {
            if result.iter().any(|source: &Source<H>| source.name == name) {
                return Ok(());
            }
            let tree = revision::tree(store, id, &mut data)?;
            result.push(Source { tree, name: name.to_vec(), combined: Vec::new() });
            Ok(())
        };
        let mut select = |name: &[u8]| -> Result<()> {
            if name.iter().any(|b| b"*?[".contains(b)) {
                let pattern = fori_repo::Pattern::new(name, false, false);
                ranges::ref_pages(refs, b"refs/", |page| {
                    for row in page.rows().filter(|r| pattern.matches(r.name)) {
                        add(row.name, row.id)?;
                    }
                    Ok(())
                })?;
            } else if !name.is_empty()
                && let Some(id) = refs.resolve(RefName::new(name)?)?.id
            {
                add(name, id)?;
            }
            Ok(())
        };
        if self.defaults || self.extra.is_empty() {
            let env = std::env::var_os("GIT_NOTES_REF");
            select(
                env.as_deref()
                    .map(OsStrExt::as_bytes)
                    .or_else(|| ctx.repo.config.get("core.notesref"))
                    .unwrap_or(STANDARD),
            )?;
            if let Some(display) = std::env::var_os("GIT_NOTES_DISPLAY_REF") {
                for name in display.as_bytes().split(|&c| c == b':') {
                    select(name)?;
                }
            } else {
                for name in ctx.repo.config.all("notes.displayref") {
                    select(name.ok_or_else(|| fori_core::Error::invalid("missing value for 'notes.displayref'"))?)?;
                }
            }
        }
        for name in &self.extra {
            select(name)?;
        }
        Ok(result)
    }
}

pub(crate) struct Source<H: HashKind> {
    tree: Id<H>,
    name: Vec<u8>,
    combined: Vec<Vec<u8>>,
}
impl<H: HashKind> Source<H> {
    // Git creates a blob for each intermediate fanout concatenation, even
    // on display. Defer these rare writes until all rendering has succeeded.
    pub(crate) fn publish(self, store: &ObjectStore<H>) -> Result<()> {
        for bytes in self.combined {
            store.write(fori_core::ObjectKind::Blob, &bytes)?;
        }
        Ok(())
    }

    pub(crate) fn range_section(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        buf: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if !crate::show::note(store, self.tree, id, buf, &mut self.combined)? {
            return Ok(());
        }
        if !self.combined.is_empty() {
            return Err(fori_core::Error::unsupported("range-diff with duplicate fanout notes"));
        }
        out.extend_from_slice(b"\n\n ## Notes");
        if self.name != STANDARD {
            out.extend_from_slice(b" (");
            out.extend_from_slice(self.name.strip_prefix(b"refs/notes/").unwrap_or(&self.name));
            out.push(b')');
        }
        out.extend_from_slice(b" ##\n");
        for line in buf.split_inclusive(|&b| b == b'\n') {
            let text = line.trim_ascii_end();
            if !text.is_empty() {
                out.extend_from_slice(b"    ");
                out.extend_from_slice(text);
            }
            out.push(b'\n');
        }
        Ok(())
    }

    pub(crate) fn append(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        custom: bool,
        buf: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if !crate::show::note(store, self.tree, id, buf, &mut self.combined)? {
            return Ok(());
        }
        if custom {
            out.extend_from_slice(buf);
            if !buf.is_empty() && !buf.ends_with(b"\n") {
                out.push(b'\n');
            }
        } else {
            out.extend_from_slice(b"\nNotes");
            if self.name != STANDARD {
                out.extend_from_slice(b" (");
                out.extend_from_slice(self.name.strip_prefix(b"refs/notes/").unwrap_or(&self.name));
                out.push(b')');
            }
            out.extend_from_slice(b":\n");
            if !buf.is_empty() {
                crate::pretty::indent(buf, 0, out);
            }
        }
        Ok(())
    }
}
