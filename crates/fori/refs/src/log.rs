use crate::{Files, RefName, RefStore, Target};
use fori_core::{Error, HashKind, Id, Result};
use std::{fs, io::Write, marker::PhantomData};

/// An append changes the reverse index, but neither the ordinal nor the
/// original bytes. Only a reader of the log can construct this evidence.
#[derive(Clone, Debug)]
pub struct SelectedEntry<H: HashKind> {
    ordinal: usize,
    line: Vec<u8>,
    stash: bool,
    pub(crate) peeled: Option<(Id<H>, Id<H>)>,
}

impl<H: HashKind> SelectedEntry<H> {
    /// A hint for the surviving stash tip, not evidence authorizing deletion.
    pub fn cache_peel(&mut self, tag: Id<H>, target: Id<H>) {
        if self.stash {
            self.peeled = Some((tag, target));
        }
    }
}

#[derive(Clone, Debug)]
pub enum WitnessTarget<H: HashKind> {
    LogOnly,
    Exact(Option<Target<H>>),
    Append(Id<H>),
}

#[derive(Clone, Debug)]
pub enum LogCut<H: HashKind> {
    Entry(SelectedEntry<H>),
    Witnessed {
        cut: Box<Self>,
        reported: Vec<u8>,
        target: WitnessTarget<H>,
    },
    Before(u64),
    All,
    /// Remove the log itself, including any empty marker, but never the reference.
    Drop,
    Stale {
        expiry: Box<Self>,
        broken: std::collections::HashSet<Id<H>>,
    },
    Expire {
        total: u64,
        unreachable: u64,
        detached: std::collections::HashSet<Id<H>>,
    },
}

pub type LogPlanner<'a, H> = dyn FnMut(&Reflog<H>) -> Result<Option<LogCut<H>>> + 'a;

pub(crate) enum LogEdit<'a, H: HashKind> {
    Fixed(LogCut<H>),
    Expire(&'a mut LogPlanner<'a, H>),
}

impl<H: HashKind> LogCut<H> {
    /// Bind a reported decision to the exact visible log and immediate ref under the writer lock.
    /// Pass `RefStore::read`, not a resolved tip: even an equal-ID redirect changes the target.
    pub fn with_witness(self, log: Reflog<H>, target: Option<Target<H>>) -> Self {
        Self::Witnessed { cut: Box::new(self), reported: log.0, target: WitnessTarget::Exact(target) }
    }

    /// Guard the rows alone for edits that never update the reference.
    pub fn with_log_witness(self, log: Reflog<H>) -> Self {
        Self::Witnessed { cut: Box::new(self), reported: log.0, target: WitnessTarget::LogOnly }
    }

    /// For a nonverbose deletion, a peer may append after selection. Capture the
    /// immediate target before reading `log`; keep the log for repeated selectors.
    pub fn with_append_witness(self, log: &Reflog<H>, target: Option<Target<H>>) -> Self {
        let target = match (&self, target) {
            (Self::Entry(selected), Some(Target::Direct(id, _))) if !selected.stash => WitnessTarget::Append(id),
            (_, target) => WitnessTarget::Exact(target),
        };
        Self::Witnessed { cut: Box::new(self), reported: log.0.clone(), target }
    }

    pub(crate) fn witnessed(&self) -> bool {
        match self {
            Self::Witnessed { .. } => true,
            Self::Stale { expiry, .. } => expiry.witnessed(),
            _ => false,
        }
    }

