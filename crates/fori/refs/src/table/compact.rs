use super::{
    Reftable, Settings, Snapshot, encode,
    point::Merge,
    write::{require_clear, stage_with},
};
use crate::files::same_generation;
use fori_core::{Error, FileMode, HashKind, Lock, Result};
use std::os::unix::fs::MetadataExt;
use std::{collections::BTreeSet, fs, io::Write, ops::Range, path::Path};

// Git reftable/stack.c:suggest_compaction_segment, default factor two.
fn segment(sizes: &[u64], factor: u8) -> Option<Range<usize>> {
    let factor = u64::from(factor);
    let last =
        sizes.windows(2).rposition(|pair| matches!(pair,[a,b] if *a < b.saturating_mul(factor)))?.checked_add(1)?;
    let mut sum = *sizes.get(last)?;
    let mut start = last;
    for (i, size) in sizes.get(..last)?.iter().enumerate().rev() {
        if *size < sum.saturating_mul(factor) {
            start = i;
        }
        sum = sum.saturating_add(*size);
    }
    Some(start..last.checked_add(1)?)
}

impl<H: HashKind> Reftable<H> {
    /// Inspect the current stack without taking or publishing a lock. A
    /// writer repeats this decision under the tables.list lock.
    pub fn optimize_required(&self) -> Result<bool> {
        let path = self.dir.join("tables.list");
        let (list, _) = super::read_list(&path)?;
        let names: Vec<_> = super::list_names(&list, false)?.collect();
        Ok(compaction_range::<H>(&self.dir, &names, true, self.settings.factor)?.is_some())
    }

    /// `pack-refs` operates on the current worktree stack only.
    pub fn optimize(&self, geometric: bool) -> Result<()> {
        compact::<H>(&self.dir, geometric, self.settings)
    }

    /// Merge all tables, discarding tombstones no longer hiding an older entry.
    pub fn pack_refs(&self) -> Result<()> {
        if let Some(common) = &self.common {
            // Do not repack the common stack before discovering a private recovery.
            require_clear(&self.dir.join("tables.list"))?;
            compact::<H>(&common.dir, false, self.settings)?;
        }
        compact::<H>(&self.dir, false, self.settings)
    }
}

enum Mode {
    Manual,
    Automatic,
    Required,
    NoWork,
}

pub(super) struct Outcome {
    pub result: Result<()>,
    pub finished: bool,
}

pub(super) fn auto<H: HashKind>(dir: &Path, settings: Settings) -> Outcome {
    if !settings.auto_compact {
        return Outcome { result: Ok(()), finished: true };
    }
    let mut mode = Mode::Automatic;
    let result = compact_prefix::<H>(dir, true, settings, None, &mut mode);
    let result = automatic(dir, result, &mode);
    // Git finishes without a list lock when no segment is due. A failure
    // closing our extra guard must still be reported, but cannot veto the hook.
    Outcome { finished: result.is_ok() || matches!(mode, Mode::NoWork), result }
}

// The transaction is already visible. Contention or a superseded segment
// can wait for the next writer, but a failed publication must be reported.
fn automatic(dir: &Path, result: Result<()>, mode: &Mode) -> Result<()> {
    let Err(error) = result else { return Ok(()) };
    if matches!(error.reason(), fori_core::Reason::Locked(_)) {
        return Ok(());
    }
    // A later step can supersede this error. Unwritable stderr must not interrupt committed hooks.
    let _ = writeln!(
        std::io::stderr().lock(),
        "warning: reference transaction was published; automatic reftable compaction failed; do not repeat the update\n\
         hint: after correcting the error, run 'pack-refs --auto' for stack {dir:?}; verify other command outputs separately"
    );
    Err(if matches!(mode, Mode::Required) {
        error.required_compaction_failure()
    } else {
        error.after_ref_publication()
    })
}

struct Segment {
    range: Range<usize>,
    members: Vec<fs::Metadata>,
}

fn member(path: &Path) -> Result<fs::Metadata> {
    let meta = path.symlink_metadata().map_err(|e| Error::io("inspect reftable", path, e))?;
    if !meta.is_file() {
        return Err(Error::corrupt("invalid reftable stack"));
    }
    Ok(meta)
}

