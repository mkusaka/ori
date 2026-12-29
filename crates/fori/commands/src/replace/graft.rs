use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Peel, peel};

pub(super) fn prepare<H: HashKind>(ctx: &Context<'_>, source: &[u8], parents: &[&[u8]]) -> Result<(Id<H>, Vec<u8>)> {
    let store = ctx.objects::<H>()?;
    let mut scratch = Vec::new();
    let mut resolve = |arg: &[u8]| {
        let id = revision::resolve::<H>(ctx, arg)?.id;
        peel(&store, id, Peel::To(ObjectKind::Commit), &mut scratch).map(|(id, _)| id)
    };
    let old = resolve(source)?;
    let mut raw = Vec::new();
    store.read(&old, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    if commit.headers().any(|h| h.value(b"mergetag").is_some()) {
        return Err(Error::unsupported("graft with mergetag"));
    }
    let mut headers = commit.headers();
    let tree = headers.next().ok_or_else(|| Error::corrupt("missing commit tree"))?;
    let mut body = tree.bytes.to_vec();
    for parent in parents {
        body.extend_from_slice(b"parent ");
        body.extend_from_slice(resolve(parent)?.hex().as_str().as_bytes());
        body.push(b'\n');
    }
    // Preserve unusual headers, encodings, and even a missing final newline.
    let mut signed = false;
    let mut end = tree.range.end;
    for header in headers {
        end = header.range.end;
        if header.value(b"gpgsig").is_some() || header.value(b"gpgsig-sha256").is_some() {
            signed = true;
        } else if header.value(b"parent").is_none() {
            body.extend_from_slice(header.bytes);
        }
    }
    body.extend_from_slice(raw.get(end..).ok_or_else(|| Error::corrupt("bad commit header range"))?);
    if signed {
        eprintln!("warning: the original commit '{}' has a gpg signature", String::from_utf8_lossy(source));
        eprintln!("warning: the signature will be removed in the replacement commit!");
    }
    Ok((old, body))
}