    pub(crate) fn verify_witness<'a>(
        &self,
        lines: impl Iterator<Item = &'a [u8]> + Clone,
        update: bool,
        current: impl Fn() -> Result<Option<Target<H>>>,
    ) -> Result<&Self> {
        match self {
            Self::Witnessed { cut, reported, target } => {
                let changed = || Error::invalid("reflog changed before update");
                let mut remaining = lines.clone();
                let mut count = 0;
                for line in reported.split_inclusive(|&b| b == b'\n') {
                    if remaining.next() != Some(line) {
                        return Err(changed());
                    }
                    count += 1;
                }
                if !matches!(target, WitnessTarget::Append(_)) && remaining.next().is_some() {
                    return Err(changed());
                }
                let same = match target {
                    WitnessTarget::LogOnly => !update,
                    // Packing may change a cached peel without changing the reference.
                    WitnessTarget::Exact(expected) => match (expected, current()?) {
                        (Some(Target::Direct(a, _)), Some(Target::Direct(b, _))) => *a == b,
                        (Some(Target::Symbolic(a)), Some(Target::Symbolic(b))) => *a == b,
                        (None, None) => true,
                        _ => false,
                    },
                    WitnessTarget::Append(start) => {
                        // Only remove an original row. Every appended row must survive,
                        // and the surviving suffix must lead to the locked direct tip.
                        if !matches!(&**cut, Self::Entry(s) if !s.stash && s.ordinal < count) {
                            return Err(changed());
                        }
                        let mut tip = *start;
                        for line in remaining {
                            let entry = Reflog::<H>::checked(line)?;
                            if entry.old != tip || entry.new.is_null() {
                                return Err(changed());
                            }
                            tip = entry.new;
                        }
                        matches!(current()?, Some(Target::Direct(id, _)) if id == tip)
                    }
                };
                if !same {
                    return Err(Error::invalid("reflog target changed before update"));
                }
                cut.verify_witness(lines, update, current)
            }
            Self::Stale { expiry, .. } => {
                // Stale expiry can remove additional rows, including a peer's suffix.
                if matches!(expiry.verify_witness(lines, update, current)?, Self::Entry(_)) {
                    return Err(Error::invalid("cannot combine stale expiry with selected deletion"));
                }
                Ok(self)
            }
            _ => Ok(self),
        }
    }

    pub(crate) fn check_locked<'a>(
        &self,
        name: RefName<'_>,
        lines: impl Iterator<Item = &'a [u8]>,
        target: impl FnOnce() -> Result<Option<Id<H>>>,
    ) -> Result<bool> {
        let Self::Entry(selected) = self else { return Ok(false) };
        let mut lines = lines;
        let changed = || Error::invalid("reflog entry changed before deletion");
        let line = lines.nth(selected.ordinal).ok_or_else(changed)?;
        if line != selected.line {
            return Err(changed());
        }
        if !selected.stash {
            return Ok(false);
        }
        let newer = lines.last();
        let tip = newer.unwrap_or(line).strip_suffix(b"\n").and_then(parse::<H>).ok_or_else(changed)?.new;
        if name.as_bytes() != b"refs/stash" || target()? != Some(tip) {
            return Err(changed());
        }
        Ok(selected.ordinal == 0 && newer.is_none())
    }

    /// Position counts from the oldest entry, including entries being pruned.
    pub fn removes(&self, position: usize, entry: &LogEntry<'_, H>) -> bool {
        match self {
            Self::Entry(selected) => position == selected.ordinal,
            Self::Witnessed { cut, .. } => cut.removes(position, entry),
            Self::Before(cutoff) => entry.timestamp < *cutoff,
            Self::All | Self::Drop => true,
            Self::Stale { expiry, broken } => {
                broken.contains(&entry.old) || broken.contains(&entry.new) || expiry.removes(position, entry)
            }
            Self::Expire { total, unreachable, detached } => {
                entry.timestamp < *total
                    || entry.timestamp < *unreachable
                        && (detached.contains(&entry.old) || detached.contains(&entry.new))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogEntry<'a, H: HashKind> {
    pub old: Id<H>,
    pub new: Id<H>,
    pub committer: &'a [u8],
    pub timestamp: u64,
    pub timezone: &'a [u8],
    pub message: &'a [u8],
}

pub(crate) fn parse<H: HashKind>(line: &[u8]) -> Option<LogEntry<'_, H>> {
    let mut fields = line.splitn(3, |b| *b == b' ');
    let old = Id::from_hex(fields.next()?)?;
    let new = Id::from_hex(fields.next()?)?;
    let mut rest = fields.next()?.splitn(2, |b| *b == b'\t');
    let mut identity = rest.next()?.rsplitn(3, |b| *b == b' ');
    let timezone = identity.next()?;
    if !matches!(timezone, [b'+' | b'-', digits @ ..] if digits.len() == 4 && digits.iter().all(u8::is_ascii_digit)) {
        return None;
    }
    let timestamp = std::str::from_utf8(identity.next()?).ok()?.parse().ok()?;
    let committer = identity.next()?;
    if !committer.ends_with(b">") {
        return None;
    }
    Some(LogEntry { old, new, committer, timestamp, timezone, message: rest.next().unwrap_or_default() })
}

pub struct Reflog<H: HashKind>(Vec<u8>, PhantomData<H>);

#[test]
fn diagnostic_log_roots_skip_only_unusable_lines() {
    fn check<H: HashKind>() {
        let old = "ab".repeat(H::LEN);
        let new = "11".repeat(H::LEN);
        let pair = format!("{old} {new}");
        let mut raw = format!("invalid\n{pair} Test <a> 1 +0000\tfirst\n");
        for invalid in ["a> 0 +0000", "a> 1 +00", "a> 2 +000x", "a> 3z +0000", "a> x> 4 +0000", "a\0> 5 +0000"] {
            raw.push_str(&format!("{pair} {invalid}\n"));
        }
        raw.push_str(&format!("{pair} a>  +6 -0100tail\0\n{pair} a> -1 +0000\n"));
        raw.push_str(&format!("{pair} a> 18446744073709551616 +0000\n{pair} a> 9 +0000"));
        let log = Reflog::<H>::from_bytes(raw.into_bytes());
        let mut stamps = Vec::new();
        for (a, b, stamp) in log.fsck_entries() {
            assert_eq!(a.hex().as_str(), old);
            assert_eq!(b.hex().as_str(), new);
            stamps.push(stamp);
        }
        assert_eq!(stamps, [1, 6, u64::MAX, u64::MAX]);
        assert!(log.checked_entries().any(|entry| entry.is_err()));
        assert!(log.strict_entries().any(|entry| entry.is_err()));
        assert!(log.delete_cut(0).is_err());
    }
    check::<fori_core::Sha1>();
    check::<fori_core::Sha256>();
}

impl<H: HashKind> Reflog<H> {
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Self(data, PhantomData)
    }

    fn checked(raw: &[u8]) -> Result<LogEntry<'_, H>> {
        let invalid = || Error::corrupt("invalid reflog line");
        let line = raw.strip_suffix(b"\n").ok_or_else(invalid)?;
        let entry = parse(line).ok_or_else(invalid)?;
        if line.contains(&0) || !entry.committer.contains(&b'<') {
            return Err(invalid());
        }
        Ok(entry)
    }

    // A separated prefix of the first ID cannot contain an object root.
    fn fragment(raw: &[u8]) -> bool {
        raw.strip_suffix(b"\n").is_some_and(|prefix| {
            !prefix.is_empty() && prefix.len() < H::LEN * 2 && prefix.iter().all(u8::is_ascii_hexdigit)
        })
    }

    /// Files-only diagnostic roots (old, new, timestamp) for read-only fsck.
    /// Never use this skipping iterator for retention, packing or an edit.
    pub fn fsck_entries(&self) -> impl Iterator<Item = (Id<H>, Id<H>, u64)> {
        self.0.split_inclusive(|&b| b == b'\n').filter_map(|raw| {
            // Git's show_one_reflog_ent stops at the first '>' and accepts
            // arbitrary bytes after the four timezone digits, even without TAB.
            let line = raw.strip_suffix(b"\n")?.split(|&b| b == 0).next()?;
            let mut fields = line.splitn(3, |&b| b == b' ');
            let old = Id::from_hex(fields.next()?)?;
            let new = Id::from_hex(fields.next()?)?;
            let rest = fields.next()?.splitn(2, |&b| b == b'>').nth(1)?.strip_prefix(b" ")?;
            let start = rest.iter().position(|b| !b.is_ascii_whitespace() && *b != b'\x0b')?;
            let mut time = rest.get(start..)?.splitn(2, |&b| b == b' ');
            let stamp = time.next()?;
            if !matches!(time.next()?, [b'+' | b'-', digits @ ..] if digits.get(..4)?.iter().all(u8::is_ascii_digit)) {
                return None;
            }
            // strtoumax accepts either sign and returns UINTMAX_MAX on overflow.
            let digits = stamp.strip_prefix(b"-").or_else(|| stamp.strip_prefix(b"+")).unwrap_or(stamp);
            if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let timestamp = match std::str::from_utf8(digits).ok()?.parse::<u64>() {
                Ok(0) => return None,
                Ok(n) if stamp.starts_with(b"-") => n.wrapping_neg(),
                Ok(n) => n,
                Err(_) => u64::MAX,
            };
            Some((old, new, timestamp))
        })
    }

    pub fn checked_entries(&self) -> impl DoubleEndedIterator<Item = Result<LogEntry<'_, H>>> {
        self.0.split_inclusive(|&b| b == b'\n').filter(|line| !Self::fragment(line)).map(Self::checked)
    }

    pub(crate) fn strict_entries(&self) -> impl DoubleEndedIterator<Item = Result<LogEntry<'_, H>>> {
        self.0.split_inclusive(|&b| b == b'\n').map(Self::checked)
    }

    pub fn entries(&self) -> impl DoubleEndedIterator<Item = LogEntry<'_, H>> {
        // A concurrent append may leave a partial final line.
        let complete = memchr::memrchr(b'\n', &self.0).and_then(|i| self.0.get(..i)).unwrap_or_default();
        complete.split(|b| *b == b'\n').filter_map(parse)
    }

    pub fn delete_cut(&self, n: usize) -> Result<LogCut<H>> {
        self.select_cut(n, false)
    }

    /// Remove refs/stash as well if this is still the sole entry under lock.
    pub fn stash_cut(&self, n: usize) -> Result<LogCut<H>> {
        self.select_cut(n, true)
    }

    fn select_cut(&self, n: usize, stash: bool) -> Result<LogCut<H>> {
        let missing = || Error::invalid("no such reflog entry");
        let count = self.strict_entries().try_fold(0usize, |count, entry| {
            entry?;
            count.checked_add(1).ok_or_else(|| Error::corrupt("invalid reflog count"))
        })?;
        // An out-of-range reflog delete still rewrites the log but selects no entry.
        // Stash removal always requires a concrete entry to revalidate under lock.
        if !stash && n >= count {
            return Ok(LogCut::Before(0));
        }
        let ordinal = count.checked_sub(n).and_then(|v| v.checked_sub(1)).ok_or_else(missing)?;
        let line = self.0.split_inclusive(|&b| b == b'\n').nth(ordinal).ok_or_else(missing)?;
        Ok(LogCut::Entry(SelectedEntry { ordinal, line: line.to_vec(), stash, peeled: None }))
    }

    pub fn at_index(&self, n: usize) -> Option<Id<H>> {
        let mut previous = None;
        for (index, entry) in self.entries().rev().enumerate() {
            if index == n {
                return Some(entry.new);
            }
            previous = (index.checked_add(1) == Some(n) && !entry.old.is_null()).then_some(entry.old);
        }
        previous
    }

    pub fn at_time(&self, seconds: u64) -> Option<Id<H>> {
        let mut oldest = None;
        for entry in self.entries().rev() {
            if entry.timestamp <= seconds {
                return Some(entry.new);
            }
            oldest = Some(if entry.old.is_null() { entry.new } else { entry.old });
        }
        oldest
    }
}

