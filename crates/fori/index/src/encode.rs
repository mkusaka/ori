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
pub(super) fn varint(out: &mut Vec<u8>, n: usize, continuation: u8) {
    if n >= 128 {
        varint(out, (n >> 7) - 1, 128);
    }
    out.push((n as u8 & 127) | continuation);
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
    let s = e.stat;
    for n in [s.ctime.sec, s.ctime.nsec, s.mtime.sec, s.mtime.nsec, s.dev, s.ino, e.mode, s.uid, s.gid, s.size] {
        out.extend_from_slice(&n.to_be_bytes());
    }
    out.extend_from_slice(e.id.as_bytes());
    let extra = (u16::from(e.flags.skip_worktree) << 14) | (u16::from(e.flags.intent_to_add) << 13);
    let flags = (u16::from(e.flags.assume_valid) << 15)
        | (u16::from(extra != 0) << 14)
        | (u16::from(e.stage) << 12)
        | (e.path.len().min(4095) as u16);
    out.extend_from_slice(&flags.to_be_bytes());
    if extra != 0 {
        out.extend_from_slice(&extra.to_be_bytes());
    }
    if compressed {
        let n = if restart { 0 } else { previous.iter().zip(e.path).take_while(|(a, b)| a == b).count() };
        varint(out, previous.len() - n, 0);
        out.extend_from_slice(e.path.get(n..).ok_or_else(bad)?);
        out.push(0);
    } else {
        out.extend_from_slice(e.path);
        let pad = 8 - ((out.len() - start) % 8);
        out.extend(std::iter::repeat_n(0, pad));
    }
    Ok(())
}
