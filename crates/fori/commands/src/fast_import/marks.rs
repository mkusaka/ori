use super::input::decimal;
use fori_core::{Error, FileMode, HashKind, Id, Lock, Result};
use fori_odb::ObjectStore;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

/// Mark numbers are sparse and need not fit the host's address space.
#[derive(Default)]
pub(super) struct Marks<H: HashKind>(BTreeMap<u64, Id<H>>);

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
    pub(super) fn define(&mut self, token: &[u8], id: Id<H>) -> Result<()> {
        self.0.insert(number(token)?, id);
        Ok(())
    }
    pub(super) fn get(&self, token: &[u8]) -> Result<Id<H>> {
        let n = number(token)?;
        self.0.get(&n).copied().ok_or_else(|| Error::invalid(format!("mark :{n} not declared")))
    }
    pub(super) fn load(&mut self, store: &ObjectStore<H>, path: &Path, optional: bool) -> Result<()> {
        let file = match File::open(path) {
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result.map_err(|e| Error::io("open marks", path, e))?,
        };
        let mut input = BufReader::new(file);
        let mut line = Vec::new();
        let mut reader = store.reader();
        loop {
            line.clear();
            if (&mut input).take(128).read_until(b'\n', &mut line).map_err(|e| Error::io("read marks", path, e))? == 0 {
                return Ok(());
            }
            let bad = || Error::invalid("corrupt marks file");
            let line = line.strip_suffix(b"\n").ok_or_else(bad)?;
            let mut fields = line.splitn(2, |&b| b == b' ');
            let mark = fields.next().ok_or_else(bad)?;
            let id = Id::parse(fields.next().ok_or_else(bad)?)?;
            reader.header(&id)?;
            self.define(mark, id)?;
        }
    }
    pub(super) fn save(&self, path: &Path) -> Result<()> {
        let fail = |e| Error::io("write marks", path, e);
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let mut lock = Lock::take(path, FileMode::Normal)?;
        {
            let mut writer = BufWriter::new(&mut lock);
            for (mark, id) in &self.0 {
                writeln!(writer, ":{mark} {id}").map_err(fail)?;
            }
            writer.flush().map_err(fail)?;
        }
        lock.commit()
    }
}
