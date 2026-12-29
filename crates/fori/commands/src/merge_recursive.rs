//! Standalone strategy: install the ort result, never move HEAD or create
//! MERGE_HEAD. The historical -ours and -theirs spellings have no implicit
//! favor; only the explicit strategy options select a side.
use crate::{Context, ExitStatus, merge, output_error, ranges, revision, stage};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_diff::text::merge::Favor;
use std::{
    env,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub(crate) fn recursive(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, false)
}
pub(crate) fn subtree(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, true)
}

fn run(ctx: &mut Context<'_>, args: &[OsString], subtree: bool) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args, subtree),
        Format::Sha256 => execute::<Sha256>(ctx, args, subtree),
    }
}

fn label(name: &[u8], width: usize) -> Vec<u8> {
    if name.len() == width
        && name.iter().all(u8::is_ascii_hexdigit)
        && let Some(value) = env::var_os(OsString::from_vec([b"GITHEAD_".as_slice(), name].concat()))
    {
        return value.into_vec();
    }
    name.to_vec()
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], subtree: bool) -> Result<ExitStatus> {
    let [before @ .., sep, left, right] = args else { return Ok(ExitStatus::Usage) };
    if sep != "--" || before.iter().any(|v| v == "--") {
        return Err(Error::invalid("not handling anything other than two heads merge."));
    }
    let mut settings = merge::settings(&ctx.repo.config)?;
    let mut shift = subtree.then_some(b"".as_slice());
    let mut bases = Vec::new();
    for arg in before {
        match arg.as_bytes() {
            b"--ours" => settings.favor = Favor::Ours,
            b"--theirs" => settings.favor = Favor::Theirs,
            b"--no-renames" => settings.renames = None,
            b"--subtree" => shift = Some(b""),
            a if a.starts_with(b"--subtree=") => shift = a.strip_prefix(b"--subtree="),
            a if a.starts_with(b"--") => return Err(Error::unsupported("merge-recursive strategy option")),
            a => bases.push(a),
        }
    }
    if bases.len() > 20 {
        return Err(Error::unsupported("more than 20 merge bases"));
    }
    let verbosity = match env::var("GIT_MERGE_VERBOSITY") {
        Ok(v) => v.parse::<i64>().map_err(|_| Error::invalid("invalid merge verbosity"))?,
        Err(_) => ctx.repo.config.integer("merge.verbosity", 2)?,
    };
    if !(0..=5).contains(&verbosity) {
        return Err(Error::invalid("invalid merge verbosity"));
    }
    let snapshot = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    merge::preflight::index(ctx, &snapshot.index)?;
    if snapshot.index.conflicts().len() > 0 {
        return Err(Error::invalid("Merging is not possible because you have unmerged files."));
    }
    let objects = ctx.objects::<H>()?;
    let heads = [ranges::commit(ctx, &objects, left.as_bytes())?, ranges::commit(ctx, &objects, right.as_bytes())?];
    let [a, b] = heads;
    let ours = revision::tree(&objects, a, &mut Vec::new())?;
    let left = label(left.as_bytes(), a.hex().as_str().len());
    let right = label(right.as_bytes(), b.hex().as_str().len());
    let mut output = Vec::new();
    if verbosity >= 3 {
        output.extend_from_slice(b"Merging ");
        output.extend_from_slice(&left);
        output.extend_from_slice(b" with ");
        output.extend_from_slice(&right);
        output.push(b'\n');
    }
    let staged = fori_diff::merge::staged_paths(&stage::Store(&objects), ours, &snapshot.index)?;
    if !staged.is_empty() {
        ctx.out.write_all(&output).map_err(output_error)?;
        eprintln!(
            "error: Your local changes to the following files would be overwritten by merge:\n  {}",
            String::from_utf8_lossy(&staged.join(&b' '))
        );
        return Ok(ExitStatus::Fatal);
    }
    let opts = fori_diff::merge::Options { labels: [b"", &left, &right], subtree: shift, ..settings };
    let ids = if bases.is_empty() {
        ranges::history(ctx, &objects)?.merge_bases(a, &[b])?
    } else {
        bases.iter().map(|name| ranges::commit(ctx, &objects, name)).collect::<Result<Vec<_>>>()?
    };
    if verbosity == 5 && ids.len() > 1 {
        return Err(Error::unsupported("verbose recursive base messages"));
    }
    let (merged, base) = merge::integrate(ctx, &objects, merge::Input::Resolved(heads, ids), &opts)?;
    if verbosity != 0 {
        merge::display(&mut output, &merged.plan, [&left, &right], false)?;
    }
    if !merge::checkout::publish(ctx, &objects, ours, &merged, [&base, &left, &right])? {
        return Ok(ExitStatus::Fatal);
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(if merged.plan.clean() { ExitStatus::Success } else { ExitStatus::Failure })
}
