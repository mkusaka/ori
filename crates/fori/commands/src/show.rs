use crate::{for_each_ref::object::date_value, output_error};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::Tag;
use fori_odb::ObjectStore;

/// A short show usually reads the tip, its parent and both root trees
/// from one pack. Keep that pack open across the tree walk callbacks.
pub(crate) struct Trees<'a, H: HashKind> {
    pub(crate) store: &'a ObjectStore<H>,
    reader: std::cell::RefCell<fori_odb::Reader<'a, H>>,
    pub(crate) single: bool,
    pub(crate) display_only: bool,
}

impl<'a, H: HashKind> Trees<'a, H> {
    pub(crate) fn new(store: &'a ObjectStore<H>) -> Self {
        Self { store, reader: std::cell::RefCell::new(store.reader()), single: false, display_only: false }
    }

    /// The single-show tree walk is finished. Transfer its open packs,
    /// read window and inflater to the blob batch rather than opening a
    /// second reader for a patch that is often just one file.
    pub(crate) fn take_reader(&self) -> Result<fori_odb::Reader<'a, H>> {
        let mut reader = self.reader.try_borrow_mut().map_err(|_| Error::invalid("recursive tree read"))?;
        Ok(std::mem::replace(&mut *reader, self.store.reader()))
    }

    pub(crate) fn read(&self, id: &Id<H>, out: &mut Vec<u8>) -> Result<ObjectKind> {
        let mut reader = self.reader.try_borrow_mut().map_err(|_| Error::invalid("recursive tree read"))?;
        if !self.display_only {
            return reader.read(id, out);
        }
        reader.read_display(id, out)
    }

    pub(crate) fn parent_tree(&self, id: Id<H>) -> Result<Id<H>> {
        let mut bytes = Vec::new();
        match self.read(&id, &mut bytes)? {
            ObjectKind::Tree => Ok(id),
            ObjectKind::Commit => Ok(fori_history::Commit::<H>::parse(&bytes)?.tree),
            _ => Err(Error::invalid("expected a tree or commit")),
        }
    }
}

impl<H: HashKind> fori_diff::ReadTrees<H> for Trees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.read(&id, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }
}

pub(crate) fn object<H: HashKind>(
    mut write: impl FnMut(bool, &[u8]) -> std::io::Result<()>,
    store: &Trees<'_, H>,
    mut id: Id<H>,
    arg: &[u8],
    fmt: &crate::pretty::Format,
    replacements: Option<&fori_history::Overrides<H>>,
    first: &mut bool,
) -> Result<Option<(Id<H>, Vec<u8>)>> {
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut heading = |out: &mut Vec<u8>, kind: &[u8], name: &[u8]| {
        out.clear();
        if !std::mem::take(first) {
            out.push(b'\n');
        }
        out.extend_from_slice(fmt.colour.slot("commit", b"\x1b[33m"));
        out.extend_from_slice(kind);
        out.extend_from_slice(name);
        out.extend_from_slice(fmt.colour.reset());
        out.push(b'\n');
    };
    for _ in 0..128 {
        let source = if let Some(map) = replacements { map.resolve(id)? } else { id };
        match store.read(&source, &mut buf)? {
            ObjectKind::Commit => return Ok(Some((id, buf))),
            ObjectKind::Blob => {
                // Git sends raw blob contents to stdout even with --output.
                write(true, &buf).map_err(output_error)?;
                return Ok(None);
            }
            ObjectKind::Tree => {
                heading(&mut out, b"tree ", arg);
                out.push(b'\n');
                for row in TreeIter::<H>::new(&buf) {
                    let entry = row?;
                    out.extend_from_slice(entry.name);
                    if entry.item.mode == 0o040000 {
                        out.push(b'/');
                    }
                    out.push(b'\n');
                }
                write(false, &out).map_err(output_error)?;
                return Ok(None);
            }
            ObjectKind::Tag => {
                let tag = Tag::<H>::parse(&buf)?;
                heading(&mut out, b"tag ", tag.name);
                let style = fmt.style.as_slice();
                if style != b"oneline"
                    && let Some(tagger) = buf
                        .split(|&b| b == b'\n')
                        .take_while(|s| !s.is_empty())
                        .find_map(|s| s.strip_prefix(b"tagger "))
                    && let Some(end) = tagger.iter().position(|&b| b == b'>')
                {
                    let (name, time) = tagger.split_at(end.saturating_add(1));
                    let fuller = style == b"fuller";
                    let mail = matches!(style, b"email" | b"mboxrd");
                    out.extend_from_slice(if mail {
                        b"From: "
                    } else if fuller {
                        b"Tagger:     "
                    } else {
                        b"Tagger: "
                    });
                    out.extend_from_slice(name);
                    if mail {
                        out.extend_from_slice(b"\nDate: ");
                        date_value(time.trim_ascii(), b"rfc", &mut out)?;
                    } else if matches!(style, b"" | b"medium" | b"fuller") {
                        out.extend_from_slice(if fuller { b"\nTaggerDate: " } else { b"\nDate:   " });
                        date_value(time.trim_ascii(), &fmt.date, &mut out)?;
                    }
                    out.push(b'\n');
                }
                out.push(b'\n');
                out.extend_from_slice(tag.message());
                write(false, &out).map_err(output_error)?;
                id = tag.target;
            }
        }
    }
    Err(Error::corrupt("tag chain too deep"))
}

pub(crate) fn note<H: HashKind>(
    store: &ObjectStore<H>,
    root: Id<H>,
    id: Id<H>,
    out: &mut Vec<u8>,
    mut combined: impl FnMut(Id<H>, &[u8]),
) -> Result<bool> {
    // A single target can be present at several fanout levels. In tree
    // order the directory precedes the flat name, so visit deepest first.
    let mut flat = None;
    let mut parents = Vec::new();
    let mut tree = root;
    let hex = id.hex();
    let mut key = hex.as_bytes();
    loop {
        if store.read(&tree, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("notes tree"));
        }
        let mut next = None;
        for row in TreeIter::<H>::new(out) {
            let e = row?;
            if e.name == key {
                flat = Some(e.item.id);
                break;
            }
            if e.name.len() == 2
                && e.item.mode == 0o040000
                && let Some(suffix) = key.strip_prefix(e.name)
            {
                next = Some((e.item.id, suffix));
            }
        }
        let Some(pair) = next else { break };
        if let Some(blob) = flat.take() {
            parents.push(blob);
        }
        (tree, key) = pair;
    }
    let Some(blob) = flat.or_else(|| parents.pop()) else {
        out.clear();
        return Ok(false);
    };
    if store.read(&blob, out)? != ObjectKind::Blob {
        return Err(Error::corrupt("note blob"));
    }
    let mut suffix = Vec::new();
    let mut current = blob;
    for blob in parents.into_iter().rev() {
        if current == blob {
            continue;
        }
        if store.read(&blob, &mut suffix)? != ObjectKind::Blob {
            return Err(Error::corrupt("note blob"));
        }
        if suffix.is_empty() {
            continue;
        }
        if out.is_empty() {
            std::mem::swap(out, &mut suffix);
            current = blob;
            continue;
        }
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.push(b'\n');
        out.extend_from_slice(&suffix);
        current = fori_core::hash_object(ObjectKind::Blob, out)?;
        combined(current, out);
    }
    Ok(true)
}
