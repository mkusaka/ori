pub(super) use super::varint::encode as varint;
use super::{Entry, decode::bad};
use fori_core::{FileDigest, HashKind, Result};

pub(super) fn finish<H: HashKind>(out: &mut Vec<u8>, start: usize, skip_hash: bool) -> Result<()> {
    if skip_hash {
        out.extend_from_slice(H::Bytes::default().as_ref());
    } else {
        let mut digest = H::File::default();
        digest.update(out.get(start..).ok_or_else(bad)?);
        out.extend_from_slice(digest.finish().as_bytes());
    }
    Ok(())
}
pub(super) fn entry<H: HashKind>(out: &mut Vec<u8>, e: Entry<'_, H>, compressed: bool, previous: &[u8]) -> Result<()> {
    entry_at(out, e, compressed, previous, false)
}
pub(super) fn entry_at<H: HashKind>(
    out: &mut Vec<u8>,
    e: Entry<'_, H>,
    compressed: bool,
    previous: &[u8],
    restart: bool,
) -> Result<()> {
    let start = out.len();
    super::stat_words::write(out, e.stat, e.mode);
    let (flags, extra) = e.flags.encode(e.stage, e.path.len());
    super::fixed::write(out, e.id.as_bytes(), flags, extra);
    if compressed {
        super::compress::write(out, previous, e.path, restart).ok_or_else(bad)?;
    } else {
        super::plain::write(out, start, e.path);
    }
    Ok(())
}
