use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_refs::RefName;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Many,
    Octopus,
    Independent,
    Ancestor,
    Fork,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut mode = Mode::Many;
    let mut all = false;
    let mut names = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        let next = match arg {
            b"--" | b"--end-of-options" => {
                names.extend(args);
                break;
            }
            b"--all" | b"-a" => {
                all = true;
                continue;
            }
            b"--no-all" => {
                all = false;
                continue;
            }
            b"--octopus" => Mode::Octopus,
            b"--independent" => Mode::Independent,
            b"--is-ancestor" => Mode::Ancestor,
            b"--fork-point" => Mode::Fork,
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("merge-base option")),
            _ => {
                names.push(arg);
                continue;
            }
        };
        if mode != Mode::Many && next != mode {
            let name = |mode| match mode {
                Mode::Octopus => "--octopus",
                Mode::Independent => "--independent",
                Mode::Ancestor => "--is-ancestor",
                Mode::Fork => "--fork-point",
                Mode::Many => "--all",
            };
            eprintln!("error: options '{}' and '{}' cannot be used together", name(next), name(mode));
            return Ok(ExitStatus::Usage);
        }
        mode = next;
    }
    match (mode, names.len()) {
        (Mode::Many | Mode::Ancestor, 0..=1) | (Mode::Fork, 0 | 3..) => return crate::help::usage_error(b"merge-base"),
        (Mode::Ancestor, _) if all => {
            return Err(Error::invalid("options '--is-ancestor' and '--all' cannot be used together"));
        }
        (Mode::Ancestor, n) if n != 2 => return Err(Error::invalid("--is-ancestor takes exactly two commits")),
        (Mode::Independent, _) if all => {
            return Err(Error::invalid("options '--independent' and '--all' cannot be used together"));
        }
        (Mode::Octopus | Mode::Independent, 0) => return Ok(ExitStatus::Failure),
        _ => {}
    }
    match ctx.repo.layout.format {
        Format::Sha1 => find::<Sha1>(ctx, mode, all, &names),
        Format::Sha256 => find::<Sha256>(ctx, mode, all, &names),
    }
}

fn find<H: HashKind>(ctx: &mut Context<'_>, mode: Mode, all: bool, names: &[&[u8]]) -> Result<ExitStatus> {
    let store = ctx.display_objects::<H>()?;
    let mut history = ranges::display_history(ctx, &store)?;
    if mode == Mode::Fork {
        let Some((&name, rest)) = names.split_first() else { return Ok(ExitStatus::Usage) };
        let not_ref = || Error::invalid(format!("No such ref: '{}'", String::from_utf8_lossy(name)));
        let reference = revision::resolve::<H>(ctx, name)
            .map_err(|error| if revision::is_missing(&error) { not_ref() } else { error })?;
        let full = reference.name.ok_or_else(not_ref)?;
        let log = match revision::refs::<H>(&ctx.repo.layout)?.reflog(RefName::new(&full)?) {
            Ok(log) => Some(log),
            Err(e) if e.is_not_found() => None,
            Err(e) => return Err(e),
        };
        let mut candidates = Vec::new();
        for (i, entry) in log.iter().flat_map(|log| log.entries()).enumerate() {
            for id in (i == 0).then_some(entry.old).into_iter().chain([entry.new]) {
                if !id.is_null() && matches!(store.header(&id), Ok((ObjectKind::Commit, _))) {
                    candidates.push(id);
                }
            }
        }
        let target = rest.first().copied().unwrap_or(b"HEAD");
        let tip = ranges::commit(ctx, &store, target).map_err(|error| {
            if revision::is_missing(&error) {
                Error::invalid(format!("Not a valid object name: '{}'", String::from_utf8_lossy(target)))
            } else {
                error
            }
        })?;
        let Some(id) = history.fork_point(tip, reference.id, &candidates)? else { return Ok(ExitStatus::Failure) };
        ctx.line(id.hex().as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    let tips = names
        .iter()
        .map(|name| {
            ranges::display_tip(ctx, &store, &mut history, name).map_err(|error| revision::invalid_object(name, error))
        })
        .collect::<Result<Vec<_>>>()?;
    let Some((&first, rest)) = tips.split_first() else { return Ok(ExitStatus::Usage) };
    let bases = match mode {
        Mode::Octopus => history.octopus(&tips)?,
        Mode::Independent => {
            // Child-first even with clock skew; print surviving tips in argument order.
            let options =
                fori_history::Options { order: fori_history::Order::Topo, maximal_only: true, ..Default::default() };
            let mut roots = history.walk(&tips, options)?.collect::<Result<std::collections::HashSet<_>>>()?;
            for id in tips.iter().filter(|id| roots.remove(*id)) {
                ctx.line(id.hex().as_bytes())?;
            }
            return Ok(ExitStatus::Success);
        }
        Mode::Ancestor => {
            let Some(&tip) = rest.first() else { return Ok(ExitStatus::Usage) };
            return Ok(if history.is_ancestor_for_display(first, tip)? {
                ExitStatus::Success
            } else {
                ExitStatus::Failure
            });
        }
        _ if !all => {
            let Some(id) = history.first_merge_base(first, rest)? else { return Ok(ExitStatus::Failure) };
            ctx.line(id.hex().as_bytes())?;
            return Ok(ExitStatus::Success);
        }
        _ => history.merge_bases(first, rest)?,
    };
    if bases.is_empty() {
        return Ok(ExitStatus::Failure);
    }
    for id in bases {
        ctx.line(id.hex().as_bytes())?;
        if !all {
            break;
        }
    }
    Ok(ExitStatus::Success)
}
