use crate::{Context, ExitStatus, revision};
use fori_core::{Error, FileMode, Format, HashKind, ObjectKind, Result, Sha1, Sha256, TempFile};
use std::{
    ffi::OsString,
    hash::{BuildHasher, RandomState},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [name] = args else { return Ok(ExitStatus::Usage) };
    match ctx.repo.layout.format {
        Format::Sha1 => unpack::<Sha1>(ctx, name.as_bytes()),
        Format::Sha256 => unpack::<Sha256>(ctx, name.as_bytes()),
    }
}

fn unpack<H: HashKind>(ctx: &mut Context<'_>, name: &[u8]) -> Result<ExitStatus> {
    let id = revision::resolve::<H>(ctx, name)?.id;
    let objects = ctx.objects::<H>()?;
    if objects.header(&id)?.0 != ObjectKind::Blob {
        return Err(Error::invalid(format!("unable to read blob object {id}")));
    }
    let dir = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd);
    let mut tmp = TempFile::new(dir, FileMode::Private)?;
    if objects.stream(&id, &mut tmp)? != ObjectKind::Blob {
        return Err(Error::corrupt("blob changed while unpacking"));
    }
    // Publication must never replace a file already in the worktree.
    let name = temporary_name()?;
    tmp.persist_new(&dir.join(&name))?;
    ctx.line(name.as_bytes())?;
    Ok(ExitStatus::Success)
}

pub(super) fn temporary_name() -> Result<String> {
    let suffix = RandomState::new().hash_one(()) % 36u64.pow(6);
    let mut name = String::from(".merge_file_");
    let mut digits = suffix;
    for _ in 0..6 {
        let digit = u32::try_from(digits % 36)
            .ok()
            .and_then(|v| char::from_digit(v, 36))
            .ok_or_else(|| Error::invalid("temporary filename"))?;
        name.push(digit);
        digits /= 36;
    }
    Ok(name)
}
