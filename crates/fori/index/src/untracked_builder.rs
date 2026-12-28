use crate::{StatData, UntrackedDir, UntrackedHeader, bitmap, decode::bad, encode::varint};
use fori_core::{HashKind, Result};
use std::marker::PhantomData;

fn stat(out: &mut Vec<u8>, s: StatData) {
    for n in [s.ctime.sec, s.ctime.nsec, s.mtime.sec, s.mtime.nsec, s.dev, s.ino, s.uid, s.gid, s.size] {
        out.extend_from_slice(&n.to_be_bytes());
    }
}
fn mark(bits: &mut Vec<u64>, n: usize) -> Result<()> {
    bits.resize(n / 64 + 1, 0);
    *bits.last_mut().ok_or_else(bad)? |= 1u64 << (n % 64);
    Ok(())
}
/// Serialize directories in preorder. Each push consumes its input bytes
/// immediately, so even a scanner with just one reusable scratch page can write.
pub struct UntrackedBuilder<H: HashKind> {
    out: Vec<u8>,
    dirs: Vec<u8>,
    stats: Vec<u8>,
    ids: Vec<u8>,
    valid: Vec<u64>,
    check: Vec<u64>,
    hashes: Vec<u64>,
    count: usize,
    pending: usize,
    hash: PhantomData<H>,
}
impl<H: HashKind> UntrackedBuilder<H> {
    pub fn new(h: UntrackedHeader<'_, H>) -> Result<Self> {
        if h.exclude_per_dir.contains(&0) {
            return Err(bad());
        }
        let mut out = Vec::new();
        varint(&mut out, h.ident.len(), 0);
        out.extend_from_slice(h.ident);
        stat(&mut out, h.info_exclude.0);
        stat(&mut out, h.excludes_file.0);
        out.extend_from_slice(&h.dir_flags.to_be_bytes());
        out.extend_from_slice(h.info_exclude.1.as_bytes());
        out.extend_from_slice(h.excludes_file.1.as_bytes());
        out.extend_from_slice(h.exclude_per_dir);
        out.push(0);
        Ok(Self {
            out,
            dirs: Vec::new(),
            stats: Vec::new(),
            ids: Vec::new(),
            valid: Vec::new(),
            check: Vec::new(),
            hashes: Vec::new(),
            count: 0,
            pending: 1,
            hash: PhantomData,
        })
    }
    pub fn push(&mut self, d: UntrackedDir<'_, H>) -> Result<()> {
        if d.name.is_empty() != (self.count == 0)
            || matches!(d.name, b"." | b"..")
            || memchr::memchr2(0, b'/', d.name).is_some()
            || self.count >= u32::MAX as usize
        {
            return Err(bad());
        }
        let pending = self.pending.checked_sub(1).and_then(|n| n.checked_add(d.children)).ok_or_else(bad)?;
        let names = if d.stat.is_some() { d.untracked } else { b"" };
        if !names.is_empty()
            && (!names.ends_with(&[0]) || names.starts_with(&[0]) || memchr::memmem::find(names, b"\0\0").is_some())
        {
            return Err(bad());
        }
        varint(&mut self.dirs, memchr::memchr_iter(0, names).count(), 0);
        varint(&mut self.dirs, d.children, 0);
        self.dirs.extend_from_slice(d.name);
        self.dirs.push(0);
        self.dirs.extend_from_slice(names);
        if let Some(s) = d.stat {
            mark(&mut self.valid, self.count)?;
            if d.check_only {
                mark(&mut self.check, self.count)?;
            }
            stat(&mut self.stats, s);
        }
        if let Some(id) = d.ignore.filter(|id| !id.is_null()) {
            mark(&mut self.hashes, self.count)?;
            self.ids.extend_from_slice(id.as_bytes());
        }
        self.pending = pending;
        self.count += 1;
        Ok(())
    }
    /// The payload does not include the UNTR tag or its length.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        varint(&mut self.out, self.count, 0);
        if self.count != 0 {
            if self.pending != 0 {
                return Err(bad());
            }
            self.out.extend_from_slice(&self.dirs);
            for words in [&self.valid, &self.check, &self.hashes] {
                bitmap::write(&mut self.out, words)?;
            }
            self.out.extend_from_slice(&self.stats);
            self.out.extend_from_slice(&self.ids);
            self.out.push(0);
        }
        Ok(self.out)
    }
}
