//! Build a complete replacement without touching the active stack. The caller
//! owns the repository-format switch, including its config lock.
use super::{Reftable, encode::Delta};
use crate::{Files, PackedRefs, Peel, RefName, RefStore, Target, files::os};
use fori_core::{Error, HashKind, Result};
use std::{cmp::Reverse, collections::BTreeMap, fs, io::Write, path::PathBuf};

/// Relative paths to materialize in a new, empty reference directory.
pub type Migration = BTreeMap<PathBuf, Vec<u8>>;

fn checked(name: &[u8]) -> Result<RefName<'_>> {
    let key = RefName::new(name)?;
    if !key.is_root() && !name.starts_with(b"refs/") {
        return Err(Error::corrupt("invalid migration reference"));
    }
    Ok(key)
}

impl<H: HashKind> Reftable<H> {
    /// Rebuild files directly from raw records, retaining even dangling symrefs.
    pub fn to_files(&self, logs: bool) -> Result<Migration> {
        let snapshot = self.snapshot()?;
        let mut out = Migration::new();
        let mut packed = crate::pack::HEADER.to_vec();
        let write_error = |_| Error::invalid("cannot build packed references");
        for (name, (_, target)) in &snapshot.refs {
            let key = checked(name)?;
            match target {
                Target::Symbolic(dest) => {
                    RefName::new(dest)?;
                    out.insert(os(name)?.into(), [b"ref: ".as_slice(), dest, b"\n"].concat());
                }
                Target::Direct(id, _) if key.is_root() => {
                    out.insert(os(name)?.into(), format!("{id}\n").into_bytes());
                }
                Target::Direct(id, _) => {
                    write!(packed, "{id} ").map_err(write_error)?;
                    packed.extend_from_slice(name);
                    packed.push(b'\n');
                }
            }
        }
        out.insert("packed-refs".into(), packed);
        if logs {
            for name in self.reflog_names()? {
                let key = checked(&name)?;
                let mut bytes = Vec::new();
                for entry in self.reflog(key)?.checked_entries() {
                    let entry = entry?;
                    write!(bytes, "{} {} ", entry.old, entry.new).map_err(write_error)?;
                    bytes.extend_from_slice(entry.committer);
                    write!(bytes, " {} ", entry.timestamp).map_err(write_error)?;
                    bytes.extend_from_slice(entry.timezone);
                    if !entry.message.is_empty() {
                        bytes.push(b'\t');
                        bytes.extend_from_slice(entry.message);
                    }
                    bytes.push(b'\n');
                }
                if !bytes.is_empty() {
                    out.insert(PathBuf::from("logs").join(os(&name)?), bytes);
                }
            }
        }
        if !out.contains_key(std::path::Path::new("HEAD")) {
            return Err(Error::corrupt("no HEAD in reference store"));
        }
        Ok(out)
    }

    /// The initial table uses update 1 for every ref and a single sequence
    /// across all the reflogs, not the per-ref sequence of an ordinary write.
    pub fn from_files(&self, source: &Files<H>, logs: bool) -> Result<Migration> {
        let mut delta = Delta::default();
        let bytes = source.packed()?;
        let packed = PackedRefs::<H>::parse(&bytes)?;
        for row in packed.scan(b"") {
            let name = checked(row.name.as_bytes())?;
            delta.refs.insert(name.as_bytes().to_vec(), (1, Some(Target::Direct(row.id, Peel::Unknown))));
        }
        let mut loose = BTreeMap::new();
        let mut broken = std::collections::BTreeSet::new();
        source.overlay(b"refs/", false, &mut loose, &mut broken)?;
        if !broken.is_empty() {
            return Err(Error::corrupt("broken reference in migration"));
        }
        for entry in fs::read_dir(&source.common).map_err(|e| Error::io("list root references", &source.common, e))? {
            let entry = entry.map_err(|e| Error::io("list root references", &source.common, e))?;
            let file = entry.file_name();
            if let Ok(key) = RefName::new(file.as_encoded_bytes())
                && key.is_root()
                && let Some(value) = source.read(key)?
            {
                loose.insert(key.as_bytes().to_vec(), value);
            }
        }
        for (name, value) in loose {
            if let Target::Symbolic(dest) = &value {
                RefName::new(dest)?;
            }
            delta.refs.insert(name, (1, Some(value)));
        }
        if !delta.refs.contains_key(b"HEAD".as_slice()) {
            return Err(Error::corrupt("no HEAD in reference store"));
        }
        let mut max = 0u64;
        if logs {
            for name in source.reflog_names()? {
                let key = checked(&name)?;
                for entry in source.reflog(key)?.checked_entries() {
                    let entry = entry?;
                    max = max.checked_add(1).ok_or_else(|| Error::invalid("too many log entries"))?;
                    let mut who = entry.committer.to_vec();
                    write!(who, " {} ", entry.timestamp).map_err(|_| Error::invalid("invalid log date"))?;
                    who.extend_from_slice(entry.timezone);
                    let line = crate::transaction::limited_record(
                        entry.old,
                        entry.new,
                        &who,
                        entry.message,
                        self.settings.block_size / 2,
                    );
                    delta.logs.insert((name.clone(), Reverse(max)), Some(line));
                }
            }
        }
        let max = max.max(1);
        let data = delta.encode(1, max, self.settings)?;
        let member = format!("0x000000000001-0x{max:012x}-{:08x}.ref", crc32fast::hash(&data));
        let mut out = Migration::new();
        out.insert("HEAD".into(), b"ref: refs/heads/.invalid\n".to_vec());
        out.insert("refs/heads".into(), b"this repository uses the reftable format\n".to_vec());
        out.insert("reftable/tables.list".into(), format!("{member}\n").into_bytes());
        out.insert(PathBuf::from("reftable").join(member), data);
        Ok(out)
    }
}