fn compaction_range<H: HashKind>(dir: &Path, names: &[&str], geometric: bool, factor: u8) -> Result<Option<Segment>> {
    let invalid = || Error::corrupt("invalid reftable stack");
    if names.len() < 2 {
        return Ok(None);
    }
    let mut sizes = Vec::with_capacity(names.len());
    let mut members = Vec::with_capacity(names.len());
    for name in names {
        let meta = member(&dir.join(name))?;
        // Git's table size excludes the footer. The geometric weight further
        // excludes all but one byte of the header, even for an empty table.
        let header = if H::LEN == 20 { 24 } else { 28 };
        let footer = header + 44;
        sizes.push(meta.len().checked_sub(footer + header - 1).ok_or_else(invalid)?);
        members.push(meta);
    }
    let range = if geometric { segment(&sizes, factor) } else { Some(0..names.len()) };
    Ok(range.map(|range| Segment { range, members }))
}

fn compact<H: HashKind>(dir: &Path, geometric: bool, settings: Settings) -> Result<()> {
    compact_prefix::<H>(dir, geometric, settings, None, &mut Mode::Manual)
}

/// Replay the first geometric decision of a two-table publication. A concurrent
/// compaction may already have consumed the boundary; never guess by position.
pub(super) fn before_second<H: HashKind>(dir: &Path, settings: Settings, boundary: &str) -> Result<()> {
    if !settings.auto_compact {
        return Ok(());
    }
    let mut mode = Mode::Automatic;
    let result = compact_prefix::<H>(dir, true, settings, Some(boundary), &mut mode);
    automatic(dir, result, &mode)
}

