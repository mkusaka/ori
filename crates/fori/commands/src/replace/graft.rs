use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Peel, Tag, peel};

pub(super) fn convert<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn fori_refs::RefStore<H>,
    opts: super::Options<'_>,
) -> Result<crate::ExitStatus> {
    use crate::{ExitStatus, effects::refs};
    use fori_refs::{Change, Edit, Expected, Follow, RefName};
    let info = ctx.repo.layout.common_dir.join("info");
    if ctx.repo.local_env("GIT_GRAFT_FILE").is_some() || info.is_symlink() {
        return Err(Error::unsupported("redirected graft file"));
    }
    let path = info.join("grafts");
    let fail = |line: &[u8]| {
        eprintln!("warning: could not convert the following graft(s):\n\t{}", String::from_utf8_lossy(line));
        Ok(ExitStatus::Failure)
    };
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => (),
        Ok(_) => return Err(Error::unsupported("non-regular graft file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ExitStatus::Failure),
        Err(e) => return Err(Error::io("stat", path, e)),
    }
    let data = std::fs::read(&path).map_err(|e| Error::io("read", path, e))?;
    let mut pending = std::collections::BTreeMap::new();
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"#") {
            continue;
        }
        let fields: Vec<_> = line.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty()).collect();
        let Some((&source, parents)) = fields.split_first() else { continue };
        if fields.iter().any(|s| Id::<H>::from_hex(s).is_none()) {
            return fail(line);
        }
        let Ok(Some(Graft { old, body })) = prepare::<H>(ctx, source, parents) else { return fail(line) };
        let new = fori_core::hash_object::<H>(ObjectKind::Commit, &body)?;
        if new == old {
            continue;
        }
        let name = [opts.prefix, old.hex().as_bytes()].concat();
        let expected = match super::current(refs, RefName::new(&name)?)? {
            None => Expected::Missing,
            Some(id) if opts.force => Expected::Id(id),
            Some(_) => return fail(line),
        };
        if pending.insert(name, (body, new, expected)).is_some() {
            return fail(line);
        }
    }
    let objects = ctx.objects::<H>()?;
    let committer = ctx.repo.config.reflog_ident()?;
    refs::log_policy(ctx)?;
    let mut edits = Vec::new();
    for (name, (_, new, expected)) in &pending {
        edits.push(Edit {
            name: RefName::new(name)?,
            expected: *expected,
            change: Change::Set(*new),
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    crate::effects::sequence::convert_grafts(ctx, &data, || {
        for (body, _, _) in pending.values() {
            objects.write(ObjectKind::Commit, body)?;
        }
        if !edits.is_empty() {
            refs::publish_as(ctx, refs, &edits, &committer)?;
        }
        Ok(())
    })?;
    Ok(ExitStatus::Success)
}

pub(super) struct Graft<H: HashKind> {
    pub old: Id<H>,
    pub body: Vec<u8>,
}

pub(super) fn prepare<H: HashKind>(ctx: &Context<'_>, source: &[u8], parents: &[&[u8]]) -> Result<Option<Graft<H>>> {
    let store = ctx.objects::<H>()?;
    let mut scratch = Vec::new();
    let mut commit_id = |id| peel(&store, id, Peel::To(ObjectKind::Commit), &mut scratch).map(|(id, _)| id);
    let old = commit_id(revision::original::<H>(ctx, source)?.id)?;
    let mut raw = Vec::new();
    store.read(&old, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    // A mergetag identifies the object named by a parent argument, not
    // necessarily the peeled commit that goes in the parent line.
    let mut named = commit.headers().any(|h| h.value(b"mergetag").is_some()).then(Vec::new);
    let mut headers = commit.headers();
    let tree = headers.next().ok_or_else(|| Error::corrupt("missing commit tree"))?;
    let mut body = tree.bytes.to_vec();
    for parent in parents {
        body.extend_from_slice(b"parent ");
        let id = revision::original::<H>(ctx, parent)?.id;
        if let Some(ids) = &mut named {
            ids.push(id);
        }
        body.extend_from_slice(commit_id(id)?.hex().as_str().as_bytes());
        body.push(b'\n');
    }
    // Preserve unusual headers, encodings, and even a missing final newline.
    let mut signed = false;
    let mut end = tree.range.end;
    for header in headers {
        end = header.range.end;
        if header.value(b"gpgsig").is_some() || header.value(b"gpgsig-sha256").is_some() {
            signed = true;
        } else if header.value(b"parent").is_none() {
            body.extend_from_slice(header.bytes);
        }
    }
    body.extend_from_slice(raw.get(end..).ok_or_else(|| Error::corrupt("bad commit header range"))?);
    if signed {
        eprintln!("warning: the original commit '{}' has a gpg signature", String::from_utf8_lossy(source));
        eprintln!("warning: the signature will be removed in the replacement commit!");
    }
    if let Some(ids) = named {
        let mut tag = Vec::new();
        for header in commit.headers().filter_map(|h| h.bytes.strip_prefix(b"mergetag ")) {
            tag.clear();
            for (i, line) in header.split_inclusive(|c| *c == b'\n').enumerate() {
                tag.extend_from_slice(if i == 0 { line } else { line.strip_prefix(b" ").unwrap_or(line) });
            }
            let source = String::from_utf8_lossy(source);
            let Ok(parsed) = Tag::<H>::parse(&tag) else {
                eprintln!("error: malformed mergetag in commit '{source}'");
                return Ok(None);
            };
            if !ids.contains(&parsed.target) {
                let oid = fori_core::hash_object::<H>(ObjectKind::Tag, &tag)?;
                eprintln!(
                    "error: original commit '{source}' contains mergetag '{oid}' that is discarded; use --edit instead of --graft"
                );
                return Ok(None);
            }
        }
    }
    Ok(Some(Graft { old, body }))
}
