mod inventory;
use super::{Letter, Options};
use crate::Context;
use crate::effects::sequence::Apply;
use crate::mail::QuotedCr;
use fori_core::{Error, HashKind, Id, Result};
use inventory::Inventory;
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};
use std::{os::unix::fs::MetadataExt, path::Path};

fn flag(value: bool) -> &'static [u8] {
    if value { b"t\n" } else { b"f\n" }
}
// Git quote.c:sq_quote_buf. Never evaluate journal data as shell input.
pub(super) fn quote(out: &mut Vec<u8>, value: &[u8]) {
    out.push(b'\'');
    for &byte in value {
        if matches!(byte, b'\'' | b'!') {
            out.extend_from_slice(&[b'\'', b'\\', byte, b'\'']);
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
}
pub(crate) fn encode(args: &[OsString]) -> Vec<u8> {
    let mut out = Vec::new();
    for arg in args {
        out.push(b' ');
        quote(&mut out, arg.as_bytes());
    }
    if !out.is_empty() {
        out.push(b'\n');
    }
    out
}
pub(crate) fn decode(mut data: &[u8]) -> Result<Vec<OsString>> {
    let mut args = Vec::new();
    data = data.trim_ascii();
    while !data.is_empty() {
        data = data.strip_prefix(b"'").ok_or_else(bad)?;
        let mut arg = Vec::new();
        loop {
            let end = data.iter().position(|&b| b == b'\'').ok_or_else(bad)?;
            arg.extend_from_slice(&data[..end]);
            data = &data[end + 1..];
            match data {
                [b'\\', b @ (b'\'' | b'!'), b'\'', tail @ ..] => {
                    arg.push(*b);
                    data = tail;
                }
                [] | [b' ', ..] => break,
                _ => return Err(bad()),
            }
        }
        if !super::apply_arg(&arg) || arg.contains(&0) {
            return Err(Error::unsupported("am apply-opt"));
        }
        args.push(OsString::from_vec(arg));
        data = data.trim_ascii_start();
    }
    Ok(args)
}
#[test]
fn git_quoted_apply_options() -> Result<()> {
    let args = [OsString::from("-p2"), OsString::from("--directory=a b'!")];
    let saved = b" '-p2' '--directory=a b'\\'''\\!''\n";
    assert_eq!(encode(&args), saved);
    assert_eq!(decode(saved)?, args);
    for invalid in
        [b" '--reject' ; false".as_slice(), b" '--build-fake-ancestor=other'", b" '-p1", b" '--directory=a\0b'"]
    {
        assert!(decode(invalid).is_err());
    }
    Ok(())
}
fn bad() -> Error {
    Error::invalid("invalid am state")
}
fn load(dir: &Path, name: &str) -> Result<Vec<u8>> {
    let path = dir.join(name);
    let metadata = path.symlink_metadata().map_err(|e| Error::io("inspect am state", &path, e))?;
    if !metadata.is_file() {
        return Err(bad());
    }
    let limit = match name {
        "patch" | "final-commit" | "author-script" | "apply-opt" => super::MAIL_BYTES,
        _ if name.as_bytes().iter().all(u8::is_ascii_digit) => super::MAIL_BYTES,
        _ => 4096,
    };
    crate::bounded::Budget::new(limit).regular_file(&path).map(|(data, _)| data)
}
// Git truncates each counter before writing it. Only a zero-byte file is
// evidence of an interrupted write; a numeric zero is never a valid position.
fn counter(data: &[u8]) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    let n = crate::revision::number(data.trim_ascii())?;
    if n == 0 || data.trim_ascii() != n.to_string().as_bytes() {
        return Err(bad());
    }
    Ok(n)
}

fn counters(dir: &Path) -> Result<(usize, usize, bool)> {
    let next = load(dir, "next")?;
    let last = load(dir, "last")?;
    // An empty series stopped by a dirty index is cleanup-only, not a torn counter.
    if next == b"1\n" && last == b"0\n" && load(dir, "dirtyindex")? == b"t\n" {
        check_incomplete(dir, 1, 0, true)?;
        return Ok((1, 0, true));
    }
    Ok((counter(&next)?, counter(&last)?, false))
}

fn check_incomplete(dir: &Path, next: usize, last: usize, empty_dirty: bool) -> Result<()> {
    // At setup only last can be torn. At an advance Git has removed the
    // author and final message and updated abort-safety before writing next.
    if last == 0 && next != 1 {
        return Err(bad());
    }
    let mut letters = 0usize;
    let mut highest = 0;
    let inspect = |e| Error::io("inspect am state", dir, e);
    for entry in std::fs::read_dir(dir).map_err(inspect)? {
        let entry = entry.map_err(inspect)?;
        if !entry.file_type().map_err(inspect)?.is_file() {
            return Err(bad());
        }
        let name = entry.file_name();
        if name.as_bytes().ends_with(b".lock") {
            return Err(fori_core::Reason::Locked(entry.path()).into());
        }
        match name.as_bytes() {
            b"next" | b"last" | b"applying" | b"apply-opt" | b"sign" | b"utf8" | b"messageid" | b"keep"
            | b"scissors" | b"quoted-cr" | b"quiet" | b"threeway" | b"abort-safety" | b"fori-unborn" => (),
            b"dirtyindex" if empty_dirty => (),
            b"info" | b"msg" | b"patch" | b"patch-merge-index" if next == 0 => (),
            digits => {
                let n = crate::revision::number(digits)?;
                if !(1..=super::MAX_LETTERS).contains(&n) || digits != format!("{n:04}").as_bytes() {
                    return Err(bad());
                }
                letters += 1;
                highest = highest.max(n);
            }
        }
    }
    if (letters == 0) != empty_dirty || letters != highest || last != 0 && last != letters {
        return Err(bad());
    }
    Ok(())
}

fn tip<H: HashKind>(id: Option<Id<H>>) -> String {
    id.map_or_else(String::new, |id| format!("{id}\n"))
}
fn directory(dir: &Path) -> Result<(u64, u64)> {
    let meta = dir.symlink_metadata().map_err(|_| bad())?;
    if !meta.is_dir() {
        return Err(bad());
    }
    Ok((meta.dev(), meta.ino()))
}

pub(super) struct State {
    journal: Apply,
    versions: Inventory,
    identity: (u64, u64),
    pub next: usize,
    pub last: usize,
    empty_dirty: bool,
    pub quiet: bool,
}
impl State {
    pub(super) fn interrupted(&self) -> bool {
        !self.empty_dirty && (self.next == 0 || self.last == 0)
    }

    // A published next and a truncated last still require normal abort cleanup.
    pub(super) fn has_counters(ctx: &Context<'_>) -> bool {
        let journal = Apply::at(ctx);
        let dir = journal.path();
        matches!((dir.join("last").symlink_metadata(), dir.join("next").symlink_metadata()),
            (Ok(last), Ok(next)) if last.is_file() && next.is_file() && (last.len() != 0 || next.len() != 0))
    }

    pub(super) fn find(ctx: &Context<'_>, opts: &mut Options<'_>, recovery: super::Action) -> Result<Option<Self>> {
        let journal = Apply::at(ctx);
        let dir = journal.path();
        let identity = match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() => (m.dev(), m.ino()),
            _ => return Err(bad()),
        };
        if !load(dir, "applying")?.is_empty()
            || ["rebasing", "rerere-autoupdate"]
                .iter()
                .any(|name| !dir.join(name).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
        {
            return Err(Error::unsupported("other am state options"));
        }
        if dir.join("author-script").symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == 0) {
            return Err(bad());
        }
        let versions = Inventory::metadata(dir)?;
        let (next, last, empty_dirty) = counters(dir)?;
        if empty_dirty {
            if !matches!(recovery, super::Action::Abort | super::Action::Quit) {
                return Err(bad());
            }
        } else if next == 0 || last == 0 {
            if !matches!(recovery, super::Action::Abort | super::Action::Quit | super::Action::Skip) {
                return Err(bad());
            }
            check_incomplete(dir, next, last, false)?;
        } else if last > super::MAX_LETTERS || next > last + usize::from(recovery == super::Action::Quit) {
            // Only --quit may retire a completed series.
            return Err(bad());
        }
        let flag = |name| match load(dir, name)?.as_slice() {
            b"t\n" => Ok(true),
            b"f\n" => Ok(false),
            _ => Err(bad()),
        };
        opts.quiet = flag("quiet")?;
        opts.three = Some(flag("threeway")?);
        opts.signoff = flag("sign")?;
        opts.mail.no_convert = !flag("utf8")?;
        opts.mail.message_id = flag("messageid")?;
        (opts.mail.keep, opts.mail.brackets) = match load(dir, "keep")?.as_slice() {
            b"f\n" => (false, false),
            b"t\n" => (true, false),
            b"b\n" => (false, true),
            _ => return Err(bad()),
        };
        opts.mail.scissors = match load(dir, "scissors")?.as_slice() {
            b"" => opts.mail.scissors,
            b"t\n" => true,
            b"f\n" => false,
            _ => return Err(bad()),
        };
        let quoted = load(dir, "quoted-cr")?;
        if !quoted.is_empty() {
            opts.mail.quoted_cr = QuotedCr::parse(quoted.strip_suffix(b"\n").ok_or_else(bad)?)?;
        }
        opts.apply = decode(&load(dir, "apply-opt")?)?;
        crate::apply::validate_mail_options(ctx, &opts.apply)?;
        Ok(Some(Self { journal, versions, identity, next, last, empty_dirty, quiet: opts.quiet }))
    }
    pub(super) fn begin<H: HashKind>(
        ctx: &Context<'_>,
        refs: &dyn fori_refs::RefStore<H>,
        head: Option<Id<H>>,
        letters: &[Vec<u8>],
        opts: &Options<'_>,
        three: bool,
        original: fori_refs::Edit<'_, H>,
    ) -> Result<Self> {
        let journal = Apply::create(ctx)?;
        let identity = directory(journal.path())?;
        let mut versions = Inventory::default();
        let mut save = |name: &str, data: &[u8]| versions.save(ctx, name, data);
        for (i, letter) in letters.iter().enumerate() {
            save(&format!("{:04}", i + 1), letter)?;
        }
        save("applying", b"")?;
        save("apply-opt", &encode(&opts.apply))?;
        save("sign", flag(opts.signoff))?;
        save("utf8", flag(!opts.mail.no_convert))?;
        save("messageid", flag(opts.mail.message_id))?;
        save("keep", if opts.mail.brackets { b"b\n" } else { flag(opts.mail.keep) })?;
        save("scissors", if opts.explicit_scissors { flag(opts.mail.scissors) } else { b"" })?;
        let quoted: &[u8] = if opts.explicit_quoted {
            match opts.mail.quoted_cr {
                QuotedCr::Keep => b"nowarn\n",
                QuotedCr::Warn => b"warn\n",
                QuotedCr::Strip => b"strip\n",
            }
        } else {
            b""
        };
        save("quoted-cr", quoted)?;
        save("quiet", flag(opts.quiet))?;
        save("threeway", flag(three))?;
        save("abort-safety", tip(head).as_bytes())?;
        if head.is_none() {
            save("fori-unborn", b"t\n")?;
        }
        let last = letters.len();
        // Either client treats the counters as a live series and can abort to ORIG_HEAD.
        let check = || {
            if directory(journal.path())? != identity {
                return Err(bad());
            }
            versions.verify(journal.path(), last)
        };
        crate::effects::refs::publish_with(ctx, refs, &[original], false, check)?;
        check()?;
        versions.save(ctx, "next", b"1\n")?;
        versions.save(ctx, "last", format!("{last}\n").as_bytes())?;
        Ok(Self { journal, versions, identity, next: 1, last, empty_dirty: last == 0, quiet: opts.quiet })
    }
    pub(super) fn dirty_index(&self) -> Result<bool> {
        let dirty = self.journal.path().join("dirtyindex");
        dirty.try_exists().map_err(|e| Error::io("inspect am state", dirty, e))
    }
    pub(super) fn safe<H: HashKind>(&self, id: Option<Id<H>>) -> Result<bool> {
        Ok(!self.empty_dirty
            && !self.dirty_index()?
            && load(self.journal.path(), "abort-safety")? == tip(id).as_bytes())
    }
    /// `--skip` rewinds to whatever HEAD is now, as Git's does.
    pub(super) fn skippable(&self) -> Result<bool> {
        Ok(!self.empty_dirty && !self.dirty_index()?)
    }
    pub(super) fn unborn(&self) -> bool {
        load(self.journal.path(), "fori-unborn").is_ok_and(|marker| marker == b"t\n")
    }
    pub(super) fn raw(&self, number: usize) -> Result<Vec<u8>> {
        load(self.journal.path(), &format!("{number:04}"))
    }
    pub(super) fn final_message(&self) -> Result<Vec<u8>> {
        load(self.journal.path(), "final-commit")
    }
    pub(super) fn patch(&self) -> Result<Vec<u8>> {
        load(self.journal.path(), "patch")
    }
    pub(super) fn resume(&self, letter: &mut Letter) -> Result<()> {
        // Never source the shell script; the envelope has already been parsed.
        if load(self.journal.path(), "author-script")? != letter.script {
            return Err(Error::unsupported("edited am author"));
        }
        letter.message = self.final_message()?;
        letter.info.patch = self.patch()?;
        Ok(())
    }
    pub(super) fn position(&self) -> Result<()> {
        let dir = self.journal.path();
        if directory(dir)? != self.identity || counters(dir)? != (self.next, self.last, self.empty_dirty) {
            return Err(bad());
        }
        Ok(())
    }

    pub(super) fn bind(&mut self) -> Result<()> {
        self.position()?;
        self.versions.bind(self.journal.path(), self.last)
    }

    pub(super) fn verify(&self) -> Result<()> {
        self.position()?;
        self.versions.verify(self.journal.path(), self.last)
    }

    pub(super) fn active(&self) -> Result<()> {
        self.position()?;
        self.versions.active(self.journal.path(), self.next)
    }

    pub(super) fn edited(&mut self) -> Result<()> {
        self.versions.remember(self.journal.path(), "final-commit")
    }

    pub(super) fn merge_index(&mut self, stamp: crate::prune_packed::Stamp) -> Result<()> {
        self.versions.merged(stamp);
        self.active()
    }

    // Check just the active letter, not the whole numbered series on every prompt.
    pub(super) fn checkpoint(&self, editing: bool) -> Result<impl Eq + use<>> {
        self.position()?;
        let dir = self.journal.path();
        let stamp = |name: &str| {
            let lock = dir.join(format!("{name}.lock"));
            if !lock.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                return Err(fori_core::Reason::Locked(lock).into());
            }
            let meta = dir.join(name).symlink_metadata().map_err(|_| bad())?;
            if !meta.is_file() {
                return Err(bad());
            }
            Ok((meta.dev(), meta.ino(), meta.len(), meta.ctime(), meta.ctime_nsec()))
        };
        // An editor or applypatch-msg may replace final-commit by rename.
        let message = if editing {
            None
        } else {
            let meta = dir.symlink_metadata().map_err(|_| bad())?;
            Some((stamp("final-commit")?, meta.ctime(), meta.ctime_nsec()))
        };
        Ok((
            stamp("applying")?,
            stamp("abort-safety")?,
            stamp(&format!("{:04}", self.next))?,
            stamp("patch")?,
            stamp("author-script")?,
            message,
        ))
    }

    pub(super) fn prepare(&mut self, ctx: &Context<'_>, letter: &Letter) -> Result<()> {
        self.active()?;
        self.versions.save(ctx, "info", if letter.empty_input { b"" } else { &letter.info.metadata })?;
        self.versions.save(ctx, "msg", &letter.info.message)?;
        self.versions.save(ctx, "patch", &letter.info.patch)?;
        if letter.empty_input || letter.info.invalid_subject {
            if letter.empty_input {
                let path = self.journal.path().join("patch");
                eprintln!("error: empty patch: '{}'", path.strip_prefix(ctx.root()?).unwrap_or(&path).display());
            } else {
                eprintln!("error: {}", crate::mail::Mail::SUBJECT_ERROR);
            }
            return Err(Error::invalid("could not parse patch"));
        }
        self.versions.save(ctx, "author-script", &letter.script)?;
        self.versions.save(ctx, "final-commit", &letter.message)
    }
    pub(super) fn advance<H: HashKind>(&mut self, ctx: &Context<'_>, id: Option<Id<H>>) -> Result<()> {
        self.active()?;
        self.journal.advance()?;
        self.versions.advanced();
        self.versions.save(ctx, "abort-safety", tip(id).as_bytes())?;
        self.next = self.next.checked_add(1).ok_or_else(bad)?;
        self.versions.save(ctx, "next", format!("{}\n", self.next).as_bytes())
    }
    /// Serialize cooperating am invocations across hooks, index edits and
    /// HEAD publication. A resumed session may have advanced while its
    /// input was being checked; never apply that stale plan.
    pub(super) fn lock(ctx: &Context<'_>, prior: Option<&Self>) -> Result<fori_core::ClosedLock> {
        let guard = Apply::lock(ctx)?.close()?;
        if let Some(state) = prior {
            state.verify()?;
            state.journal.check()?;
            if state.interrupted() {
                check_incomplete(state.journal.path(), state.next, state.last, false)?;
            }
        }
        Ok(guard)
    }
    pub(super) fn finish(self) -> Result<()> {
        self.position()?;
        let dir = self.journal.path().to_owned();
        self.journal.finish(|| {
            if directory(&dir)? != self.identity {
                return Err(bad());
            }
            self.versions.verify(&dir, self.last)
        })
    }
}
