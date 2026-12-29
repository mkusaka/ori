//! Quiet full-connectivity walks start at arbitrary objects, not just commits.
//! The boundary consists of previously advertised refs. Never follow gitlinks.
use crate::{Context, ExitStatus, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Tag};
use fori_refs::RefStore;
use std::{collections::HashSet, ffi::OsString, io::BufRead, os::unix::ffi::OsStrExt};

fn hidden(name: &[u8], rules: &[&[u8]]) -> bool {
    rules
        .iter()
        .rev()
        .find_map(|rule| {
            let pattern = rule.strip_prefix(b"!").unwrap_or(rule);
            let mut prefix = pattern.strip_prefix(b"^").unwrap_or(pattern);
            while let Some(shorter) = prefix.strip_suffix(b"/") {
                prefix = shorter;
            }
            let tail = name.strip_prefix(prefix)?;
            (tail.is_empty() || tail.starts_with(b"/")).then_some(!rule.starts_with(b"!"))
        })
        .unwrap_or(false)
}

fn collect<H: HashKind>(refs: &dyn RefStore<H>, rules: &[&[u8]], ids: &mut Vec<Id<H>>) -> Result<()> {
    ranges::ref_pages(refs, b"refs/", |page| {
        ids.extend(page.rows().filter(|row| !hidden(row.name, rules)).map(|row| row.id));
        Ok(())
    })
}

pub(super) fn check<H: HashKind>(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut positive = Vec::new();
    let mut negative = Vec::new();
    let mut inverted = false;
    let mut stdin = false;
    let mut rules = Vec::new();
    for arg in args {
        let target = if inverted { &mut negative } else { &mut positive };
        match arg.as_bytes() {
            b"--quiet" | b"--objects" | b"--connectivity-check=full" => (),
            b"--not" => inverted = !inverted,
            b"--stdin" if !stdin => stdin = true,
            mode @ (b"--exclude-hidden=fetch" | b"--exclude-hidden=receive") => {
                let hide: &[u8] = if mode.ends_with(b"receive") { b"receive.hiderefs" } else { b"fetch.hiderefs" };
                rules.extend(ctx.repo.config.entries().filter_map(|(_, key, value)| {
                    (key == b"transfer.hiderefs" || key == hide).then_some(value).flatten()
                }));
            }
            b"--all" => {
                collect(&*revision::refs(&ctx.repo.layout)?, &rules, target)?;
                // builtin/clone.c deliberately installs an invalid HEAD while
                // checking connectivity, before it creates the initial refs.
                match revision::head(&ctx.repo.layout) {
                    Ok(head) => target.extend(head.id),
                    Err(e)
                        if matches!(e.reason(), fori_core::Reason::Corrupt(_))
                            && ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files
                            && ranges::optional(&ctx.repo.layout.git_dir.join("HEAD"))?
                                == b"ref: refs/heads/.invalid\n" => {}
                    Err(e) => return Err(e),
                }
                rules.clear();
            }
            b"--alternate-refs" => {
                for dir in store.dirs().skip(1) {
                    if ctx.repo.config.get("core.alternaterefscommand").is_some()
                        || ctx.repo.config.get("core.alternaterefsprefixes").is_some()
                    {
                        return Err(Error::unsupported("custom alternate ref enumeration"));
                    }
                    let Some(base) = dir.parent().filter(|p| p.join("refs").is_dir()) else { continue };
                    if base.join("reftable").is_dir() {
                        collect(&fori_refs::Reftable::with_common_dir(base, base), &[], target)?;
                    } else {
                        collect(&fori_refs::Files::new(base, base), &[], target)?;
                    }
                }
            }
            name if !name.starts_with(b"-") => target.push(revision::resolve::<H>(ctx, name)?.id),
            _ => return Err(Error::unsupported("connectivity option")),
        }
    }
    // --not on the command line never inverts the separate stdin stream.
    if stdin {
        for line in std::io::stdin().lock().split(b'\n') {
            let line = line.map_err(|e| Error::io("read", "stdin", e))?;
            if line.is_empty() {
                break;
            }
            let (target, name) = if let Some(name) = line.strip_prefix(b"^") {
                (&mut negative, name)
            } else {
                (&mut positive, line.as_slice())
            };
            target.push(revision::resolve::<H>(ctx, name)?.id);
        }
    }
    let shallow = ranges::optional(&ctx.repo.layout.common_dir.join("shallow"))?;
    let boundaries =
        shallow.split(|&b| b == b'\n').filter(|s| !s.is_empty()).map(Id::<H>::parse).collect::<Result<HashSet<_>>>()?;
    let mut seen: HashSet<_> = negative.into_iter().collect();
    let mut pending: Vec<_> = positive.into_iter().map(|id| (id, None)).collect();
    let mut reader = store.reader();
    let mut data = Vec::new();
    while let Some((id, expected)) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let kind = reader.header(&id)?.0;
        if expected.is_some_and(|k| k != kind) {
            return Err(Error::corrupt("incorrect linked object type"));
        }
        if kind == ObjectKind::Blob {
            continue;
        }
        reader.read(&id, &mut data)?;
        match kind {
            ObjectKind::Commit => {
                let commit = Commit::<H>::parse(&data)?;
                if !boundaries.contains(&id) {
                    pending.extend(commit.parents().map(|p| (p, Some(ObjectKind::Commit))));
                }
                pending.push((commit.tree, Some(ObjectKind::Tree)));
            }
            ObjectKind::Tree => {
                for row in fori_diff::TreeIter::<H>::new(&data) {
                    let item = row?.item;
                    let kind = match item.mode {
                        0o160000 => continue,
                        0o040000 => ObjectKind::Tree,
                        _ => ObjectKind::Blob,
                    };
                    pending.push((item.id, Some(kind)));
                }
            }
            ObjectKind::Tag => {
                let tag = Tag::<H>::parse(&data)?;
                pending.push((tag.target, Some(tag.kind)));
            }
            ObjectKind::Blob => (),
        }
    }
    Ok(ExitStatus::Success)
}
