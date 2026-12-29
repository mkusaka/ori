use super::*;
use fori_odb::ObjectStore;

pub(super) type Map<H> = std::collections::BTreeMap<Id<H>, Option<(Id<H>, Id<H>)>>;

pub(super) fn load<H: HashKind>(objects: &ObjectStore<H>, old: Id<H>) -> Result<Map<H>> {
    let bad = || Error::invalid("invalid filter-branch state");
    let mut raw = Vec::new();
    let tree = crate::revision::tree(objects, old, &mut raw)?;
    if objects.read(&tree, &mut raw)? != ObjectKind::Tree {
        return Err(bad());
    }
    let blob = raw.strip_prefix(b"100644 filter.map\0").and_then(Id::from_bytes).ok_or_else(bad)?;
    if objects.read(&blob, &mut raw)? != ObjectKind::Blob {
        return Err(bad());
    }
    let mut mapped = Map::new();
    let mut buf = Vec::new();
    for line in raw.split(|&c| c == b'\n').filter(|s| !s.is_empty()) {
        let mut fields = line.splitn(2, |&c| c == b':');
        let from = Id::parse(fields.next().ok_or_else(bad)?)?;
        let value = fields.next().ok_or_else(bad)?;
        let pair = if value.is_empty() {
            None
        } else {
            let to = Id::parse(value)?;
            if objects.read(&to, &mut buf)? != ObjectKind::Commit {
                return Err(bad());
            }
            Some((to, Commit::<H>::parse(&buf)?.tree))
        };
        mapped.insert(from, pair);
    }
    Ok(mapped)
}

pub(super) fn save<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    old: Option<Id<H>>,
    mapped: &Map<H>,
) -> Result<Id<H>> {
    let mut data = Vec::new();
    for (from, pair) in mapped {
        write!(data, "{from}:").map_err(output_error)?;
        if let Some((to, _)) = pair {
            data.extend_from_slice(to.hex().as_bytes());
        }
        data.push(b'\n');
    }
    let blob = objects.write(ObjectKind::Blob, &data)?;
    let tree = objects.write(ObjectKind::Tree, &[b"100644 filter.map\0".as_slice(), blob.as_bytes()].concat())?;
    let body = fori_history::encode_commit(
        tree,
        old.as_slice(),
        &ctx.repo.config.author()?,
        &ctx.repo.config.committer()?,
        b"Sync\n",
    );
    objects.write(ObjectKind::Commit, &body)
}
