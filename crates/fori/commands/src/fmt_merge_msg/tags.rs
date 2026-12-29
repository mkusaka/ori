use crate::{Context, config::editor, signature};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Tag;
use fori_odb::ObjectStore;

fn comment(out: &mut Vec<u8>, prefix: &[u8], text: &[u8]) {
    for line in text.split_inclusive(|&b| b == b'\n') {
        out.extend_from_slice(prefix);
        if !line.starts_with(b"\n") {
            out.push(b' ');
        }
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
}

pub(super) fn append<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    origins: &[(Id<H>, Id<H>, Vec<u8>)],
    out: &mut Vec<u8>,
) -> Result<()> {
    let tags = origins.iter().filter(|(commit, original, _)| commit != original);
    let count = tags.clone().count();
    if count == 0 {
        return Ok(());
    }
    let prefix = editor::comment(ctx)?;
    let mut raw = Vec::new();
    let mut body = Vec::new();
    for (_, original, name) in tags {
        store.read(original, &mut raw)?;
        let tag = Tag::<H>::parse(&raw)?;
        let offset =
            tag.signatures().find(|(_, range)| range.end == raw.len()).map_or(raw.len(), |(_, range)| range.start);
        let (payload, armor) = raw.split_at_checked(offset).ok_or_else(|| Error::corrupt("tag signature range"))?;
        if count > 1 {
            body.push(b'\n');
            comment(&mut body, prefix, name);
        }
        if let Some(start) = payload.windows(2).position(|s| s == b"\n\n") {
            let (_, tail) = payload.split_at(start);
            body.extend_from_slice(tail.strip_prefix(b"\n\n").unwrap_or_default());
            if !body.is_empty() && !body.ends_with(b"\n") {
                body.push(b'\n');
            }
        }
        if !armor.is_empty() {
            let mut diagnostic = Vec::new();
            if !signature::verify_to(ctx, payload, armor, tag.time, &mut diagnostic)? && diagnostic.is_empty() {
                diagnostic.extend_from_slice(b"gpg verification failed.\n");
            }
            body.push(b'\n');
            comment(&mut body, prefix, armor);
            comment(&mut body, prefix, &diagnostic);
        }
    }
    if !body.is_empty() {
        out.push(b'\n');
        out.extend_from_slice(&body);
    }
    Ok(())
}