fn compact_prefix<H: HashKind>(
    dir: &Path,
    geometric: bool,
    settings: Settings,
    stop: Option<&str>,
    mode: &mut Mode,
) -> Result<()> {
    let background = matches!(mode, Mode::Automatic);
    let path = dir.join("tables.list");
    let lock = settings.timeout.take(&path)?;
    require_clear(&path)?;
    let (list, _) = super::read_list(&path)?;
    let invalid = || Error::corrupt("invalid reftable stack");
    let mut names: Vec<_> = super::list_names(&list, false)?.collect();
    if let Some(stop) = stop {
        let Some(end) = names.iter().position(|&name| name == stop) else { return lock.close().map(drop) };
        names.truncate(end);
    }
    let Some(Segment { mut range, members }) = compaction_range::<H>(dir, &names, geometric, settings.factor)? else {
        *mode = Mode::NoWork;
        return lock.close().map(drop);
    };
    if background {
        *mode = Mode::Required;
    }
    // Acquire newest first. An older merger may own the base while newer
    // writers can still combine a contiguous suffix of at least two tables.
    let mut held = Vec::new();
    for name in names.get(range.clone()).ok_or_else(invalid)?.iter().rev() {
        match Lock::take(&dir.join(name), FileMode::Normal) {
            Ok(lock) => {
                let owner = lock.file().metadata().map_err(|e| Error::io("inspect table lock", lock.path(), e))?;
                held.push((lock.close()?, owner));
            }
            Err(error) if geometric && held.len() >= 2 && matches!(error.reason(), fori_core::Reason::Locked(_)) => {
                range.start = range.end.checked_sub(held.len()).ok_or_else(invalid)?;
                break;
            }
            Err(error) => return Err(error),
        }
    }
    let selected = names.get(range.clone()).ok_or_else(invalid)?;
    // Writers can append while this segment is being merged. The per-table
    // locks exclude overlapping compactions, not independent new transactions.
    drop(lock.close()?);
    let mut snapshot = Snapshot::<H> { validation_only: true, ..Snapshot::default() };
    let mut tables = Vec::new();
    // shortcut: validate one encoded member at a time; use a block reader if large members dominate memory.
    let inputs = members.get(range.clone()).ok_or_else(invalid)?;
    for (name, expected) in selected.iter().zip(inputs) {
        let file = dir.join(name);
        let read = |e| Error::io("read reftable", &file, e);
        let (fd, opened) = fori_core::open_regular(&file).map_err(read)?;
        if !same_generation(expected, &opened) {
            return Err(Error::invalid(format!("compaction input changed: {name}")));
        }
        snapshot.apply(&super::read_sized(&fd, &opened).map_err(read)?)?;
        let mut table = super::decode::seek::Table::open::<H>(file, fd, opened.len(), None)?;
        if tables.len() >= 8 {
            table.reopen(opened);
        }
        tables.push(table);
    }
    let min = snapshot.min.ok_or_else(invalid)?;
    let tombstones = range.start != 0;
    let mut refs = Merge::<H>::new(&tables, b"", false, false)?;
    let mut logs = Merge::<H>::new(&tables, b"", true, false)?;
    let refs = std::iter::from_fn(|| refs.next().transpose()).filter_map(|row| match row {
        Ok(row) if tombstones || row.target.is_some() => Some(Ok((row.key, row.index, row.target))),
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    });
    let logs = std::iter::from_fn(|| logs.next().transpose()).filter_map(|row| match row {
        Ok(row) if tombstones || row.log.is_some() => Some(Ok((row.key, row.log))),
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    });
    let publication = stage_with(dir, min, snapshot.max, settings.sync, |write| {
        encode::Delta::records(min, snapshot.max, settings, refs, logs, &mut encode::Output::stream(write))
    })?;
    drop(tables);
    let lock = settings.timeout.take(&path)?;
    require_clear(&path)?;
    let (latest, manifest) = super::read_list(&path)?;
    let current: Vec<_> = super::list_names(&latest, false)?.collect();
    // A second spelling of an input outside the segment would remain live.
    let mut seen = BTreeSet::new();
    let mut live = Vec::with_capacity(current.len());
    for name in &current {
        let meta = member(&dir.join(name))?;
        if !seen.insert((meta.dev(), meta.ino())) {
            return Err(invalid());
        }
        live.push(meta);
    }
    use crate::publish::order::{SegmentError, segment};
    let matched = current.windows(selected.len()).position(|window| window == selected);
    let Range { start, end } = match segment(matched, selected.len(), current.len(), range.start == 0) {
        Ok(range) => range,
        Err(SegmentError::Bounds) => return Err(invalid()),
        Err(_) if background => return lock.close().map(drop),
        Err(SegmentError::Missing) => return Err(Error::invalid("compaction input changed")),
        Err(SegmentError::MovedBase) => return Err(Error::invalid("compaction base changed")),
    };
    for (expected, now) in inputs.iter().zip(live.get(start..end).ok_or_else(invalid)?) {
        if !same_generation(expected, now) {
            return Err(Error::invalid("compaction input changed"));
        }
    }
    // An independent append or compaction may have changed either neighbor.
    // Check the live ranges, not filenames or the list seen before unlocking.
    let mut previous = None;
    for (i, (name, expected)) in current.iter().zip(&live).enumerate() {
        if i == start {
            super::decode::check_range(previous, min, snapshot.max)?;
            previous = Some(snapshot.max);
        } else if !(start..end).contains(&i) {
            let file = dir.join(name);
            let (fd, stamp) = fori_core::open_regular(&file).map_err(|e| Error::io("open reftable", &file, e))?;
            if !same_generation(expected, &stamp) {
                return Err(Error::invalid(format!("compaction input changed: {name}")));
            }
            let table = super::decode::seek::Table::open::<H>(file, fd, stamp.len(), None)?;
            previous = Some(table.after(previous)?);
        }
    }
    let mut prefix = Vec::new();
    for name in current.get(..start).ok_or_else(invalid)? {
        writeln!(&mut prefix, "{name}").map_err(|_| invalid())?;
    }
    let suffix = current.get(end..).ok_or_else(invalid)?;
    let check_inputs = || {
        for (guard, owner) in &held {
            crate::publish::check_draft(guard.path(), owner)?;
        }
        // Include the prefix and any suffix adopted when we reacquired the list lock.
        for (name, expected) in current.iter().zip(&live) {
            if !same_generation(expected, &member(&dir.join(name))?) {
                return Err(Error::invalid(format!("compaction input changed: {name}")));
            }
        }
        if !same_generation(&manifest, &member(&path)?) {
            return Err(Error::invalid("tables.list changed during compaction"));
        }
        Ok(())
    };
    let edit = super::write::ListEdit::Compact { prefix: &prefix, suffix, check_inputs: &check_inputs };
    publication.publish(lock, &latest, edit, settings)?;
    // The list lock is gone. Recheck adoption once per live generation, even
    // on the first unlink. A peer may have restored the original manifest.
    let mut stamp = None;
    let mut adopted = BTreeSet::new();
    for ((name, original), (guard, owner)) in selected.iter().zip(inputs).zip(held.iter().rev()) {
        let file = dir.join(name);
        for _ in 0..2 {
            if !stamp
                .as_ref()
                .is_some_and(|old| path.symlink_metadata().is_ok_and(|m| crate::files::same_generation(old, &m)))
            {
                adopted.clear();
                let live = super::write::visit_list(&path, |entry| {
                    let meta = member(&dir.join(entry))?;
                    let key = (meta.dev(), meta.ino());
                    if seen.contains(&key) {
                        adopted.insert(key);
                    }
                    Ok(())
                });
                match live.and_then(|m| if m.len() == 0 { Err(invalid()) } else { Ok(m) }) {
                    Ok(m) => stamp = Some(m),
                    Err(error) => {
                        let _ = writeln!(std::io::stderr(), "warning: retaining compaction inputs: {error}");
                        return Ok(());
                    }
                }
            }
            if adopted.contains(&(original.dev(), original.ino())) {
                break;
            }
            // A peer may have saved the old manifest after we released the list lock.
            if let Err(error) = require_clear(&path) {
                let _ = writeln!(std::io::stderr(), "warning: retaining compaction inputs: {error}");
                return Ok(());
            }
            if let Err(error) = crate::publish::check_draft(guard.path(), owner) {
                let _ = writeln!(std::io::stderr(), "warning: retaining compaction input {name}: {error}");
                break;
            }
            if !member(&file).is_ok_and(|now| same_generation(original, &now)) {
                break;
            }
            if fs::remove_file(&file).is_ok() {
                crate::published();
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::segment;

    #[test]
    fn automatic_compaction_ignores_contention_not_io() {
        let lock = fori_core::Reason::Locked("tables.list.lock".into());
        let dir = std::path::Path::new("reftable");
        assert!(super::automatic(dir, Err(lock.into()), &super::Mode::Required).is_ok());
        for mode in [super::Mode::Automatic, super::Mode::NoWork] {
            let idle = fori_core::Error::io("close", "tables.list.lock", std::io::Error::other("guard"));
            let Err(error) = super::automatic(dir, Err(idle), &mode) else { panic!("lost guard error") };
            assert!(error.is_ref_published() && !error.is_required_compaction_failure());
        }
        let failure = fori_core::Error::io("close", "tables.list.lock", std::io::Error::other("delayed error"));
        assert!(!failure.is_ref_published());
        let message = failure.to_string();
        let Err(late) = super::automatic(dir, Err(failure), &super::Mode::Required) else {
            panic!("lost compaction error")
        };
        assert!(late.is_ref_published() && late.is_required_compaction_failure());
        assert_eq!(late.to_string(), message);
        assert!(matches!(late.reason(), fori_core::Reason::Io { action: "close", .. }));
        assert!(std::error::Error::source(&late).is_some());
        let mismatch = fori_core::Error::hash_path_mismatch("object").after_ref_publication();
        assert!(mismatch.is_ref_published() && mismatch.is_hash_path_mismatch());
        assert!(matches!(mismatch.reason(), fori_core::Reason::Corrupt(_)));
    }

    #[test]
    fn geometric_segments() {
        assert_eq!(segment(&[64, 32, 16, 8, 4, 2, 1], 2), None);
        assert_eq!(segment(&[128, 32, 16, 8, 4, 3, 1], 2), Some(1..6));
        assert_eq!(segment(&[64, 32, 16, 8, 4, 3, 1], 2), Some(0..6));
        assert_eq!(segment(&[16, 8, 4], 3), Some(0..3));
    }
}
