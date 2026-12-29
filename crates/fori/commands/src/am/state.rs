use super::Letter;
use crate::Context;
use fori_core::{Error, HashKind, Id, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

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
fn save(ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let path = ctx.repo.layout.git_dir.join("rebase-apply").join(name);
    let mut file = fori_core::Lock::take(&path, 0o666)?;
    file.write_all(data).map_err(|e| Error::io("write am state", &path, e))?;
    file.commit()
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
    dir: PathBuf,
    pub next: usize,
    pub last: usize,
    pub quiet: bool,
    pub three: bool,
}
impl State {
    pub(super) fn find(ctx: &Context<'_>) -> Result<Option<Self>> {
        let dir = ctx.repo.layout.git_dir.join("rebase-apply");
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() => (),
            _ => return Err(bad()),
        }
        for &(name, value) in DEFAULTS {
            if load(&dir, name)? != value {
                return Err(Error::unsupported("other am state options"));
            }
        }
        let number = |field| crate::revision::number(load(&dir, field)?.trim_ascii());
        let next = number("next")?;
        let last = number("last")?;
        if next == 0 || next > last || last > super::MAX_LETTERS {
            return Err(bad());
        }
        let flag = |name| match load(&dir, name)?.as_slice() {
            b"t\n" => Ok(true),
            b"f\n" => Ok(false),
            _ => Err(bad()),
        };
        let quiet = flag("quiet")?;
        let three = flag("threeway")?;
        Ok(Some(Self { dir, next, last, quiet, three }))
    }
    pub(super) fn begin<H: HashKind>(
        ctx: &Context<'_>,
        head: Option<Id<H>>,
        letters: &[Letter],
        quiet: bool,
        three: bool,
    ) -> Result<Self> {
        let dir = ctx.repo.layout.git_dir.join("rebase-apply");
        fs::create_dir(&dir).map_err(|e| Error::io("begin am", &dir, e))?;
        for (i, letter) in letters.iter().enumerate() {
            save(ctx, &format!("{:04}", i + 1), &letter.raw)?;
        }
        for &(name, value) in DEFAULTS {
            save(ctx, name, value)?;
        }
        save(ctx, "quiet", if quiet { b"t\n" } else { b"f\n" })?;
        save(ctx, "threeway", if three { b"t\n" } else { b"f\n" })?;
        save(ctx, "abort-safety", tip(head).as_bytes())?;
        if head.is_none() {
            save(ctx, "fori-unborn", b"t\n")?;
        }
        let last = letters.len();
        save(ctx, "next", b"1\n")?;
        save(ctx, "last", format!("{last}\n").as_bytes())?;
        Ok(Self { dir, next: 1, last, quiet, three })
    }
    pub(super) fn safe<H: HashKind>(&self, id: Option<Id<H>>) -> Result<bool> {
        let dirty = self.dir.join("dirtyindex");
        if dirty.try_exists().map_err(|e| Error::io("inspect am state", dirty, e))? {
            return Ok(false);
        }
        Ok(load(&self.dir, "abort-safety")? == tip(id).as_bytes())
    }
    pub(super) fn unborn(&self) -> bool {
        load(&self.dir, "fori-unborn").is_ok_and(|marker| marker == b"t\n")
    }
    pub(super) fn raw(&self, number: usize) -> Result<Vec<u8>> {
        load(&self.dir, &format!("{number:04}"))
    }
    pub(super) fn final_message(&self) -> Result<Vec<u8>> {
        load(&self.dir, "final-commit")
    }
    pub(super) fn patch(&self) -> Result<Vec<u8>> {
        load(&self.dir, "patch")
    }
    pub(super) fn resume(&self, letter: &mut Letter) -> Result<()> {
        // Never source the shell script; the envelope has already been parsed.
        if load(&self.dir, "author-script")? != letter.script {
            return Err(Error::unsupported("edited am author"));
        }
        letter.message = load(&self.dir, "final-commit")?;
        Ok(())
    }
    pub(super) fn prepare(&self, ctx: &Context<'_>, letter: &Letter) -> Result<()> {
        save(ctx, "info", &letter.info.metadata)?;
        save(ctx, "msg", &letter.info.message)?;
        save(ctx, "patch", &letter.info.patch)?;
        save(ctx, "author-script", &letter.script)?;
        save(ctx, "final-commit", &letter.message)
    }
    pub(super) fn advance<H: HashKind>(&mut self, ctx: &Context<'_>, id: Option<Id<H>>) -> Result<()> {
        for name in ["author-script", "final-commit"] {
            let path = self.dir.join(name);
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("remove am state", path, e)),
            }
        }
        save(ctx, "abort-safety", tip(id).as_bytes())?;
        self.next = self.next.checked_add(1).ok_or_else(bad)?;
        save(ctx, "next", format!("{}\n", self.next).as_bytes())
    }
    fn journal(&self) -> Result<Vec<PathBuf>> {
        let inspect = |e| Error::io("inspect am journal", &self.dir, e);
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(inspect)? {
            let entry = entry.map_err(inspect)?;
            let path = entry.path();
            if entry.file_name().as_encoded_bytes().ends_with(b".lock") {
                return Err(fori_core::Reason::Locked(path).into());
            }
            if !entry.file_type().map_err(inspect)?.is_file() {
                return Err(bad());
            }
            files.push(path);
        }
        Ok(files)
    }
    /// Serialize cooperating am invocations across hooks, index edits and
    /// HEAD publication. A resumed session may have advanced while its
    /// input was being checked; never apply that stale plan.
    pub(super) fn lock(ctx: &Context<'_>, prior: Option<&Self>) -> Result<fori_core::Lock> {
        let guard = fori_core::Lock::take(&ctx.repo.layout.git_dir.join("rebase-apply"), 0o666)?;
        if let Some(state) = prior {
            state.journal()?;
            if load(&state.dir, "next")?.trim_ascii() != state.next.to_string().as_bytes() {
                return Err(bad());
            }
        }
        Ok(guard)
    }
    pub(super) fn finish(self) -> Result<()> {
        // Never recursively remove a peer's lock, including a new file
        // created after this snapshot. A nonempty directory is an error.
        for path in self.journal()? {
            fs::remove_file(&path).map_err(|e| Error::io("remove am state", path, e))?;
        }
        fs::remove_dir(&self.dir).map_err(|e| Error::io("finish am", self.dir, e))
    }
}
