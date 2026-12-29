use super::Letter;
use crate::Context;
use crate::effects::sequence::Apply;
use fori_core::{Error, HashKind, Id, Result};
use std::path::Path;

const DEFAULTS: &[(&str, &[u8])] = &[
    ("apply-opt", b""),
    ("applying", b""),
    ("keep", b"f\n"),
    ("messageid", b"f\n"),
    ("quoted-cr", b""),
    ("scissors", b""),
    ("sign", b"f\n"),
    ("utf8", b"t\n"),
];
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
        "patch" | "final-commit" | "author-script" => super::MAIL_BYTES,
        _ if name.as_bytes().iter().all(u8::is_ascii_digit) => super::MAIL_BYTES,
        _ => 4096,
    };
    crate::bounded::Budget::new(limit).file(&path)
}
fn tip<H: HashKind>(id: Option<Id<H>>) -> String {
    id.map_or_else(String::new, |id| format!("{id}\n"))
}
pub(super) struct State {
    journal: Apply,
    pub next: usize,
    pub last: usize,
    pub quiet: bool,
    pub three: bool,
}
impl State {
    pub(super) fn find(ctx: &Context<'_>, abort: bool) -> Result<Option<Self>> {
        let journal = Apply::at(ctx);
        let dir = journal.path();
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() => (),
            _ => return Err(bad()),
        }
        for &(name, value) in DEFAULTS {
            let saved = load(dir, name)?;
            // Keeping the subject affects mail parsing, never abort's restoration.
            if saved != value && !(abort && name == "keep" && saved == b"t\n") {
                return Err(Error::unsupported("other am state options"));
            }
        }
        let number = |field| crate::revision::number(load(dir, field)?.trim_ascii());
        let next = number("next")?;
        let last = number("last")?;
        if next == 0 || next > last || last > super::MAX_LETTERS {
            return Err(bad());
        }
        let flag = |name| match load(dir, name)?.as_slice() {
            b"t\n" => Ok(true),
            b"f\n" => Ok(false),
            _ => Err(bad()),
        };
        let quiet = flag("quiet")?;
        let three = flag("threeway")?;
        Ok(Some(Self { journal, next, last, quiet, three }))
    }
    pub(super) fn begin<H: HashKind>(
        ctx: &Context<'_>,
        head: Option<Id<H>>,
        letters: &[Letter],
        quiet: bool,
        three: bool,
    ) -> Result<Self> {
        let journal = Apply::create(ctx)?;
        for (i, letter) in letters.iter().enumerate() {
            Apply::save(ctx, &format!("{:04}", i + 1), &letter.raw)?;
        }
        for &(name, value) in DEFAULTS {
            Apply::save(ctx, name, value)?;
        }
        Apply::save(ctx, "quiet", if quiet { b"t\n" } else { b"f\n" })?;
        Apply::save(ctx, "threeway", if three { b"t\n" } else { b"f\n" })?;
        Apply::save(ctx, "abort-safety", tip(head).as_bytes())?;
        if head.is_none() {
            Apply::save(ctx, "fori-unborn", b"t\n")?;
        }
        let last = letters.len();
        Apply::save(ctx, "next", b"1\n")?;
        Apply::save(ctx, "last", format!("{last}\n").as_bytes())?;
        Ok(Self { journal, next: 1, last, quiet, three })
    }
    pub(super) fn safe<H: HashKind>(&self, id: Option<Id<H>>) -> Result<bool> {
        let dirty = self.journal.path().join("dirtyindex");
        if dirty.try_exists().map_err(|e| Error::io("inspect am state", dirty, e))? {
            return Ok(false);
        }
        Ok(load(self.journal.path(), "abort-safety")? == tip(id).as_bytes())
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
        letter.message = load(self.journal.path(), "final-commit")?;
        Ok(())
    }
    pub(super) fn prepare(&self, ctx: &Context<'_>, letter: &Letter) -> Result<()> {
        Apply::save(ctx, "info", &letter.info.metadata)?;
        Apply::save(ctx, "msg", &letter.info.message)?;
        Apply::save(ctx, "patch", &letter.info.patch)?;
        Apply::save(ctx, "author-script", &letter.script)?;
        Apply::save(ctx, "final-commit", &letter.message)
    }
    pub(super) fn advance<H: HashKind>(&mut self, ctx: &Context<'_>, id: Option<Id<H>>) -> Result<()> {
        self.journal.advance()?;
        Apply::save(ctx, "abort-safety", tip(id).as_bytes())?;
        self.next = self.next.checked_add(1).ok_or_else(bad)?;
        Apply::save(ctx, "next", format!("{}\n", self.next).as_bytes())
    }
    /// Serialize cooperating am invocations across hooks, index edits and
    /// HEAD publication. A resumed session may have advanced while its
    /// input was being checked; never apply that stale plan.
    pub(super) fn lock(ctx: &Context<'_>, prior: Option<&Self>) -> Result<fori_core::Lock> {
        let guard = Apply::lock(ctx)?;
        if let Some(state) = prior {
            state.journal.check()?;
            if load(state.journal.path(), "next")?.trim_ascii() != state.next.to_string().as_bytes() {
                return Err(bad());
            }
        }
        Ok(guard)
    }
    pub(super) fn finish(self) -> Result<()> {
        self.journal.finish()
    }
}
