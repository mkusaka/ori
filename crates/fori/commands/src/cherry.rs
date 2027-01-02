use crate::{Context, ExitStatus, patch_id::Upstream, ranges, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Options, Page};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut verbose = false;
    let mut width = Some(0);
    let mut names = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                names.extend(args);
                break;
            }
            b"-v" | b"--verbose" => verbose = true,
            b"--no-verbose" => verbose = false,
            b"--abbrev" => width = None,
            b"--no-abbrev" => width = Some(0),
            _ if let Some(value) = arg.strip_prefix(b"--abbrev=") => width = Some(revision::number(value)?),
            [b'-', b'-', option @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"cherry");
            }
            [b'-', option, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"cherry");
            }
            _ => names.push(arg),
        }
    }
    if names.len() > 3 {
        names.clear();
    }
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, &names, verbose, width),
        Format::Sha256 => compare::<Sha256>(ctx, &names, verbose, width),
    }
}
fn compare<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    verbose: bool,
    width: Option<usize>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let commit = |name: &[u8]| {
        ranges::commit(ctx, &store, name).map_err(|err| {
            if revision::unresolved_operand(&err)
                || matches!(err.reason(), fori_core::Reason::Invalid(msg) if msg == "expected commit")
            {
                Error::invalid(format!("unknown commit {}", String::from_utf8_lossy(name)))
            } else {
                err
            }
        })
    };
    let prior = if names.is_empty() {
        match ranges::commit(ctx, &store, b"@{upstream}") {
            Ok(id) => Some(id),
            Err(err) if crate::rev_parse::mark_failure(&err) || revision::is_missing(&err) => {
                eprintln!("Could not find a tracked remote branch, please specify <upstream> manually.");
                return crate::help::usage_error(b"cherry");
            }
            Err(err) => return Err(err),
        }
    } else {
        None
    };
    let head = commit(names.get(1).copied().unwrap_or(b"HEAD"))?;
    let upstream = match prior {
        Some(id) => id,
        None => commit(names[0])?,
    };
    if head == upstream {
        return Ok(ExitStatus::Success);
    }
    let mut excluded = vec![upstream];
    if let Some(limit) = names.get(2) {
        excluded.push(commit(limit)?);
    }
    let minimum = match width {
        None => revision::minimum(&ctx.repo.config, &store)?,
        Some(0) => 2 * H::LEN,
        Some(n) => n.max(4).min(2 * H::LEN),
    };
    let mut history = ranges::history(ctx, &store)?;
    let mut patches = Upstream::collect(&store, &mut history, upstream, head)?;
    let refreshed;
    let store = if crate::submodule::children::partial(&ctx.repo) {
        let ids = patches.cherry_blobs(&store, &mut history, head, &excluded)?;
        if crate::transfer::promisor::ensure(ctx, &store, ids)? {
            refreshed = ctx.objects::<H>()?;
            &refreshed
        } else {
            &store
        }
    } else {
        &store
    };
    let mut page = Page::default();
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let utf8 = crate::log::Encoding::parse(b"UTF-8")?;
    let mut converted = Vec::new();
    let mut opts = Options { reverse: true, ..Default::default() };
    opts.parents.max = Some(1);
    let mut walk = history.excluding(&[head], &excluded, opts)?;
    let need = if verbose { Need::Bodies } else { Need::Ids };
    while walk.read_page(need, 256, &mut page)? {
        let bodies = page.bodies().map(|(_, raw)| raw).map(Some).chain(std::iter::repeat(None));
        for (&id, raw) in page.ids().iter().zip(bodies) {
            let sign = if patches.contains_commit(store, &mut walk, id, &mut buf)? { b'-' } else { b'+' };
            out.extend_from_slice(&[sign, b' ']);
            let hex = id.hex();
            if minimum >= 2 * H::LEN {
                out.extend_from_slice(hex.as_bytes());
            } else {
                out.extend_from_slice(revision::abbreviated(store, id, &hex, minimum)?);
            }
            if let Some(raw) = raw {
                let commit = walk.display_commit(id, raw)?;
                let raw = utf8.convert(commit.encoding(), raw, &mut converted)?;
                let commit = Commit::<H>::parse(raw)?;
                out.push(b' ');
                for (n, line) in commit
                    .message()
                    .split(|&b| b == b'\n')
                    .skip_while(|s| s.trim_ascii().is_empty())
                    .take_while(|s| !s.trim_ascii().is_empty())
                    .enumerate()
                {
                    if n != 0 {
                        out.push(b' ');
                    }
                    out.extend_from_slice(line.trim_ascii_end());
                }
            }
            out.push(b'\n');
        }
    }
    ctx.out.write_all(&out).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}
