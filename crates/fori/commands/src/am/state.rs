use super::{Letter, Options};
use crate::Context;
use crate::effects::sequence::Apply;
use crate::mail::QuotedCr;
use fori_core::{Error, HashKind, Id, Result};
use std::path::Path;
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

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
}
impl State {
    pub(super) fn find(ctx: &Context<'_>, opts: &mut Options<'_>, quit: bool) -> Result<Option<Self>> {
        let journal = Apply::at(ctx);
        let dir = journal.path();
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() => (),
            _ => return Err(bad()),
        }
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
        let number = |field| crate::revision::number(load(dir, field)?.trim_ascii());
        let next = number("next")?;
        let last = number("last")?;
        // The last advance is durable before journal retirement. Only --quit may retire that state.
        if next == 0 || last == 0 || last > super::MAX_LETTERS || next > last + usize::from(quit) {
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
        Ok(Some(Self { journal, next, last, quiet: opts.quiet }))
    }
    pub(super) fn begin<H: HashKind>(
        ctx: &Context<'_>,
        refs: &dyn fori_refs::RefStore<H>,
        head: Option<Id<H>>,
        letters: &[Vec<u8>],
        opts: &Options<'_>,
        three: bool,
    ) -> Result<Self> {
        let journal = Apply::create(ctx)?;
        for (i, letter) in letters.iter().enumerate() {
            Apply::save(ctx, &format!("{:04}", i + 1), letter)?;
        }
        Apply::save(ctx, "applying", b"")?;
        Apply::save(ctx, "apply-opt", &encode(&opts.apply))?;
        Apply::save(ctx, "sign", flag(opts.signoff))?;
        Apply::save(ctx, "utf8", flag(!opts.mail.no_convert))?;
        Apply::save(ctx, "messageid", flag(opts.mail.message_id))?;
        Apply::save(ctx, "keep", if opts.mail.brackets { b"b\n" } else { flag(opts.mail.keep) })?;
        Apply::save(ctx, "scissors", if opts.explicit_scissors { flag(opts.mail.scissors) } else { b"" })?;
        let quoted: &[u8] = if opts.explicit_quoted {
            match opts.mail.quoted_cr {
                QuotedCr::Keep => b"nowarn\n",
                QuotedCr::Warn => b"warn\n",
                QuotedCr::Strip => b"strip\n",
            }
        } else {
            b""
        };
        Apply::save(ctx, "quoted-cr", quoted)?;
        Apply::save(ctx, "quiet", flag(opts.quiet))?;
        Apply::save(ctx, "threeway", flag(three))?;
        Apply::save(ctx, "abort-safety", tip(head).as_bytes())?;
        if head.is_none() {
            Apply::save(ctx, "fori-unborn", b"t\n")?;
        }
        // Either client treats the counters as a live series and can abort to ORIG_HEAD.
        crate::effects::sequence::operation_head(ctx, refs, b"ORIG_HEAD", head)?;
        let last = letters.len();
        Apply::save(ctx, "next", b"1\n")?;
        Apply::save(ctx, "last", format!("{last}\n").as_bytes())?;
        Ok(Self { journal, next: 1, last, quiet: opts.quiet })
    }
    pub(super) fn dirty_index(&self) -> Result<bool> {
        let dirty = self.journal.path().join("dirtyindex");
        dirty.try_exists().map_err(|e| Error::io("inspect am state", dirty, e))
    }
    pub(super) fn safe<H: HashKind>(&self, id: Option<Id<H>>) -> Result<bool> {
        Ok(!self.dirty_index()? && load(self.journal.path(), "abort-safety")? == tip(id).as_bytes())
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
    pub(super) fn prepare(&self, ctx: &Context<'_>, letter: &Letter) -> Result<()> {
        Apply::save(ctx, "info", &letter.info.metadata)?;
        Apply::save(ctx, "msg", &letter.info.message)?;
        Apply::save(ctx, "patch", &letter.info.patch)?;
        if letter.info.invalid_subject {
            eprintln!("error: {}", crate::mail::Mail::SUBJECT_ERROR);
            return Err(Error::invalid("could not parse patch"));
        }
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
    pub(super) fn lock(ctx: &Context<'_>, prior: Option<&Self>) -> Result<fori_core::ClosedLock> {
        let guard = Apply::lock(ctx)?.close()?;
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
