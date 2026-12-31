mod write;
use super::{
    pack::Slot,
    table::{Fanout, Table},
};
use fori_core::{Error, HashKind, Id, Result};
use std::io::Write;
use std::{
    collections::HashMap,
    ffi::OsStr,
    ops::Range,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

struct Unavailable {
    report: fn(&str),
    pack: std::path::PathBuf,
}

/// Verified physical membership is usable even when bitmap order is unavailable.
pub struct MultiPackPrefix<H: HashKind> {
    pub paths: Vec<PathBuf>,
    /// Requested pseudo-pack order, or the newest layer lacking a reverse index.
    pub order: Result<Vec<Id<H>>, Id<H>>,
}

pub(super) struct MultiIndex {
    layers: Vec<Layer>,
    pub(super) incremental: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Load {
    Lookup,
    Required,
    Inspect,
}

struct Layer {
    data: Table,
    packs: Vec<Option<usize>>,
    first_missing: Option<std::ffi::OsString>,
    unavailable: std::collections::BTreeMap<usize, Unavailable>,
    names: Range<usize>,
    offsets: Range<usize>,
    large: Range<usize>,
    count: usize,
    fan: Fanout,
}
fn invalid() -> Error {
    Error::corrupt("invalid multi-pack-index")
}
fn bytes<const N: usize>(data: &[u8], pos: usize) -> Result<[u8; N]> {
    data.get(pos..).and_then(|s| s.first_chunk()).copied().ok_or_else(invalid)
}
fn word(data: &[u8], pos: usize) -> Result<usize> {
    Ok(u32::from_be_bytes(bytes(data, pos)?) as usize)
}
fn wide(data: &[u8], pos: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(bytes(data, pos)?))
}
#[derive(Default)]
struct Chunks {
    names: Option<Range<usize>>,
    offsets: Option<Range<usize>>,
    large: Range<usize>,
    pack_names: Option<Range<usize>>,
    fanout: Option<Range<usize>>,
}
impl Chunks {
    fn parse(data: &[u8], end: usize, count: usize) -> Result<Self> {
        let mut chunks = Self::default();
        for i in 0..count {
            let at = 12 + i * 12;
            let id = word(data, at)?;
            if id == 0 {
                return Err(Error::corrupt("terminating chunk id appears earlier than expected"));
            }
            let start = usize::try_from(wide(data, at + 4)?).map_err(|_| invalid())?;
            let stop = usize::try_from(wide(data, at + 16)?).map_err(|_| invalid())?;
            if !start.is_multiple_of(4) {
                return Err(Error::corrupt(format!("chunk id {id:x} not 4-byte aligned")));
            }
            if stop > end || start > stop {
                return Err(Error::corrupt(format!("improper chunk offset(s) {start:x} and {stop:x}")));
            }
            let span = start..stop;
            match &bytes(data, at)? {
                b"PNAM" => chunks.pack_names = Some(span),
                b"OIDL" => chunks.names = Some(span),
                b"OOFF" => chunks.offsets = Some(span),
                b"LOFF" => chunks.large = span,
                b"OIDF" => chunks.fanout = Some(span),
                _ => (),
            }
        }
        let last = word(data, 12 + 12 * count)?;
        if last != 0 {
            return Err(Error::corrupt(format!("final chunk has non-zero id {last:x}")));
        }
        if count != 0 && wide(data, 16)? < (24 + 12 * count) as u64 {
            return Err(Error::corrupt("improper chunk offset(s)"));
        }
        Ok(chunks)
    }
}
/// Mutating callers and explicit verification stay strict. A read-only
/// command may opt into Git's fallback to individual pack indexes when
/// the MIDX uses a foreign hash or has an unreadable chunk directory.
#[derive(Default)]
pub(super) enum ReadPolicy {
    #[default]
    Strict,
    Disabled,
    Display(fn(&str)),
}

impl ReadPolicy {
    pub(super) fn load<H: HashKind>(
        &self,
        dir: &Path,
        indexes: &[Slot<H>],
        slots: &mut PackSlots,
    ) -> Result<Option<MultiIndex>> {
        match self {
            Self::Strict => MultiIndex::read(dir, indexes, slots, None, Load::Lookup),
            Self::Disabled => Ok(None),
            Self::Display(report) => {
                MultiIndex::read(dir, indexes, slots, Some(*report), Load::Lookup).map_err(|err| match err.reason() {
                    fori_core::Reason::Corrupt(message) => Error::invalid(message.to_string()),
                    _ => err,
                })
            }
        }
    }
}

pub(super) fn display_path(path: &Path) -> &Path {
    std::env::current_dir().ok().and_then(|cwd| path.strip_prefix(cwd).ok()).unwrap_or(path)
}

// One append-only catalog per discovery. Populate only on MIDX hits;
// repeated paths must still select the first global slot.
#[derive(Default)]
pub(super) struct PackSlots {
    indexed: usize,
    paths: HashMap<Box<Path>, usize>,
    #[cfg(test)]
    visits: usize,
}

impl PackSlots {
    fn extend<H: HashKind>(&mut self, indexes: &[Slot<H>]) -> &HashMap<Box<Path>, usize> {
        let added = indexes.iter().enumerate().skip(self.indexed);
        self.paths.reserve(added.len());
        for (i, index) in added {
            #[cfg(test)]
            {
                self.visits += 1;
            }
            self.paths.entry(index.path.as_path().into()).or_insert(i);
        }
        self.indexed = indexes.len();
        &self.paths
    }
}

#[test]
fn alternate_slot_work_tracks_new_indexes_not_catalog_prefixes() {
    let mut indexes = Vec::new();
    let mut map = PackSlots::default();
    for store in 0..32 {
        let first = indexes.len();
        for pack in 0..3 {
            indexes.push(Slot::<fori_core::Sha1>::new(format!("store-{store}/pack-{pack}.pack").into()));
        }
        let slots = map.extend(&indexes);
        assert_eq!(slots.get(indexes[first].path.as_path()), Some(&first));
        assert_eq!(slots.get(Path::new("store-0/pack-2.pack")), Some(&2));
        // A retry opens new layer files against the same catalog prefix.
        assert_eq!(map.extend(&indexes).len(), indexes.len());
    }
    let visits = map.visits;
    eprintln!("32 stores: {} slots, {visits} path insertions", indexes.len());
    assert_eq!(visits, indexes.len());
}

#[test]
fn pack_slots_distinguish_stores_without_opening_indexes() {
    let indexes = ["local/p.pack", "other/p.pack", "local/p.pack"].map(|p| Slot::<fori_core::Sha1>::new(p.into()));
    let mut map = PackSlots::default();
    assert_eq!(map.extend(&indexes[..1]).len(), 1);
    let slots = map.extend(&indexes);
    assert_eq!(slots.get(Path::new("local/p.pack")), Some(&0));
    assert_eq!(slots.get(Path::new("other/p.pack")), Some(&1));
    assert_eq!(slots.get(Path::new("unknown/p.pack")), None);
    assert!(indexes.iter().all(|index| index.loaded().is_none()));
    assert_eq!(map.visits, 3);
    assert_eq!(map.extend(&indexes).len(), 2);
    assert_eq!(map.visits, 3);
}

fn report_layer_error(message: &str) {
    let _ = writeln!(std::io::stderr().lock(), "error: {message}");
}

impl MultiIndex {
    #[cfg(test)]
    pub(super) fn bytes_read(&self) -> usize {
        self.layers.iter().map(|layer| layer.data.bytes_read()).sum()
    }
    pub(super) fn load<H: HashKind>(dir: &Path, indexes: &[Slot<H>]) -> Result<Option<Self>> {
        Self::read(dir, indexes, &mut PackSlots::default(), None, Load::Required)
    }

    fn read<H: HashKind>(
        dir: &Path,
        indexes: &[Slot<H>],
        slots: &mut PackSlots,
        report: Option<fn(&str)>,
        mode: Load,
    ) -> Result<Option<Self>> {
        // Both probes usually miss. Keep the same path buffer through a
        // chain retry, but always reopen the file to observe a new layer set.
        const INDEX: &str = "multi-pack-index";
        const CHAIN: &str = "multi-pack-index-chain";
        let mut path = std::path::PathBuf::with_capacity(dir.as_os_str().len() + INDEX.len() + CHAIN.len() + 4);
        path.push(dir);
        path.push(INDEX);
        if let Some(data) = Table::open(&path)? {
            return Ok(Layer::read::<H>(dir, &path, data, slots.extend(indexes), report)?
                .map(|layer| Self { layers: vec![layer], incremental: false }));
        }
        // A writer can retire a layer between reading the chain and opening it.
        // Only ordinary lookups retry and fall back to individual packs.
        path.set_extension("d");
        path.push(CHAIN);
        let mut load = || Self::chain(dir, &path, indexes, slots, report, mode);
        match load() {
            Err(_) if mode == Load::Lookup => load().or_else(|err| {
                let _ = writeln!(std::io::stderr().lock(), "warning: ignoring multi-pack-index chain: {err}");
                Ok(None)
            }),
            result => result,
        }
    }

    fn chain<H: HashKind>(
        dir: &Path,
        chain: &Path,
        indexes: &[Slot<H>],
        slots: &mut PackSlots,
        report: Option<fn(&str)>,
        mode: Load,
    ) -> Result<Option<Self>> {
        let inspect = mode == Load::Inspect;
        let table = match Table::open(chain) {
            Ok(Some(table)) => table,
            Ok(None) => return Ok(None),
            Err(err)
                if inspect
                    && matches!(err.reason(), fori_core::Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::IsADirectory) =>
            {
                // A directory supplies no lines to Git's chain reader.
                return Ok(Some(Self { layers: Vec::new(), incremental: true }));
            }
            Err(err) => return Err(err),
        };
        let directory = chain.parent().ok_or_else(invalid)?;
        let raw = table.all()?;
        let width = H::LEN * 2;
        // Git bounds the number of lines by the observed file size and stops
        // at the first unavailable layer. Never use this prefix to plan a write.
        let (raw, count) = if inspect {
            if !raw.is_empty() && raw.len() < width {
                let _ = writeln!(std::io::stderr().lock(), "warning: multi-pack-index chain file too small");
            }
            (raw, raw.len() / (width + 1))
        } else {
            (raw.strip_suffix(b"\n").ok_or_else(invalid)?, usize::MAX)
        };
        let mut seen = std::collections::HashSet::new();
        let mut layers = Vec::new();
        let slots = slots.extend(indexes);
        for line in raw.split(|&b| b == b'\n').take(count) {
            let name = if inspect { line.get(..width).unwrap_or(line) } else { line };
            let Some(sum) = Id::<H>::from_hex(name) else {
                if !inspect {
                    return Err(invalid());
                }
                let _ =
                    writeln!(std::io::stderr().lock(), "warning: invalid multi-pack-index chain: line is not a hash");
                break;
            };
            if !seen.insert(sum) {
                return Err(invalid());
            }
            let path = directory.join(format!("multi-pack-index-{sum}.midx"));
            let layer = if let Some(data) = Table::open(&path)? {
                if !inspect || data.len() >= 12 + H::LEN {
                    let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
                    data.with(
                        end..data.len(),
                        |trailer| if trailer == sum.as_bytes() { Ok(()) } else { Err(invalid()) },
                    )?;
                }
                let report = if inspect { Some(report_layer_error as fn(&str)) } else { report };
                Layer::read::<H>(dir, &path, data, slots, report)?
            } else {
                None
            };
            match layer {
                Some(layer) => layers.push(layer),
                None if inspect => {
                    let _ = writeln!(std::io::stderr().lock(), "warning: unable to find all multi-pack index files");
                    break;
                }
                None => return Err(invalid()),
            }
        }
        Ok(Some(Self { layers, incremental: true }))
    }

    pub(super) fn bulk(&self) -> Result<()> {
        for layer in &self.layers {
            layer.data.all()?;
        }
        Ok(())
    }

    pub(super) fn find<H: HashKind>(&self, id: &Id<H>, batch: bool) -> Result<Option<(usize, u64)>> {
        for layer in &self.layers {
            match layer.find(id, batch) {
                Ok(None) => (),
                Err(err) if self.incremental && !matches!(err.reason(), fori_core::Reason::Invalid(_)) => {
                    let _ = writeln!(std::io::stderr().lock(), "warning: ignoring multi-pack-index layer: {err}");
                    return Ok(None);
                }
                hit => return hit,
            }
        }
        Ok(None)
    }
}

impl Layer {
    fn read<H: HashKind>(
        dir: &Path,
        path: &Path,
        data: Table,
        slots: &HashMap<Box<Path>, usize>,
        report: Option<fn(&str)>,
    ) -> Result<Option<Self>> {
        if let Some(report) = report
            && data.len() < 12 + H::LEN
        {
            report(&format!("multi-pack-index file {} is too small", display_path(path).display()));
            return Ok(None);
        }
        let header = data.read::<12>(0)?;
        let [a, b, c, d, version, hash, chunks, bases] = bytes(&header, 0)?;
        let signature = u32::from_be_bytes([a, b, c, d]);
        if signature != u32::from_be_bytes(*b"MIDX") {
            return Err(Error::corrupt(format!(
                "multi-pack-index signature 0x{signature:08x} does not match signature 0x4d494458"
            )));
        }
        if !matches!(version, 1 | 2) {
            return Err(Error::corrupt(format!("multi-pack-index version {version} not recognized")));
        }
        let expected = if H::LEN == 20 { 1 } else { 2 };
        if hash != expected {
            let message = format!("multi-pack-index hash version {hash} does not match version {expected}");
            if let Some(report) = report {
                report(&message);
                return Ok(None);
            }
            return Err(Error::corrupt(message));
        }
        if bases != 0 {
            return Err(invalid());
        }
        let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
        let count_packs = word(&header, 8)?;
        let n = usize::from(chunks);
        let chunks = match data.with(0..24 + 12 * n, |toc| Chunks::parse(toc, end, n)) {
            Ok(chunks) => chunks,
            Err(err) => {
                if let Some(report) = report
                    && let fori_core::Reason::Corrupt(message) = err.reason()
                {
                    report(message);
                    return Ok(None);
                }
                return Err(err);
            }
        };
        let missing = |name| Error::corrupt(format!("multi-pack-index required {name} chunk missing or corrupted"));
        let pack_names = chunks.pack_names.ok_or_else(|| missing("pack-name"))?;
        let fanout = chunks.fanout.ok_or_else(|| missing("OID fanout"))?;
        let malformed = |name, detail: &str| {
            if let Some(report) = report {
                report(detail);
            }
            missing(name)
        };
        if fanout.len() != 1024 {
            return Err(malformed("OID fanout", "multi-pack-index OID fanout is of the wrong size"));
        }
        let fan = data.inspect(fanout.start, |raw: &[u8; 1024]| {
            Fanout::parse(&data, fanout.start, raw).map_err(|_| {
                if let Some(report) = report {
                    let mut values = raw.as_chunks::<4>().0.iter().copied().map(u32::from_be_bytes);
                    let mut prev = values.next().unwrap_or_default();
                    for (i, value) in values.enumerate() {
                        if prev > value {
                            report(&format!(
                                "oid fanout out of order: fanout[{i}] = {prev:x} > {value:x} = fanout[{}]",
                                i + 1
                            ));
                            break;
                        }
                        prev = value;
                    }
                    missing("OID fanout")
                } else {
                    Error::corrupt("oid fanout out of order")
                }
            })
        })?;
        let count = fan.count(&data)?;
        let names = chunks.names.ok_or_else(|| missing("OID lookup"))?;
        let offsets = chunks.offsets.ok_or_else(|| missing("object offsets"))?;
        let large = chunks.large;
        if count.checked_mul(H::LEN) != Some(names.len()) {
            return Err(malformed("OID lookup", "multi-pack-index OID lookup chunk is the wrong size"));
        }
        if count.checked_mul(8) != Some(offsets.len()) {
            return Err(malformed("object offsets", "multi-pack-index object offset chunk is the wrong size"));
        }
        if large.len() % 8 != 0 {
            return Err(invalid());
        }
        let mut unavailable = std::collections::BTreeMap::new();
        let mut first_missing = None;
        let packs = data.with(pack_names, |raw| {
            let mut packs = Vec::with_capacity(count_packs.min(slots.len()).min(raw.len() / 2));
            let mut pack = PathBuf::new();
            let mut previous = None;
            let mut rest = raw;
            for _ in 0..count_packs {
                let nul = memchr::memchr(0, rest)
                    .ok_or_else(|| Error::corrupt("multi-pack-index pack-name chunk is too short"))?;
                let (name, tail) = rest.split_at(nul);
                rest = tail.strip_prefix(&[0]).ok_or_else(invalid)?;
                if name.is_empty() || name.contains(&b'/') {
                    return Err(invalid());
                }
                if version == 1
                    && let Some(old) = previous
                    && old >= name
                {
                    return Err(Error::corrupt(format!(
                        "multi-pack-index pack names out of order: '{}' before '{}'",
                        String::from_utf8_lossy(old),
                        String::from_utf8_lossy(name)
                    )));
                }
                previous = Some(name);
                super::pack::set_pack_path(&mut pack, dir, OsStr::from_bytes(name));
                let slot = slots.get(pack.as_path()).copied();
                if slot.is_none() && first_missing.is_none() {
                    first_missing = Some(OsStr::from_bytes(name).to_owned());
                }
                // Keep diagnostics lazy: an unavailable pack matters only
                // when a requested object actually points into it.
                if slot.is_none()
                    && let Some(report) = report
                    && pack.is_file()
                {
                    unavailable.insert(packs.len(), Unavailable { report, pack: std::mem::take(&mut pack) });
                }
                packs.push(slot);
            }
            Ok(packs)
        })?;
        Ok(Some(Self { data, packs, first_missing, unavailable, names, offsets, large, count, fan }))
    }
    fn find<H: HashKind>(&self, id: &Id<H>, batch: bool) -> Result<Option<(usize, u64)>> {
        let (row, matched) = self.fan.search(&self.data, id.as_bytes(), self.names.start, H::LEN)?;
        if !matched {
            return Ok(None);
        }
        let pair = self.data.read::<8>(self.offsets.start + row * 8)?;
        let slot = word(&pair, 0)?;
        let Some(pack) = *self.packs.get(slot).ok_or_else(|| {
            if batch {
                Error::invalid(format!("bad pack-int-id: {slot} ({} total packs)", self.packs.len()))
            } else {
                invalid()
            }
        })?
        else {
            if let Some(Unavailable { report, pack }) = self.unavailable.get(&slot) {
                report(&format!("packfile {} index unavailable", display_path(pack).display()));
            }
            return Ok(None);
        };
        let off = word(&pair, 4)?;
        let offset = if !self.large.is_empty() && off >= 0x8000_0000 {
            let slot = off & 0x7fff_ffff;
            if slot >= self.large.len() / 8 {
                return Err(invalid());
            }
            u64::from_be_bytes(self.data.read(self.large.start + slot * 8)?)
        } else {
            off as u64
        };
        Ok(Some((pack, offset)))
    }
}
