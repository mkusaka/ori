//! The caller supplies attribute resolution, conversions and driver execution.
//! All three inputs are normalized at the destination path, even after moves.
use super::{Kind, Objects, Options, Plan, Stages};
use crate::{
    Item,
    text::{
        Algorithm,
        merge::{Driver, Favor, Merger, Outcome, Settings},
    },
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};

#[derive(Clone, Copy, Default, Debug)]
pub enum MergeDriver<'a> {
    #[default]
    Text,
    Binary,
    Union,
    Custom(&'a [u8]),
}

#[derive(Clone, Copy, Debug)]
pub struct Attributes<'a> {
    pub driver: MergeDriver<'a>,
    pub marker_size: u16,
}
impl Default for Attributes<'_> {
    fn default() -> Self {
        Self { driver: MergeDriver::Text, marker_size: 7 }
    }
}

pub struct DriverInput<'a> {
    pub path: &'a [u8],
    pub labels: [&'a [u8]; 3],
    pub data: [&'a [u8]; 3],
    pub marker_size: u16,
    pub virtual_base: bool,
}

impl<H: HashKind> Plan<H> {
    fn load(&self, store: &impl Objects<H>, id: Id<H>) -> Result<Vec<u8>> {
        if let Some(data) = self.blobs.get(&id) {
            return Ok(data.clone());
        }
        let mut data = Vec::new();
        store.read_blob(id, &mut data)?;
        Ok(data)
    }

    fn same_normalized(&self, store: &impl Objects<H>, path: &[u8], old: Item<H>, new: Item<H>) -> Result<bool> {
        if old.mode != new.mode || old.mode & 0o170000 != 0o100000 {
            return Ok(false);
        }
        let mut a = self.load(store, old.id)?;
        let mut b = self.load(store, new.id)?;
        store.renormalize(path, &mut a)?;
        store.renormalize(path, &mut b)?;
        Ok(a == b)
    }

    fn content(
        &self,
        store: &impl Objects<H>,
        options: &Options<'_>,
        merger: &mut Merger,
        path: &[u8],
        ids: [Option<Id<H>>; 3],
        nested: bool,
    ) -> Result<Outcome> {
        let mut data = [Vec::new(), Vec::new(), Vec::new()];
        for (buf, id) in data.iter_mut().zip(ids) {
            if let Some(id) = id {
                *buf = self.load(store, id)?;
            }
            if options.renormalize {
                store.renormalize(path, buf)?;
            }
        }
        let depth = store.virtual_depth();
        let attrs = store.attributes(path, depth != 0)?;
        let marker_size = attrs
            .marker_size
            .checked_add(u16::from(depth) * 2 + u16::from(nested))
            .filter(|v| *v > 0)
            .ok_or_else(|| Error::invalid("invalid conflict marker size"))?;
        let [base, ours, theirs] = options.labels;
        let mut settings = Settings {
            base,
            ours,
            theirs,
            style: options.style,
            favor: options.favor,
            marker_size,
            ..Settings::low_level()
        };
        settings.diff.algorithm = Algorithm::Histogram;
        settings.diff.whitespace = options.whitespace;
        if depth != 0 {
            settings.driver = Driver::VirtualAncestor;
            settings.favor = Favor::Conflict;
        }
        match attrs.driver {
            MergeDriver::Binary if depth != 0 => {
                return Ok(Outcome { data: std::mem::take(&mut data[0]), binary: true, conflicts: 0 });
            }
            MergeDriver::Binary => settings.driver = Driver::Binary,
            MergeDriver::Text => {}
            MergeDriver::Union => settings.favor = Favor::Union,
            MergeDriver::Custom(name) => {
                return store.custom(
                    name,
                    DriverInput {
                        path,
                        labels: options.labels,
                        data: data.each_ref().map(Vec::as_slice),
                        marker_size,
                        virtual_base: depth != 0,
                    },
                );
            }
        }
        Ok(merger.merge(&data[0], &data[1], &data[2], settings))
    }

    pub(super) fn resolve(
        &mut self,
        store: &impl Objects<H>,
        options: &Options<'_>,
        merger: &mut Merger,
        path: &[u8],
        stages: Stages<H>,
        nested: bool,
    ) -> Result<Option<Item<H>>> {
        if let Some(selected) = super::trivial(stages) {
            return Ok(selected);
        }
        let [base, ours, theirs] = stages;
        let virtual_base = store.virtual_depth() != 0;
        let (Some(a), Some(b)) = (ours, theirs) else {
            if options.renormalize
                && let (Some(old), Some(new)) = (base, ours.or(theirs))
                && self.same_normalized(store, path, old, new)?
            {
                return Ok(None);
            }
            self.message(path, Kind::ModifyDelete);
            self.conflicts.insert(path.to_vec(), stages);
            return Ok(if virtual_base { base } else { ours.or(theirs) });
        };
        if a.mode & 0o170000 != b.mode & 0o170000 {
            return Err(Error::unsupported("merge across distinct file types"));
        }
        let mode = super::trivial(stages.map(|s| s.map(|v| v.mode))).flatten();
        let mut conflict = mode.is_none();
        let id = if let Some(id) = super::trivial(stages.map(|s| s.map(|v| v.id))).flatten() {
            id
        } else if a.mode == 0o120000 {
            if virtual_base {
                return Ok(base);
            }
            conflict |= options.favor == Favor::Conflict;
            if options.favor == Favor::Theirs { b.id } else { a.id }
        } else if a.mode == 0o160000 {
            let ancestor = base.filter(|v| v.mode == 0o160000).map(|v| v.id);
            let (selected, kind) = super::submodule::merge(store.submodule(path)?, ancestor, a.id, b.id, virtual_base)?;
            self.message(path, kind);
            conflict |= selected.is_none();
            if virtual_base && selected.is_none() {
                return Ok(base);
            }
            selected.unwrap_or(a.id)
        } else {
            let ancestor = base.filter(|v| v.mode & 0o170000 == 0o100000).map(|v| v.id);
            let result = self.content(store, options, merger, path, [ancestor, Some(a.id), Some(b.id)], nested)?;
            if result.binary && result.conflicts != 0 {
                self.message(path, Kind::Binary);
            }
            self.message(path, Kind::AutoMerging);
            conflict |= result.conflicts != 0;
            let id = hash_object(ObjectKind::Blob, &result.data)?;
            self.blobs.insert(id, result.data);
            id
        };
        if conflict {
            self.message(path, Kind::Contents);
            self.conflicts.insert(path.to_vec(), stages);
        }
        Ok(Some(Item { id, mode: mode.unwrap_or(a.mode) }))
    }
}