impl<H: HashKind> Files<H> {
    pub(crate) fn cut_log(&self, name: RefName<'_>, edit: LogEdit<'_, H>, rewrite: bool, update: bool) -> Result<()> {
        RefName::new(name.as_bytes())?;
        if !name.is_root() && !name.is_branch_slot() && !name.as_bytes().starts_with(b"refs/") {
            return Err(Error::unsupported("special reflog"));
        }
        let reference = self.path(name, false)?;
        let path = self.path(name, true)?;
        crate::publish::check_path(&reference, name, false)?;
        crate::publish::check_path(&path, name, true)?;
        use crate::publish::check_reservation;
        // Expiry must not re-create the private directory of a retired checkout.
        let mut hold = if matches!(edit, LogEdit::Expire(_))
            && name.split_scope().0 == crate::Scope::Current
            && let Some(root) = self.linked_root()
        {
            self.loose_timeout.take_worktree(root, &reference, name, self.shared)?
        } else {
            self.loose_timeout.take_loose(&reference, name, false, self.shared)?
        };
        let output_lock = || fori_core::Lock::take(&path, fori_core::FileMode::Normal);
        // Read the witnessed image only after both locks, and rewrite that same image.
        let mut locked = None;
        let planned;
        let cut = match edit {
            LogEdit::Fixed(ref cut) if cut.witnessed() => {
                let lock = output_lock()?;
                let log = self.reflog_for_edit(name)?;
                let action = cut.verify_witness(log.0.split_inclusive(|&b| b == b'\n'), update, || self.read(name))?;
                locked = Some((lock, log));
                action
            }
            LogEdit::Fixed(ref cut) => cut,
            LogEdit::Expire(plan) => {
                let lock = output_lock()?;
                let log = match self.reflog_for_edit(name) {
                    Err(e) if e.is_not_found() => return Ok(()),
                    other => other?,
                };
                let Some(cut) = plan(&log)? else { return Ok(()) };
                planned = cut;
                locked = Some((lock, log));
                &planned
            }
        };
        if matches!(cut, LogCut::Drop) {
            if !path.try_exists().map_err(|e| Error::io("inspect reflog", &path, e))? {
                return Ok(());
            }
            let (hold, owner) = hold.close_empty_sealed()?;
            let (guard, stamp) = match locked {
                Some((lock, _)) => lock,
                None => fori_core::Lock::take(&path, fori_core::FileMode::Normal)?,
            }
            .close_empty_sealed()?;
            check_reservation(&hold, &owner)?;
            check_reservation(&guard, &stamp)?;
            match fs::remove_file(&path) {
                Ok(()) => crate::published(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("delete reflog", &path, e)),
            }
            drop(guard);
            // Unlike ref deletion, drop removes every empty parent through logs/.
            crate::publish::prune(&path, name.as_bytes().split(|b| *b == b'/').count());
            return Ok(());
        }
        let (mut output, log) = match locked {
            Some(pair) => pair,
            None => match self.reflog_for_edit(name) {
                Ok(log) => (output_lock()?, log),
                Err(e) if e.is_not_found() && !matches!(cut, LogCut::Entry(_)) => return Ok(()),
                Err(e) => return Err(e),
            },
        };
        let lines = log.0.split_inclusive(|b| *b == b'\n');
        let cleanup = cut.check_locked(name, lines.clone(), || {
            Ok(match self.read(name)? {
                Some(Target::Direct(id, _)) => Some(id),
                _ => None,
            })
        })?;
        let mut previous = Id::<H>::null();
        for (position, line) in lines.enumerate() {
            if !matches!(cut, LogCut::Entry(_)) && Reflog::<H>::fragment(line) {
                output.write_all(line).map_err(|e| Error::io("preserve reflog fragment", &path, e))?;
                continue;
            }
            let mut entry = Reflog::<H>::checked(line)?;
            // Files feeds the rewritten predecessor into the expiry predicate;
            // reftable makes that decision using the original endpoints.
            if rewrite {
                entry.old = previous;
            }
            if cut.removes(position, &entry) {
                continue;
            }
            let err = |e| Error::io("rewrite reflog", &path, e);
            let mut rest = line.strip_suffix(b"\n").unwrap_or(line);
            if rewrite {
                let old = previous.hex();
                rest = rest.get(old.as_bytes().len()..).ok_or_else(|| Error::corrupt("short reflog line"))?;
                output.write_all(old.as_bytes()).map_err(err)?;
            }
            // files-backend.c:expire_reflog_ent writes a message separator
            // even when an update originally omitted the message entirely.
            output.write_all(rest).map_err(err)?;
            if !rest.contains(&b'\t') {
                output.write_all(b"\t").map_err(err)?;
            }
            output.write_all(b"\n").map_err(err)?;
            previous = entry.new;
        }
        if cleanup {
            return self.remove_last_stash(&reference, &path, [hold.close_empty_sealed()?, output.close_sealed()?]);
        }
        crate::publish::adjust(output.file(), &path, self.shared)?;
        let advance = update && !previous.is_null() && matches!(self.read(name)?, Some(Target::Direct(..)));
        if advance {
            writeln!(hold, "{}", previous.hex().as_str()).map_err(|e| Error::io("write reference", &reference, e))?;
            crate::publish::adjust(hold.file(), &reference, self.shared)?;
            if let Some(method) = self.sync {
                fori_core::fsync_with(hold.file(), method).map_err(|e| Error::io("sync reference", &reference, e))?;
            }
        }
        let (hold, owner) = if advance { hold.close_sealed()? } else { hold.close_empty_sealed()? };
        if let Some(method) = self.sync {
            fori_core::fsync_with(output.file(), method).map_err(|e| Error::io("sync reflog", &path, e))?;
        }
        let (output, stamp) = output.close_sealed()?;
        let installed = (advance && name.as_bytes() == b"refs/stash").then(|| (stamp, hold.path().to_owned()));
        // Closing the log can block after we closed the reference draft.
        check_reservation(&hold, &owner)?;
        output.commit()?;
        crate::published();
        if advance {
            hold.commit_or_rollback(|| {
                use std::os::unix::fs::MetadataExt;
                let Some((expected, guard)) = installed else { return Ok(()) };
                // The ref lock still excludes stash pushes. Do not undo a replaced log.
                let mut prior = fori_core::Lock::take(&path, fori_core::FileMode::Normal)?;
                prior.write_all(&log.0).map_err(|e| Error::io("restore reflog", &path, e))?;
                crate::publish::adjust(prior.file(), &path, self.shared)?;
                if let Some(method) = self.sync {
                    fori_core::fsync_with(prior.file(), method).map_err(|e| Error::io("sync reflog", &path, e))?;
                }
                let (prior, _) = prior.close_sealed()?;
                crate::publish::check_generation(&guard, &owner)?;
                let current = fs::symlink_metadata(&path).map_err(|e| Error::io("stat reflog", &path, e))?;
                let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
                if stamp(&current) != stamp(&expected) {
                    return Err(Error::invalid("stash log changed during rollback"));
                }
                prior.commit()
            })?;
            crate::published();
        }
        Ok(())
    }

    pub fn reflog(&self, name: RefName<'_>) -> Result<Reflog<H>> {
        let path = self.path(name, true)?;
        fs::read(&path).map(Reflog::from_bytes).map_err(|e| Error::io("read reflog", path, e))
    }
}
