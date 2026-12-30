mod write;
use super::{
    pack::Slot,
    table::{Fanout, Table},
};
use fori_core::{Error, HashKind, Id, Result};
use std::{collections::HashMap, ops::Range, os::unix::ffi::OsStrExt, path::Path};

struct Unavailable {
    report: fn(&str),
    pack: std::path::PathBuf,
}

pub(super) struct MultiIndex {
    layers: Vec<Layer>,
    pub(super) incremental: bool,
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
    pub(super) fn load<H: HashKind>(&self, dir: &Path, indexes: &[Slot<H>]) -> Result<Option<MultiIndex>> {
        match self {
            Self::Strict => MultiIndex::read(dir, indexes, None, false),
            Self::Disabled => Ok(None),
            Self::Display(report) => {
                MultiIndex::read(dir, indexes, Some(*report), false).map_err(|err| match err.reason() {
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

// Match full paths once per chain. Repeated slots still resolve to the first
// catalog entry, without opening an index or scanning the catalog per name.
fn pack_slots<H: HashKind>(indexes: &[Slot<H>]) -> HashMap<&Path, usize> {
    let mut slots = HashMap::with_capacity(indexes.len());
    for (i, index) in indexes.iter().enumerate() {
        slots.entry(index.path.as_path()).or_insert(i);
    }
    slots
}

#[test]
fn pack_slots_distinguish_stores_without_opening_indexes() {
    let indexes = ["local/p.pack", "other/p.pack", "local/p.pack"].map(|p| Slot::<fori_core::Sha1>::new(p.into()));
    let slots = pack_slots(&indexes);
    assert_eq!(slots.get(Path::new("local/p.pack")), Some(&0));
    assert_eq!(slots.get(Path::new("other/p.pack")), Some(&1));
    assert_eq!(slots.get(Path::new("unknown/p.pack")), None);
    assert!(indexes.iter().all(|index| index.loaded().is_none()));
}

impl MultiIndex {
    #[cfg(test)]
    pub(super) fn bytes_read(&self) -> usize {
        self.layers.iter().map(|layer| layer.data.bytes_read()).sum()
    }
    pub(super) fn load<H: HashKind>(dir: &Path, indexes: &[Slot<H>]) -> Result<Option<Self>> {
        Self::read(dir, indexes, None, true)
    }

    fn read<H: HashKind>(
        dir: &Path,
        indexes: &[Slot<H>],
        report: Option<fn(&str)>,
        verify: bool,
    ) -> Result<Option<Self>> {
        // Both probes usually miss. Keep the same path buffer through a
        // chain retry, but always reopen the file to observe a new layer set.
        const INDEX: &str = "multi-pack-index";
        const CHAIN: &str = "multi-pack-index-chain";
        let mut path = std::path::PathBuf::with_capacity(dir.as_os_str().len() + INDEX.len() + CHAIN.len() + 4);
        path.push(dir);
        path.push(INDEX);
        if let Some(data) = Table::open(&path)? {
            return Ok(Layer::read::<H>(dir, &path, data, &pack_slots(indexes), report)?
                .map(|layer| Self { layers: vec![layer], incremental: false }));
        }
        // A writer can retire a layer between reading the chain and opening it.
        // Only an explicit verification needs the index itself to be usable.
        path.set_extension("d");
        path.push(CHAIN);
        match Self::chain(dir, &path, indexes, report) {
            Err(_) if !verify => Self::chain(dir, &path, indexes, report).or_else(|err| {
                eprintln!("warning: ignoring multi-pack-index chain: {err}");
                Ok(None)
            }),
            result => result,
        }
    }

    fn chain<H: HashKind>(
        dir: &Path,
        chain: &Path,
        indexes: &[Slot<H>],
        report: Option<fn(&str)>,
    ) -> Result<Option<Self>> {
        let Some(table) = Table::open(chain)? else { return Ok(None) };
        let directory = chain.parent().ok_or_else(invalid)?;
        let raw = table.all()?.strip_suffix(b"\n").ok_or_else(invalid)?;
        let mut seen = std::collections::HashSet::new();
        let mut layers = Vec::new();
        let slots = pack_slots(indexes);
        for line in raw.split(|&b| b == b'\n') {
            let sum = Id::<H>::from_hex(line).ok_or_else(invalid)?;
            if !seen.insert(sum) {
                return Err(invalid());
            }
            let path = directory.join(format!("multi-pack-index-{sum}.midx"));
            let data = Table::open(&path)?.ok_or_else(invalid)?;
            let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
            data.with(end..data.len(), |trailer| if trailer == sum.as_bytes() { Ok(()) } else { Err(invalid()) })?;
            layers.push(Layer::read::<H>(dir, &path, data, &slots, report)?.ok_or_else(invalid)?);
        }
        Ok(Some(Self { layers, incremental: true }))
    }

    pub(super) fn bulk(&self) -> Result<()> {
        for layer in &self.layers {
            layer.data.all()?;
        }
        Ok(())
    }

    pub(super) fn find<H: HashKind>(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        for layer in &self.layers {
            match layer.find(id) {
                Ok(None) => (),
                Err(err) if self.incremental => {
                    eprintln!("warning: ignoring multi-pack-index layer: {err}");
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
        slots: &HashMap<&Path, usize>,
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
            let mut packs = Vec::new();
            let mut previous = None;
            let mut rest = raw;
            for _ in 0..count_packs {
                let nul = rest
                    .iter()
                    .position(|&b| b == 0)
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
                let pack = dir.join(std::ffi::OsStr::from_bytes(name)).with_extension("pack");
                let slot = slots.get(pack.as_path()).copied();
                if slot.is_none() && first_missing.is_none() {
                    first_missing = Some(std::ffi::OsStr::from_bytes(name).to_owned());
                }
                // Keep diagnostics lazy: an unavailable pack matters only
                // when a requested object actually points into it.
                if slot.is_none()
                    && let Some(report) = report
                    && pack.is_file()
                {
                    unavailable.insert(packs.len(), Unavailable { report, pack });
                }
                packs.push(slot);
            }
            Ok(packs)
        })?;
        Ok(Some(Self { data, packs, first_missing, unavailable, names, offsets, large, count, fan }))
    }
    fn find<H: HashKind>(&self, id: &Id<H>) -> Result<Option<(usize, u64)>> {
        let (row, matched) = self.fan.search(&self.data, id.as_bytes(), self.names.start, H::LEN)?;
        if !matched {
            return Ok(None);
        }
        let pair = self.data.read::<8>(self.offsets.start + row * 8)?;
        let slot = word(&pair, 0)?;
        let Some(pack) = *self.packs.get(slot).ok_or_else(invalid)? else {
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
