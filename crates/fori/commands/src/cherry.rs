use crate::{Context, ExitStatus, patch_id::Fingerprints, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Options, Page};
use std::{collections::HashMap, ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut verbose = false;
    let mut width = Some(0);
    let mut names = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                names.extend(args);
                break;
            }
            b"-v" | b"--verbose" => verbose = true,
            b"--no-verbose" => verbose = false,
            b"--abbrev" => width = None,
            b"--no-abbrev" => width = Some(0),
            _ if let Some(value) = arg.strip_prefix(b"--abbrev=") => width = Some(revision::number(value)?),
            [b'-', ..] => return Ok(ExitStatus::Usage),
            _ => names.push(arg),
        }
    }
    if names.len() > 3 {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, &names, verbose, width),
        Format::Sha256 => compare::<Sha256>(ctx, &names, verbose, width),
    }
}
struct Candidate<H: HashKind> {
    base: Option<Id<H>>,
    tree: Id<H>,
    digest: Option<Id<H>>,
}
fn compare<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    verbose: bool,
    width: Option<usize>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let head = ranges::commit(ctx, &store, names.get(1).copied().unwrap_or(b"HEAD"))?;
    let upstream = ranges::commit(ctx, &store, names.first().copied().unwrap_or(b"@{upstream}"))?;
    if head == upstream {
        return Ok(ExitStatus::Success);
    }
    let mut excluded = vec![upstream];
    if let Some(limit) = names.get(2) {
        excluded.push(ranges::commit(ctx, &store, limit)?);
    }
    let minimum = match width {
        None => revision::minimum(&ctx.repo.config, &store)?,
        Some(0) => 2 * H::LEN,
        Some(n) => n.max(4).min(2 * H::LEN),
    };
    let mut history = ranges::history(ctx, &store)?;
    let mut entries: HashMap<Id<H>, Vec<Candidate<H>>> = HashMap::new();
    let mut fingerprints = Fingerprints::default();
    let mut page = Page::default();
    let mut buf = Vec::new();
    let mut out = Vec::new();
    for (tip, exclude, reverse) in [(upstream, std::slice::from_ref(&head), false), (head, excluded.as_slice(), true)] {
        let mut opts = Options { reverse, ..Default::default() };
        opts.parents.max = Some(1);
        let mut walk = history.excluding(&[tip], exclude, opts)?;
        while walk.read_page(Need::Bodies, 256, &mut page)? {
            for (id, raw) in page.bodies() {
                let commit = Commit::<H>::parse(raw)?;
                let base = commit.parents().next().map(|p| revision::tree(&store, p, &mut buf)).transpose()?;
                let header = fingerprints.compute(&store, base, commit.tree, true)?;
                if !reverse {
                    entries.entry(header).or_default().push(Candidate { base, tree: commit.tree, digest: None });
                    continue;
                }
                let mut sign = b'+';
                if let Some(matches) = entries.get_mut(&header) {
                    let digest = fingerprints.compute(&store, base, commit.tree, false)?;
                    for item in matches {
                        if item.digest.is_none() {
                            item.digest = Some(fingerprints.compute(&store, item.base, item.tree, false)?);
                        }
                        if item.digest == Some(digest) {
                            sign = b'-';
                            break;
                        }
                    }
                }
                out.extend_from_slice(&[sign, b' ']);
                let hex = id.hex();
                if minimum >= 2 * H::LEN {
                    out.extend_from_slice(hex.as_bytes());
                } else {
                    out.extend_from_slice(revision::abbreviated(&store, id, &hex, minimum)?);
                }
                if verbose {
                    if commit.encoding().is_some_and(|v| !v.eq_ignore_ascii_case(b"utf-8")) {
                        return Err(Error::unsupported("cherry encoding"));
                    }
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
    }
    ctx.out.write_all(&out).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}
