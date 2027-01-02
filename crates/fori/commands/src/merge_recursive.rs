//! Standalone strategy: install the ort result, never move HEAD or create
//! MERGE_HEAD. The historical -ours and -theirs spellings have no implicit
//! favor; only the explicit strategy options select a side.
mod automatic;
pub(crate) mod octopus;
use crate::{Context, ExitStatus, merge, output_error, ranges, revision, stage};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_diff::{
    merge::Renames,
    text::{Whitespace, merge::Favor},
};
use std::{
    env,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub(crate) fn recursive(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, Strategy::Recursive)
}
pub(crate) fn resolve(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, Strategy::Resolve)
}
pub(crate) fn subtree(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, Strategy::Subtree)
}

#[derive(PartialEq)]
enum Strategy {
    Recursive,
    Subtree,
    Resolve,
}

fn run(ctx: &mut Context<'_>, args: &[OsString], strategy: Strategy) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args, strategy),
        Format::Sha256 => execute::<Sha256>(ctx, args, strategy),
    }
}

// The read-tree based strategies never publish ort's AUTO_MERGE ref.
fn publish_clean<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    ours: fori_core::Id<H>,
    merged: &fori_diff::merge::Merged<H>,
) -> Result<bool> {
    merge::preflight::target(ctx, objects, ours, merged.root, Some(&merged.plan))?;
    merge::install(objects, &merged.plan)?;
    crate::switch::fast_forward(ctx, objects, Some(ours), merged.root, false)
}

