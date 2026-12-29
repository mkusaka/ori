use super::{Answers, Context, Error, HashKind, ObjectKind, Reason, Result, output_error, revision};
use revision::{Revision, ambiguity::Hint};

// Resolve entirely in the named tree. An escape is data, never a filesystem path.
pub(super) fn resolve<H: HashKind>(
    ctx: &mut Context<'_>,
    answers: &mut Answers<'_, H>,
    spec: &[u8],
    delim: u8,
) -> Result<Option<Revision<H>>> {
    let (name, path) = revision::split_path(spec);
    let Some(path) = path else { return revision::resolve_as(ctx, spec, Hint::Any, true).map(Some) };
    let root = spec.get(..=name.len()).ok_or_else(|| Error::invalid("missing revision"))?;
    let mut rev = revision::resolve_as(ctx, root, Hint::Any, true)?;
    let path = revision::revision_path(ctx, path)?;
    let mut parents = Vec::new();
    let mut links = 0;
    let mut report = |status: &str, data: &[u8]| {
        write!(ctx.out, "{status} {}", data.len())
            .and_then(|_| ctx.out.write_all(&[delim]))
            .and_then(|_| ctx.out.write_all(data))
            .and_then(|_| ctx.out.write_all(&[delim]))
            .map_err(output_error)?;
        Ok(None)
    };
    let mut pending = path;
    let mut rest = pending.as_ref();
    loop {
        while let Some(next) = rest.strip_prefix(b"/") {
            rest = next;
        }
        if rest.is_empty() {
            return Ok(Some(rev));
        }
        let mut parts = rest.splitn(2, |&b| b == b'/');
        let part = parts.next().unwrap_or_default();
        let tail = parts.next();
        if part == b".." {
            let Some(parent) = parents.pop() else { return report("symlink", rest) };
            rev.id = parent;
            rev.mode = Some(fori_diff::DIRECTORY);
            rest = tail.unwrap_or_default();
            continue;
        }
        let data = &mut answers.bytes;
        if answers.reader.read(&answers.replacements.resolve(rev.id)?, data)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        let mut entries = fori_diff::TreeIter::<H>::new(data);
        let Some(entry) = entries.find(|e| !matches!(e, Ok(entry) if entry.name != part)).transpose()? else {
            if links != 0 {
                return report("dangling", spec);
            }
            return Err(Error::invalid("missing tree entry"));
        };
        let item = entry.item;
        if item.mode == 0o120000 {
            if links == 40 {
                return report("loop", spec);
            }
            links += 1;
            match answers.reader.read(&answers.replacements.resolve(item.id)?, data) {
                Ok(ObjectKind::Blob) => (),
                Ok(_) => return Err(Error::corrupt("expected symlink blob")),
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => return report("dangling", spec),
                Err(e) => return Err(e),
            }
            if data.starts_with(b"/") {
                return report("symlink", data);
            }
            if let Some(tail) = tail {
                data.push(b'/');
                data.extend_from_slice(tail);
            }
            pending = std::mem::take(data).into();
            rest = pending.as_ref();
            continue;
        }
        if tail.is_some() && item.mode != fori_diff::DIRECTORY {
            return report("notdir", spec);
        }
        parents.push(rev.id);
        rev.id = item.id;
        rev.mode = Some(item.mode);
        rest = tail.unwrap_or_default();
    }
}
