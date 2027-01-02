use super::{Files, display::Image, loose};
use crate::{Next, Peel, Query, RefName, RefPage, Scope, Target};
use fori_core::{Error, HashKind, Id, Reason, Result};

// No packed lookup until every loose candidate and symbolic chain has been
// observed. A concurrent pack publishes the replacement before pruning.
enum Pending<H: HashKind> {
    Direct { id: Id<H>, peel: Peel<H>, packed: bool },
    Packed,
    Alias { first: Vec<u8>, terminal: Option<Vec<u8>>, value: Option<(Id<H>, Peel<H>)> },
    Broken,
    Unresolved,
}
impl<H: HashKind> Pending<H> {
    fn emit(
        self,
        key: &[u8],
        page: &mut RefPage<H>,
        lookup: impl FnOnce(&[u8]) -> Result<Option<(Id<H>, Peel<H>)>>,
    ) -> Result<Next> {
        match self {
            Self::Direct { id, peel, packed } => page.resolved(key, None, id, peel, packed),
            Self::Packed => match lookup(key)? {
                Some((id, peel)) => page.resolved(key, None, id, peel, true),
                None => Ok(Next::Done),
            },
            Self::Alias { first, terminal, value } => {
                let last = terminal.as_deref().unwrap_or(&first);
                let result = match value {
                    Some(pair) => Some(pair),
                    None => lookup(last)?,
                };
                match result {
                    Some((id, peel)) => page.resolved(key, Some((&first, last)), id, peel, value.is_none()),
                    None => {
                        page.report_dangling(key);
                        Ok(Next::Done)
                    }
                }
            }
            Self::Unresolved => {
                // Retain the broken-name signal for integrity and publication checks.
                page.report_dangling(key);
                page.report_broken(key);
                Ok(Next::Done)
            }
            Self::Broken => {
                page.report_broken(key);
                Ok(Next::Done)
            }
        }
    }
}
impl<H: HashKind> Files<H> {
    pub(super) fn presence(
        &self,
        names: &[RefName<'_>],
        packed_image: impl FnOnce() -> Result<crate::packed::View>,
    ) -> Result<Vec<bool>> {
        // As with resolved candidates, a concurrent pack may prune loose refs
        // only after publishing their replacements. Read the packed image last.
        let mut missing = false;
        let mut values = Vec::with_capacity(names.len());
        for &name in names {
            let raw = self.read_loose(name)?;
            missing |= raw.is_none() && name.split_scope().0 == Scope::Shared;
            values.push(raw);
        }
        let mut packed = missing.then(packed_image).transpose()?;
        names
            .iter()
            .zip(values)
            .map(|(&name, raw)| {
                let lookup = raw.is_none();
                let target = if lookup
                    && name.split_scope().0 == Scope::Shared
                    && let Some(view) = &mut packed
                {
                    view.lookup(name)?.map(|(id, peel)| Target::Direct(id, peel))
                } else {
                    raw
                };
                Ok(crate::store::observed(name, target, lookup).is_some())
            })
            .collect()
    }

    fn pending(&self, raw: Option<Target<H>>) -> Result<Pending<H>> {
        let first = match raw {
            Some(Target::Direct(id, peel)) => return Ok(Pending::Direct { id, peel, packed: false }),
            None => return Ok(Pending::Broken),
            Some(Target::Symbolic(first)) => first,
        };
        let mut terminal: Option<Vec<u8>> = None;
        for _ in 0..4 {
            let name = RefName::new(terminal.as_deref().unwrap_or(&first))
                .map_err(|_| Error::corrupt("broken symbolic reference"))?;
            match loose(&self.path(name, false)?)? {
                Some(Target::Direct(id, peel)) => {
                    return Ok(Pending::Alias { first, terminal, value: Some((id, peel)) });
                }
                Some(Target::Symbolic(next)) => terminal = Some(next),
                None if name.split_scope().0 == Scope::Shared => {
                    return Ok(Pending::Alias { first, terminal, value: None });
                }
                None => return Ok(Pending::Unresolved),
            }
        }
        Ok(Pending::Unresolved)
    }
    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        if let Query::Candidates(names) = query {
            page.clear(query);
            return self.candidates(names, page, || self.packed_view(), |view, key| view.lookup(key));
        }
        let mut image = Image::default();
        self.observe(query, page, |unresolved| self.load(&mut image, query, unresolved))
    }
    pub(super) fn load<'a>(&self, image: &'a mut Image, query: Query<'_>, unresolved: bool) -> Result<&'a mut Image> {
        let bytes = self.packed()?;
        *image = match query {
            Query::Prefix { prefix, after } if !unresolved => Image::scoped::<H>(bytes, &self.common, prefix, after)?,
            _ => Image::new(bytes),
        };
        Ok(image)
    }
    pub(super) fn observe<B: std::ops::DerefMut<Target = Image>>(
        &self,
        query: Query<'_>,
        page: &mut RefPage<H>,
        packed_image: impl FnOnce(bool) -> Result<B>,
    ) -> Result<Next> {
        page.clear(query);
        match query {
            Query::Candidates(names) => self.candidates(
                names,
                page,
                || packed_image(true),
                |image, key| {
                    let (bytes, index) = image.indexed::<H>(&self.common)?;
                    Ok(index.lookup(bytes, key)?.map(|r| (r.id, r.peel)))
                },
            ),
            Query::Prefix { prefix, after } => self.scan(prefix, after, page, packed_image, |_| Ok(())),
        }
    }

