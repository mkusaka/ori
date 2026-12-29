//! Immutable sorted runs for old marks. The most recent definition wins;
//! sparse mark numbers never become offsets into the temporary file.
use fori_core::{Error, FileMode, HashKind, Id, Result, TempFile};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

fn failure(e: io::Error) -> Error {
    Error::io("spill fast-import marks", "marks", e)
}
fn invalid() -> Error {
    Error::corrupt("invalid temporary mark record")
}

pub(super) struct Run {
    data: TempFile,
    count: u64,
    level: u32,
    first: u64,
    last: u64,
}

struct Builder<'a> {
    run: &'a mut Run,
    out: BufWriter<&'a std::fs::File>,
}
impl Builder<'_> {
    fn push<H: HashKind>(&mut self, key: u64, id: Id<H>) -> Result<()> {
        if self.run.last >= key {
            return Err(invalid());
        }
        self.run.first = self.run.first.min(key);
        self.run.last = key;
        self.run.count = self.run.count.checked_add(1).ok_or_else(invalid)?;
        self.out.write_all(&key.to_be_bytes()).map_err(failure)?;
        self.out.write_all(id.as_bytes()).map_err(failure)
    }
}

fn decode<H: HashKind>(bytes: &[u8]) -> Result<(u64, Id<H>)> {
    let (key, id) = bytes.split_at_checked(8).ok_or_else(invalid)?;
    Ok((u64::from_be_bytes(key.try_into().map_err(|_| invalid())?), Id::from_bytes(id).ok_or_else(invalid)?))
}
fn row<H: HashKind>(buf: &mut [u8; 40]) -> Result<&mut [u8]> {
    buf.get_mut(..8 + H::LEN).ok_or_else(invalid)
}
impl Run {
    fn build(dir: &Path, level: u32, write: impl FnOnce(&mut Builder<'_>) -> Result<()>) -> Result<Self> {
        let mut run = Self { data: TempFile::new(dir, FileMode::Private)?, count: 0, level, first: u64::MAX, last: 0 };
        let fd = run.data.file().try_clone().map_err(failure)?;
        let mut writer = Builder { run: &mut run, out: BufWriter::with_capacity(65536, &fd) };
        write(&mut writer)?;
        writer.out.flush().map_err(failure)?;
        drop(writer);
        Ok(run)
    }
    pub(super) fn write<H: HashKind>(dir: &Path, rows: impl Iterator<Item = (u64, Id<H>)>) -> Result<Self> {
        Self::build(dir, 0, |out| {
            for (n, id) in rows {
                out.push(n, id)?;
            }
            Ok(())
        })
    }
    pub(super) fn find<H: HashKind>(&self, n: u64) -> Result<Option<Id<H>>> {
        if n < self.first || n > self.last {
            return Ok(None);
        }
        let dense = self.last - self.first == self.count.saturating_sub(1);
        let (mut lo, mut hi) = if dense { (n - self.first, n - self.first + 1) } else { (0, self.count) };
        let mut buf = [0u8; 40];
        let bytes = row::<H>(&mut buf)?;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let offset = mid.checked_mul(bytes.len() as u64).ok_or_else(invalid)?;
            self.data.file().read_exact_at(bytes, offset).map_err(failure)?;
            let (key, id) = decode(bytes)?;
            match key.cmp(&n) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(Some(id)),
            }
        }
        Ok(None)
    }
    pub(super) fn iter<H: HashKind>(&mut self) -> Result<impl Iterator<Item = Result<(u64, Id<H>)>> + '_> {
        self.data.file_mut().seek(SeekFrom::Start(0)).map_err(failure)?;
        let mut reader = BufReader::with_capacity(65536, self.data.file());
        Ok((0..self.count).map(move |_| {
            let mut buf = [0u8; 40];
            let bytes = row::<H>(&mut buf)?;
            reader.read_exact(bytes).map_err(failure)?;
            decode(bytes)
        }))
    }
    pub(super) fn compact<H: HashKind>(mut self, dir: &Path, older: &mut Vec<Self>, all: bool) -> Result<Self> {
        while older.last().is_some_and(|r| all || r.level == self.level) {
            let mut prior = older.pop().ok_or_else(invalid)?;
            let level = self.level.max(prior.level).saturating_add(1);
            self = Self::build(dir, level, |out| {
                let mut old = prior.iter::<H>()?;
                let mut left = old.next().transpose()?;
                for next in self.iter::<H>()? {
                    let (n, id) = next?;
                    while let Some((key, value)) = left
                        && key <= n
                    {
                        if key < n {
                            out.push(key, value)?;
                        }
                        left = old.next().transpose()?;
                    }
                    out.push(n, id)?;
                }
                if let Some((key, value)) = left {
                    out.push(key, value)?;
                }
                for pair in old {
                    let (key, value) = pair?;
                    out.push(key, value)?;
                }
                Ok(())
            })?;
        }
        Ok(self)
    }
}