fn local_changes(ctx: &mut Context<'_>, staged: Vec<Vec<u8>>) -> Result<ExitStatus> {
    let mut output = b"Error: Your local changes to the following files would be overwritten by merge\n".to_vec();
    for path in staged {
        if !path.iter().all(|b| matches!(b, b' '..=b'~') && !matches!(b, b'"' | b'\\')) {
            return Err(Error::unsupported("merge strategy quoted path"));
        }
        output.extend_from_slice(b"    ");
        output.extend_from_slice(&path);
        output.push(b'\n');
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(ExitStatus::Code(2))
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

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], strategy: Strategy) -> Result<ExitStatus> {
    let resolve = strategy == Strategy::Resolve;
    if resolve {
        match args {
            [base, sep, _, _] if sep == "--" && !base.as_bytes().starts_with(b"-") => (),
            [_, _, _, _, ..] if args.iter().position(|arg| arg == "--").is_some_and(|i| i > 1) => {
                return Err(Error::unsupported("multi-base merge-resolve"));
            }
            _ => return Ok(ExitStatus::Code(2)),
        }
    }
    let [before @ .., sep, left, right] = args else { return Ok(ExitStatus::Usage) };
    if sep != "--" || before.iter().any(|v| v == "--") {
        return Err(Error::invalid("not handling anything other than two heads merge."));
    }
    let mut settings = merge::settings(&ctx.repo.config)?;
    if resolve {
        settings.renames = None;
    }
    let renames = settings.renames.unwrap_or_default();
    let mut shift = (strategy == Strategy::Subtree).then_some(b"".as_slice());
    let mut bases = Vec::new();
    for arg in before {
        match arg.as_bytes() {
            b"--ours" => settings.favor = Favor::Ours,
            b"--theirs" => settings.favor = Favor::Theirs,
            b"--no-renames" => settings.renames = None,
            b"--find-renames" => settings.renames = Some(renames),
            a if let Some(score) =
                a.strip_prefix(b"--find-renames=").or_else(|| a.strip_prefix(b"--rename-threshold=")) =>
            {
                settings.renames = Some(Renames {
                    minimum: crate::diff_tree::options::score(score, "invalid rename threshold")?,
                    ..renames
                });
            }
            b"--ignore-space-change" => settings.whitespace = Whitespace::IgnoreChange,
            b"--ignore-all-space" => settings.whitespace = Whitespace::IgnoreAll,
            b"--ignore-space-at-eol" => settings.whitespace = Whitespace::IgnoreSpaceAtEol,
            b"--ignore-cr-at-eol" => settings.whitespace = Whitespace::IgnoreCrAtEol,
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
        // git-merge-resolve checks the index against HEAD before reading either argument.
        if resolve {
            let objects = ctx.objects::<H>()?;
            let head = ranges::commit(ctx, &objects, b"HEAD")?;
            let tree = revision::tree(&objects, head, &mut Vec::new())?;
            let paths = fori_diff::merge::staged_paths(&stage::Store(&objects), tree, &snapshot.index)?;
            return local_changes(ctx, paths);
        }
        return Err(Error::invalid("Merging is not possible because you have unmerged files."));
    }
    let objects = ctx.objects::<H>()?;
    // A single explicit base needs no ancestry walk. Root replay can pass
    // the empty tree as either the base (pick) or the other head (revert).
    let input = |name: &[u8]| {
        if bases.len() == 1 && !name.starts_with(b":/") {
            Ok(revision::resolve_in(ctx, &[name, b"^{}"].concat(), &objects)?.id)
        } else {
            ranges::commit(ctx, &objects, name)
        }
    };
    let heads = [ranges::commit(ctx, &objects, left.as_bytes())?, input(right.as_bytes())?];
    let [a, b] = heads;
    let ours = revision::tree(&objects, a, &mut Vec::new())?;
    let left = label(left.as_bytes(), a.hex().as_str().len());
    let right = label(right.as_bytes(), b.hex().as_str().len());
    let mut output = Vec::new();
    if resolve && revision::head::<H>(&ctx.repo.layout)?.id != Some(a) {
        return Err(Error::unsupported("merge-resolve with a different first head"));
    }
    if !resolve && verbosity >= 3 {
        output.extend_from_slice(b"Merging ");
        output.extend_from_slice(&left);
        output.extend_from_slice(b" with ");
        output.extend_from_slice(&right);
        output.push(b'\n');
    }
    let staged = fori_diff::merge::staged_paths(&stage::Store(&objects), ours, &snapshot.index)?;
    if !staged.is_empty() {
        if resolve {
            return local_changes(ctx, staged);
        }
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
        bases.iter().copied().map(input).collect::<Result<Vec<_>>>()?
    };
    if verbosity == 5 && ids.len() > 1 {
        return Err(Error::unsupported("verbose recursive base messages"));
    }
    let ancestor = ids.first().copied();
    let (merged, base) = merge::integrate(ctx, &objects, merge::Input::Resolved(heads, ids), &opts)?;
    if resolve {
        // Only the clean subset has the same worktree and stage layout as
        // read-tree --aggressive followed by merge-index -o.
        if !merged.plan.clean() || merged.plan.messages.iter().any(|m| m.kind != fori_diff::merge::Kind::AutoMerging) {
            return Err(Error::unsupported("merge-resolve conflict or special path"));
        }
        output.extend_from_slice(b"Trying simple merge.\n");
        if !merged.plan.messages.is_empty() {
            output.extend_from_slice(b"Simple merge failed, trying Automatic merge.\n");
        }
    }
    if resolve || verbosity != 0 {
        merge::display(&mut output, &merged.plan, [&left, &right], false)?;
    }
    let clean = merged.plan.clean();
    let applied = if resolve && !merged.plan.messages.is_empty() {
        let id = ancestor.ok_or_else(|| Error::invalid("missing merge base"))?;
        let mut buf = Vec::new();
        let trees = [revision::tree(&objects, id, &mut buf)?, ours, revision::tree(&objects, b, &mut buf)?];
        automatic::apply(ctx, &objects, trees, merged)?
    } else if resolve {
        publish_clean(ctx, &objects, ours, &merged)?
    } else {
        merge::checkout::publish(ctx, &objects, ours, &merged, [&base, &left, &right])?
    };
    if !applied {
        return Ok(if resolve { ExitStatus::Code(2) } else { ExitStatus::Fatal });
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(if clean { ExitStatus::Success } else { ExitStatus::Failure })
}