    pub(super) fn listing<B: std::ops::DerefMut<Target = Image>>(
        &self,
        prefix: &[u8],
        consume: &mut dyn FnMut(&mut RefPage<H>) -> Result<()>,
        packed_image: impl FnOnce(bool) -> Result<B>,
    ) -> Result<()> {
        RefPage::listing(prefix, consume, |page, flush| self.scan(prefix, None, page, packed_image, flush))
    }

    fn scan<B: std::ops::DerefMut<Target = Image>>(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        page: &mut RefPage<H>,
        packed_image: impl FnOnce(bool) -> Result<B>,
        mut advance: impl FnMut(&mut RefPage<H>) -> Result<()>,
    ) -> Result<Next> {
        fori_core::trace::count("refs", "files_prefix_scans");
        let mut names = Vec::new();
        let mut rows = Vec::new();
        let mut unresolved = false;
        let mut add = |name: &[u8], value| {
            if after.is_none_or(|a| name > a) {
                let start = names.len();
                names.extend_from_slice(name);
                let target = self.pending(value);
                unresolved |= matches!(target, Ok(Pending::Alias { value: None, .. }));
                rows.push((start..names.len(), target));
            }
        };
        if prefix.is_empty() && after.is_none_or(|last| last < b"refs/".as_slice()) {
            // Root refs are private to this worktree, even with shared packed refs.
            for file in
                fori_core::directory_names(&self.git).map_err(|e| Error::io("list root references", &self.git, e))?
            {
                let raw = file.as_encoded_bytes();
                if RefName::new(raw).is_ok_and(RefName::is_root) {
                    match loose(&self.git.join(&file)) {
                        Ok(Some(value)) => add(raw, Some(value)),
                        Ok(None) => (),
                        Err(e) if matches!(e.reason(), Reason::Corrupt(_)) => add(raw, None),
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        self.visit(prefix, false, &mut add)?;
        if self.git != self.common {
            self.visit(prefix, true, &mut add)?;
        }
        rows.sort_unstable_by(|a, b| names.get(a.0.clone()).cmp(&names.get(b.0.clone())));
        // Aliases may resolve outside the requested prefix or behind the cursor.
        let mut image = packed_image(unresolved)?;
        let (bytes, index) = image.indexed::<H>(&self.common)?;
        let mut packed = index.scan::<H>(bytes, prefix, after).filter(|row| {
            row.as_ref()
                .map_or(true, |r| r.name.split_scope().0 == Scope::Shared && r.name.as_bytes().starts_with(b"refs/"))
        });
        let mut next = packed.next().transpose()?;
        let mut emit = |key: &[u8], row: Pending<H>| {
            if page.full() {
                advance(page)?;
            }
            row.emit(key, page, |name| Ok(index.lookup(bytes, RefName::new(name)?)?.map(|r| (r.id, r.peel))))
        };
        let direct = |r: crate::PackedRef<'_, H>| Pending::Direct { id: r.id, peel: r.peel, packed: true };
        for (span, target) in rows {
            let key = names.get(span).ok_or_else(|| Error::invalid("invalid reference span"))?;
            while let Some(r) = next.filter(|r| r.name.as_bytes() <= key) {
                if r.name.as_bytes() < key && emit(r.name.as_bytes(), direct(r))? == Next::More {
                    return Ok(Next::More);
                }
                next = packed.next().transpose()?;
            }
            match target {
                Err(e) if e.is_not_found() || matches!(e.reason(), Reason::Corrupt(_)) => continue,
                raw => {
                    if emit(key, raw?)? == Next::More {
                        return Ok(Next::More);
                    }
                }
            }
        }
        for row in next.into_iter().map(Ok).chain(packed) {
            let r = row?;
            if emit(r.name.as_bytes(), direct(r))? == Next::More {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
    fn candidates<B>(
        &self,
        names: &[RefName<'_>],
        page: &mut RefPage<H>,
        packed_image: impl FnOnce() -> Result<B>,
        mut lookup: impl FnMut(&mut B, RefName<'_>) -> Result<Option<(Id<H>, Peel<H>)>>,
    ) -> Result<Next> {
        let mut rows = Vec::with_capacity(names.len());
        let mut need_packed = false;
        for &name in names {
            let raw = loose(&self.path(name, false)?)?;
            let pending = if raw.is_none() && name.split_scope().0 == Scope::Shared {
                Pending::Packed
            } else {
                self.pending(raw)?
            };
            need_packed |= matches!(pending, Pending::Packed | Pending::Alias { value: None, .. });
            rows.push(pending);
        }
        let mut image = need_packed.then(packed_image).transpose()?;
        for (name, row) in names.iter().zip(rows) {
            if row.emit(name.as_bytes(), page, |key| match image.as_mut() {
                Some(packed) => lookup(packed, RefName::new(key)?),
                None => Ok(None),
            })? == Next::More
            {
                return Ok(Next::More);
            }
        }
        Ok(Next::Done)
    }
}

#[cfg(test)]
#[path = "../../tests/support/presence.rs"]
mod presence;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn migration<H: HashKind>() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("fori-ref-migration-{}-{}", std::process::id(), H::LEN));
        fs::create_dir(&root)?;
        let store = Files::<H>::new(&root, &root);
        fs::create_dir_all(root.join("refs/heads"))?;
        fs::write(root.join("refs/heads/alias"), b"ref: refs/heads/x\n")?;
        let id = Id::<H>::parse("ab".repeat(H::LEN).as_bytes())?;
        let candidates = [RefName::new(b"refs/heads/missing")?, RefName::new(b"refs/heads/x")?];
        let mut page = RefPage::default();
        for query in [Query::Candidates(&candidates), Query::Prefix { prefix: b"refs/heads/alias", after: None }] {
            let x = root.join("refs/heads/x");
            fs::write(&x, format!("{}\n", id.hex().as_str()))?;
            let mut migrated = false;
            let mut old = Image::default();
            store.observe(query, &mut page, |_| {
                old = Image::new(store.packed()?);
                store.pack_refs(|_| Ok(None))?;
                migrated = true;
                Ok(&mut old)
            })?;
            assert!(migrated && !x.exists());
            assert_eq!(page.rows().map(|r| r.id).collect::<Vec<_>>(), [id]);
            fs::remove_file(root.join("packed-refs"))?;
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn pack_between_packed_snapshot_and_return_keeps_later_candidate_and_alias()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        migration::<fori_core::Sha1>()?;
        migration::<fori_core::Sha256>()
    }
}
