mod spill;
use super::input::decimal;
use crate::effects::marks::{Draft, Generation};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use spill::Run;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// A normal export assigns consecutive marks. Keep that prefix compact,
/// but never allocate a gap based on a producer-supplied mark number.
#[derive(Default)]
pub(super) struct Marks<H: HashKind> {
    dir: PathBuf,
    runs: Vec<Run>,
    base: u64,
    dense: Vec<Id<H>>,
    sparse: BTreeMap<u64, Id<H>>,
    exported: Option<Generation>,
}

fn number(token: &[u8]) -> Result<u64> {
    let bad = || Error::invalid("expected non-zero mark");
    let digits = token.strip_prefix(b":").ok_or_else(bad)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(Error::invalid("missing space after mark"));
    }
    let value = decimal(digits)?;
    if value == 0 {
        return Err(bad());
    }
    Ok(value)
}

impl<H: HashKind> Marks<H> {
    pub(super) fn new(dir: &Path) -> Self {
        Self { dir: dir.to_owned(), ..Default::default() }
    }
    fn rows(&self) -> impl Iterator<Item = (u64, Id<H>)> + '_ {
        self.sparse
            .range(..=self.base)
            .map(|(&key, &id)| (key, id))
            .chain(self.dense.iter().enumerate().map(|(i, &id)| (self.base + i as u64 + 1, id)))
            .chain(
                self.sparse
                    .range((std::ops::Bound::Excluded(self.base), std::ops::Bound::Unbounded))
                    .map(|(&key, &id)| (key, id)),
            )
    }
    fn spill(&mut self, all: bool) -> Result<()> {
        let run = if !self.dense.is_empty() || !self.sparse.is_empty() {
            let run = Run::write(&self.dir, self.rows())?;
            self.base =
                self.base.checked_add(self.dense.len() as u64).ok_or_else(|| Error::invalid("too many marks"))?;
            self.dense.clear();
            self.sparse.clear();
            run
        } else if let Some(run) = self.runs.pop() {
            run
        } else {
            return Ok(());
        };
        let merged = run.compact::<H>(&self.dir, &mut self.runs, all)?;
        self.runs.push(merged);
        Ok(())
    }
    pub(super) fn define(&mut self, token: &[u8], id: Id<H>) -> Result<()> {
        let n = number(token)?;
        if self.dense.len() + self.sparse.len() >= 1 << 18 {
            self.spill(false)?;
        }
        if let Some(index) = (n - 1).checked_sub(self.base).and_then(|v| usize::try_from(v).ok()) {
            if let Some(previous) = self.dense.get_mut(index) {
                *previous = id;
                return Ok(());
            }
            if index == self.dense.len() {
                self.dense.push(id);
                self.sparse.remove(&n);
                return Ok(());
            }
        }
        self.sparse.insert(n, id);
        Ok(())
    }
    pub(super) fn get(&self, token: &[u8]) -> Result<Id<H>> {
        let n = number(token)?;
        if let Some(id) = (n - 1)
            .checked_sub(self.base)
            .and_then(|v| usize::try_from(v).ok())
            .and_then(|i| self.dense.get(i))
            .or_else(|| self.sparse.get(&n))
        {
            return Ok(*id);
        }
        for run in self.runs.iter().rev() {
            if let Some(id) = run.find(n)? {
                return Ok(id);
            }
        }
        Err(Error::invalid(format!("mark :{n} not declared")))
    }
    pub(super) fn load(&mut self, store: &ObjectStore<H>, path: &Path, optional: bool) -> Result<()> {
        let file = match File::open(path) {
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result.map_err(|e| Error::io("open marks", path, e))?,
        };
        let mut reader = store.reader();
        Self::read_file(file, path, |mark, raw| {
            let id = Id::parse(raw)?;
            reader.header(&id)?;
            self.define(mark, id)
        })
    }
    pub(super) fn submodules(opts: &super::Options) -> Result<BTreeMap<Vec<u8>, Id<H>>> {
        let mut result = BTreeMap::new();
        for pair in opts.submodules.values() {
            let [Some(from), Some(to)] = pair else {
                return Err(Error::invalid("unpaired submodule marks"));
            };
            let open = |path: &Path| File::open(path).map_err(|e| Error::io("open marks", path, e));
            let mut targets = BTreeMap::new();
            Self::read_file(open(to)?, to, |mark, raw| {
                targets.insert(number(mark)?, Id::<H>::parse(raw)?);
                Ok(())
            })?;
            Self::read_file(open(from)?, from, |mark, raw| {
                if !matches!(raw.len(), 40 | 64) || !raw.iter().all(u8::is_ascii_hexdigit) {
                    return Err(Error::invalid("invalid submodule id"));
                }
                if let Some(&new) = targets.get(&number(mark)?) {
                    result.insert(raw.to_ascii_lowercase(), new);
                }
                Ok(())
            })?;
        }
        Ok(result)
    }
    fn read_file(file: File, path: &Path, mut row: impl FnMut(&[u8], &[u8]) -> Result<()>) -> Result<()> {
        let mut input = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            if (&mut input).take(128).read_until(b'\n', &mut line).map_err(|e| Error::io("read marks", path, e))? == 0 {
                return Ok(());
            }
            let bad = || Error::invalid("corrupt marks file");
            let line = line.strip_suffix(b"\n").ok_or_else(bad)?;
            let mut fields = line.splitn(2, |&b| b == b' ');
            let mark = fields.next().ok_or_else(bad)?;
            row(mark, fields.next().ok_or_else(bad)?)?;
        }
    }
    pub(super) fn save(&mut self, path: &Path) -> Result<()> {
        if !self.runs.is_empty() {
            self.spill(true)?;
        }
        let fail = |e| Error::io("write marks", path, e);
        if self.exported.is_none()
            && let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let draft = Draft::new(path, self.exported.as_ref())?;
        let mut writer = BufWriter::new(draft);
        let mut write = |(mark, id)| writeln!(writer, ":{mark} {id}").map_err(fail);
        let result = if let Some(run) = self.runs.last_mut() {
            run.iter::<H>()?.try_for_each(|row| write(row?))
        } else {
            self.rows().try_for_each(write)
        }
        .and_then(|()| writer.flush().map_err(fail));
        // Dropping a BufWriter retries buffered bytes even after a failed flush.
        let (draft, _) = writer.into_parts();
        result?;
        self.exported = Some(draft.publish()?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{ObjectKind, Sha1, Sha256, hash_object};

    fn check<H: HashKind>() -> Result<()> {
        let dir = std::env::temp_dir();
        let mut marks = Marks::<H>::new(&dir);
        let a = hash_object(ObjectKind::Blob, b"a")?;
        let b = hash_object(ObjectKind::Blob, b"b")?;
        let max = b":18446744073709551615";
        marks.define(b":1", a)?;
        marks.define(b":3", a)?;
        marks.define(max, a)?;
        marks.spill(false)?;
        assert_eq!(marks.get(max)?, a);
        assert!(marks.get(b":2").is_err());
        marks.define(b":2", b)?;
        marks.define(b":3", b)?;
        marks.spill(false)?;
        marks.define(b":1", b)?;
        marks.define(max, b)?;
        marks.spill(true)?;
        assert_eq!(marks.get(b":1")?, b);
        let run = marks.runs.last_mut().ok_or_else(|| Error::invalid("missing marks run"))?;
        let rows = run.iter::<H>()?.collect::<Result<Vec<_>>>()?;
        assert_eq!(rows, vec![(1, b), (2, b), (3, b), (u64::MAX, b)]);
        Ok(())
    }
    #[test]
    fn spilled_marks() -> Result<()> {
        check::<Sha1>()?;
        check::<Sha256>()
    }
}
