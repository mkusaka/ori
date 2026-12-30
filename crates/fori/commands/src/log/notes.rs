use crate::{Context, ranges, revision};
use fori_core::{HashKind, Id, Result};
use fori_odb::ObjectStore;
use std::{collections::HashSet, io::Write, os::unix::ffi::OsStrExt};

const STANDARD: &[u8] = b"refs/notes/commits";

// Explicit display and inclusion of default refs are independent (revision.c).
#[derive(Default)]
pub(super) struct Options {
    selection: Selection,
    standard: Option<bool>,
    by_default: bool,
}

impl Options {
    pub(super) fn parse(&mut self, arg: &[u8]) -> bool {
        let notes = &mut self.selection;
        match arg {
            b"--notes" | b"--show-notes" => {
                notes.enabled = Some(true);
                self.standard = Some(true);
            }
            b"--show-notes-by-default" => self.by_default = true,
            b"--standard-notes" => {
                notes.enabled.get_or_insert(false);
                self.standard = Some(true);
            }
            b"--no-standard-notes" => self.standard = Some(false),
            b"--no-notes" => {
                self.standard = None;
                notes.enabled = Some(false);
                notes.extra.clear();
            }
            _ if let Some(name) = arg.strip_prefix(b"--show-notes=") => {
                self.standard.get_or_insert(true);
                notes.add(name);
            }
            _ if let Some(name) = arg.strip_prefix(b"--notes=") => notes.add(name),
            _ => return false,
        }
        true
    }

    pub(super) fn finish(mut self, fmt: &mut crate::pretty::Format) -> Selection {
        let mut notes = self.selection;
        if self.by_default && notes.enabled.is_none() {
            self.standard = Some(true);
            notes.enabled = Some(true);
        }
        fmt.notes_disabled = notes.enabled == Some(false);
        notes.defaults = self.standard == Some(true);
        if self.standard == Some(false) && notes.extra.is_empty() {
            notes.enabled = Some(false);
        }
        notes.enabled.get_or_insert_with(|| fmt.style.is_empty() || fmt.requests(|s| s.starts_with(b"N")));
        notes
    }
}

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
        let mut seen = HashSet::new();
        let mut add = |name: &[u8], id| -> Result<()> {
            if !seen.insert(name.to_vec()) {
                return Ok(());
            }
            let tree = revision::tree(store, id, &mut data)?;
            result.push(Source { tree, name: name.to_vec(), combined: Vec::new(), queued: HashSet::new() });
            Ok(())
        };
        let mut select = |name: &[u8], warn: bool| -> Result<()> {
            if name.iter().any(|b| b"*?[".contains(b)) {
                let pattern = ranges::groups::pattern(b"refs/", name);
                ranges::ref_pages(refs, b"refs/", |page| {
                    for row in page.rows().filter(|r| pattern.matches(r.name)) {
                        add(row.name, row.id)?;
                    }
                    Ok(())
                })?;
            } else {
                let id = if name.is_empty() || name == b"refs/notes/" {
                    None
                } else if name.starts_with(b"refs/")
                    && let Some(reference) = revision::ref_candidate(name)
                {
                    refs.resolve(reference)?.id
                } else if name.contains(&b':') {
                    return Err(fori_core::Error::unsupported("object path as notes ref"));
                } else {
                    match revision::resolve_in(ctx, name, store) {
                        Ok(rev) => Some(rev.id),
                        Err(e) if revision::is_missing(&e) => None,
                        Err(e) => return Err(e),
                    }
                };
                if let Some(id) = id {
                    add(name, id)?;
                } else if warn {
                    std::io::stderr()
                        .lock()
                        .write_all(&[b"warning: notes ref ", name, b" is invalid\n"].concat())
                        .map_err(crate::output_error)?;
                }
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
                false,
            )?;
            if let Some(display) = std::env::var_os("GIT_NOTES_DISPLAY_REF") {
                for name in display.as_bytes().split(|&c| c == b':').filter(|s| !s.is_empty()) {
                    select(name, true)?;
                }
            } else {
                for (index, (source, key, value)) in ctx.repo.config.entries().enumerate() {
                    if key == b"notes.displayref" {
                        select(crate::refs::required(ctx, index, source, key, value)?, true)?;
                    }
                }
            }
        }
        for name in &self.extra {
            select(name, true)?;
        }
        Ok(result)
    }
}

