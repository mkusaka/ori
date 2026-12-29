//! The marks file contains only commits, in Git decoration-table order.
//! Blobs and tags still occupy slots and can displace a commit.
use super::{HashKind, Id, ObjectKind, ObjectStore, Result, invalid};
use fori_core::{Error, FileMode, Lock};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

#[derive(Clone, Copy)]
struct Entry<H: HashKind> {
    id: Id<H>,
    mark: u32,
    commit: bool,
}
#[derive(Default)]
pub(super) struct Table<H: HashKind> {
    slots: Vec<Option<Entry<H>>>,
    used: usize,
}
impl<H: HashKind> Table<H> {
    // Git decorate.c:hash_obj/grow_decoration/insert_decoration. This is
    // needed only for the externally visible enumeration order.
    fn place(&mut self, entry: Entry<H>) -> Result<()> {
        let prefix = entry.id.as_bytes().first_chunk::<4>().ok_or_else(invalid)?;
        let len = self.slots.len();
        let start = (u32::from_ne_bytes(*prefix) as usize).checked_rem(len).ok_or_else(invalid)?;
        let (left, right) = self.slots.split_at_mut_checked(start).ok_or_else(invalid)?;
        for slot in right.iter_mut().chain(left) {
            if slot.is_none() {
                self.used += 1;
                *slot = Some(entry);
                return Ok(());
            }
            if slot.is_some_and(|old| old.id == entry.id) {
                *slot = Some(entry);
                return Ok(());
            }
        }
        Err(invalid())
    }
    pub(super) fn add(&mut self, id: Id<H>, mark: u32, commit: bool) -> Result<()> {
        if self.used >= self.slots.len().saturating_mul(2) / 3 {
            let size = self.slots.len().checked_add(1000).and_then(|v| v.checked_mul(3)).ok_or_else(invalid)? / 2;
            let old = std::mem::replace(&mut self.slots, vec![None; size]);
            self.used = 0;
            for entry in old.into_iter().flatten() {
                self.place(entry)?;
            }
        }
        self.place(Entry { id, mark, commit })
    }
    pub(super) fn save(&self, path: &Path) -> Result<()> {
        let mut lock = Lock::take(path, FileMode::Normal)?;
        let fail = |e| Error::io("write export marks", path, e);
        {
            let mut writer = BufWriter::new(&mut lock);
            for entry in self.slots.iter().flatten().filter(|e| e.commit) {
                writeln!(writer, ":{} {}", entry.mark, entry.id).map_err(fail)?;
            }
            writer.flush().map_err(fail)?;
        }
        lock.commit()
    }
}

pub(super) fn load<H: HashKind>(
    store: &ObjectStore<H>,
    path: &Path,
    optional: bool,
    marks: &mut HashMap<Id<H>, u32>,
    mut table: Option<&mut Table<H>>,
) -> Result<u32> {
    let file = match File::open(path) {
        Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(0),
        result => result.map_err(|e| Error::io("open import marks", path, e))?,
    };
    let mut input = BufReader::new(file);
    let mut reader = store.reader();
    let mut highest = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut input).take(512).read_until(b'\n', &mut line).map_err(|e| Error::io("read import marks", path, e))?
            == 0
        {
            return Ok(highest);
        }
        let bad = || Error::invalid("corrupt mark line");
        let mut fields =
            line.strip_prefix(b":").and_then(|s| s.strip_suffix(b"\n")).ok_or_else(bad)?.splitn(2, |&b| b == b' ');
        let number = fields
            .next()
            .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u32>().ok())
            .filter(|&n| n != 0)
            .ok_or_else(bad)?;
        highest = highest.max(number);
        let id = Id::parse(fields.next().ok_or_else(bad)?)?;
        if reader.header(&id)?.0 == ObjectKind::Commit {
            marks.insert(id, number);
            if let Some(output) = table.as_deref_mut() {
                output.add(id, number, true)?;
            }
        }
    }
}
