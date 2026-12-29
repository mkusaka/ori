use crate::{Context, for_each_ref::object::date_value, output_error};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::TreeIter;
use fori_history::Tag;
use fori_odb::ObjectStore;

pub(crate) fn object<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    mut id: Id<H>,
    arg: &[u8],
    date: &[u8],
    replacements: Option<&fori_history::Overrides<H>>,
) -> Result<Option<(Id<H>, Vec<u8>)>> {
    let mut buf = Vec::new();
    let mut out = Vec::new();
    for _ in 0..128 {
        let source = if let Some(map) = replacements { map.resolve(id)? } else { id };
        match store.read(&source, &mut buf)? {
            ObjectKind::Commit => return Ok(Some((id, buf))),
            ObjectKind::Blob => {
                ctx.out.write_all(&buf).map_err(output_error)?;
                return Ok(None);
            }
            ObjectKind::Tree => {
                out.clear();
                out.extend_from_slice(b"tree ");
                out.extend_from_slice(arg);
                out.extend_from_slice(b"\n\n");
                for row in TreeIter::<H>::new(&buf) {
                    let entry = row?;
                    out.extend_from_slice(entry.name);
                    if entry.item.mode == 0o040000 {
                        out.push(b'/');
                    }
                    out.push(b'\n');
                }
                ctx.out.write_all(&out).map_err(output_error)?;
                return Ok(None);
            }
            ObjectKind::Tag => {
                let tag = Tag::<H>::parse(&buf)?;
                out.clear();
                out.extend_from_slice(b"tag ");
                out.extend_from_slice(tag.name);
                out.push(b'\n');
                if let Some(tagger) =
                    buf.split(|&b| b == b'\n').take_while(|s| !s.is_empty()).find_map(|s| s.strip_prefix(b"tagger "))
                    && let Some(end) = tagger.iter().position(|&b| b == b'>')
                {
                    let (name, time) = tagger.split_at(end.saturating_add(1));
                    out.extend_from_slice(b"Tagger: ");
                    out.extend_from_slice(name);
                    out.extend_from_slice(b"\nDate:   ");
                    date_value(time.trim_ascii(), date, &mut out)?;
                    out.push(b'\n');
                }
                out.push(b'\n');
                out.extend_from_slice(tag.message());
                out.push(b'\n');
                ctx.out.write_all(&out).map_err(output_error)?;
                id = tag.target;
            }
        }
    }
    Err(Error::corrupt("tag chain too deep"))
}

pub(crate) fn note<H: HashKind>(store: &ObjectStore<H>, root: Id<H>, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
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
                let blob = e.item.id;
                if store.read(&blob, out)? != ObjectKind::Blob {
                    return Err(Error::corrupt("note blob"));
                }
                return Ok(());
            }
            if e.name.len() == 2
                && e.item.mode == 0o040000
                && let Some(suffix) = key.strip_prefix(e.name)
            {
                next = Some((e.item.id, suffix));
            }
        }
        if let Some(pair) = next {
            (tree, key) = pair;
        } else {
            out.clear();
            return Ok(());
        }
    }
}