#[derive(Default)]
pub(super) struct Buffer {
    scratch: Vec<u8>,
    text: Vec<u8>,
}

impl Buffer {
    // Search the raw note lines appended directly to the message (revision.c:commit_match).
    pub(super) fn render<'a, H: HashKind>(
        &'a mut self,
        store: &ObjectStore<H>,
        sources: &mut [Source<H>],
        id: Id<H>,
        encoding: &super::Encoding,
        custom: bool,
        prefix: &'a [u8],
    ) -> Result<&'a [u8]> {
        if sources.is_empty() {
            return Ok(prefix);
        }
        self.text.clear();
        self.text.extend_from_slice(prefix);
        for source in sources {
            source.append_encoded(store, id, custom, &mut self.scratch, &mut self.text, Some(encoding))?;
        }
        Ok(&self.text)
    }
}

#[test]
fn repeated_fanout_queues_one_blob() -> Result<()> {
    use fori_core::{ObjectKind, Sha1};
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let store = ObjectStore::<Sha1>::open(root.path(), &Default::default())?;
    let first = store.write(ObjectKind::Blob, b"first\n")?;
    let last = store.write(ObjectKind::Blob, b"last\n")?;
    let hex = first.hex();
    let (prefix, tail) = hex.as_bytes().split_at(2);
    let subtree = store.write(ObjectKind::Tree, &[b"100644 ", tail, b"\0", first.as_bytes()].concat())?;
    let tree = store.write(
        ObjectKind::Tree,
        &[b"40000 ", prefix, b"\0", subtree.as_bytes(), b"100644 ", hex.as_bytes(), b"\0", last.as_bytes()].concat(),
    )?;
    let mut source = Source { tree, name: STANDARD.to_vec(), combined: Vec::new(), queued: HashSet::new() };
    let mut buf = Vec::new();
    for _ in 0..3 {
        assert!(source.read(&store, first, &mut buf)?);
        assert_eq!(buf, b"first\n\nlast\n");
    }
    assert_eq!(source.combined, [buf]);
    Ok(())
}

pub(crate) struct Source<H: HashKind> {
    tree: Id<H>,
    name: Vec<u8>,
    combined: Vec<Vec<u8>>,
    queued: HashSet<Id<H>>,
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

    fn read(&mut self, store: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<bool> {
        crate::show::note(store, self.tree, id, buf, |oid, bytes| {
            // Filtering and repeated reflog entries can request the same fanout many times.
            if self.queued.insert(oid) {
                self.combined.push(bytes.to_vec());
            }
        })
    }

    pub(crate) fn range_section(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        buf: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if !self.read(store, id, buf)? {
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
        self.append_encoded(store, id, custom, buf, out, None)
    }

    fn append_encoded(
        &mut self,
        store: &ObjectStore<H>,
        id: Id<H>,
        custom: bool,
        buf: &mut Vec<u8>,
        out: &mut Vec<u8>,
        encoding: Option<&super::Encoding>,
    ) -> Result<()> {
        if !self.read(store, id, buf)? {
            return Ok(());
        }
        if !custom {
            out.extend_from_slice(b"\nNotes");
            if self.name != STANDARD {
                out.extend_from_slice(b" (");
                let name = self.name.strip_prefix(b"refs/").unwrap_or(&self.name);
                out.extend_from_slice(name.strip_prefix(b"notes/").unwrap_or(name));
                out.push(b')');
            }
            out.extend_from_slice(b":\n");
        }
        // notes.c:format_note removes one terminal LF, not trailing spaces or tabs.
        let converted = encoding.and_then(|enc| enc.note(buf));
        let text = converted.as_deref().unwrap_or(buf);
        let text = text.strip_suffix(b"\n").unwrap_or(text);
        for line in text.split_inclusive(|&b| b == b'\n' || b == 0) {
            if !custom {
                out.extend_from_slice(b"    ");
            }
            out.extend_from_slice(line.strip_suffix(b"\n").or_else(|| line.strip_suffix(b"\0")).unwrap_or(line));
            out.push(b'\n');
        }
        Ok(())
    }
}
