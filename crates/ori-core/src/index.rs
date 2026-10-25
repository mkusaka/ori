use std::fs;
use std::path::Path;

use crate::hash::HashKind;
use crate::{Error, ObjectId, Result};

const HEADER_SIZE: usize = 12;
const ENTRY_ASSUME_VALID: u16 = 0x8000;
const ENTRY_EXTENDED: u16 = 0x4000;
const ENTRY_STAGE: u16 = 0x3000;
const ENTRY_NAME_LENGTH: u16 = 0x0fff;
const EXT_SKIP_WORKTREE: u16 = 0x4000;
const EXT_INTENT_TO_ADD: u16 = 0x2000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryFlags {
    pub stage: u8,
    pub assume_valid: bool,
    pub extended: bool,
    pub intent_to_add: bool,
    pub skip_worktree: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub ctime_seconds: u32,
    pub ctime_nanoseconds: u32,
    pub mtime_seconds: u32,
    pub mtime_nanoseconds: u32,
    pub dev: u32,
    pub ino: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
    pub oid: ObjectId,
    pub flags: EntryFlags,
    pub path: Vec<u8>,
}

impl IndexEntry {
    pub fn stage(&self) -> u8 {
        self.flags.stage
    }
}

/// A recognized extension keeps its exact payload. The signature is represented
/// by the variant, so callers can distinguish format features without parsing
/// data that belongs to another subsystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexExtension {
    CacheTree(Vec<u8>),
    ResolveUndo(Vec<u8>),
    Link(Vec<u8>),
    UntrackedCache(Vec<u8>),
    FsMonitor(Vec<u8>),
    EndOfIndex(Vec<u8>),
    IndexEntryOffsetTable(Vec<u8>),
    SparseDirectory(Vec<u8>),
    Unknown { signature: [u8; 4], data: Vec<u8> },
}

impl IndexExtension {
    pub fn signature(&self) -> [u8; 4] {
        match self {
            Self::CacheTree(_) => *b"TREE",
            Self::ResolveUndo(_) => *b"REUC",
            Self::Link(_) => *b"link",
            Self::UntrackedCache(_) => *b"UNTR",
            Self::FsMonitor(_) => *b"FSMN",
            Self::EndOfIndex(_) => *b"EOIE",
            Self::IndexEntryOffsetTable(_) => *b"IEOT",
            Self::SparseDirectory(_) => *b"sdir",
            Self::Unknown { signature, .. } => *signature,
        }
    }

    pub fn data(&self) -> &[u8] {
        match self {
            Self::CacheTree(d)
            | Self::ResolveUndo(d)
            | Self::Link(d)
            | Self::UntrackedCache(d)
            | Self::FsMonitor(d)
            | Self::EndOfIndex(d)
            | Self::IndexEntryOffsetTable(d)
            | Self::SparseDirectory(d)
            | Self::Unknown { data: d, .. } => d,
        }
    }

    fn from_parts(signature: [u8; 4], data: Vec<u8>) -> Self {
        match &signature {
            b"TREE" => Self::CacheTree(data),
            b"REUC" => Self::ResolveUndo(data),
            b"link" => Self::Link(data),
            b"UNTR" => Self::UntrackedCache(data),
            b"FSMN" => Self::FsMonitor(data),
            b"EOIE" => Self::EndOfIndex(data),
            b"IEOT" => Self::IndexEntryOffsetTable(data),
            b"sdir" => Self::SparseDirectory(data),
            _ => Self::Unknown { signature, data },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    version: u32,
    entries: Vec<IndexEntry>,
    extensions: Vec<IndexExtension>,
}

/// In-memory representation of a Git index file.
#[derive(Clone, Debug)]
pub struct Index {
    pub version: u32,
    pub entries: Vec<IndexEntry>,
    pub extensions: Vec<IndexExtension>,
    hash_kind: HashKind,
    source: Option<Vec<u8>>,
    snapshot: Option<Snapshot>,
}

impl Index {
    pub fn new(version: u32, hash_kind: HashKind) -> Result<Self> {
        check_version(version)?;
        Ok(Self {
            version,
            entries: Vec::new(),
            extensions: Vec::new(),
            hash_kind,
            source: None,
            snapshot: None,
        })
    }

    pub fn hash_kind(&self) -> HashKind {
        self.hash_kind
    }

    /// Decode an index, inferring the hash kind from a non-zero checksum or
    /// from the structural length when `index.skipHash` produced zeroes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_SIZE + HashKind::Sha1.size() {
            return Err(Error::fatal("index file corrupt"));
        }
        let mut zero_trailer_error = None;
        for kind in [HashKind::Sha1, HashKind::Sha256] {
            if bytes.len() >= HEADER_SIZE + kind.size() {
                let hash_at = bytes.len() - kind.size();
                let trailer = &bytes[hash_at..];
                let is_zero = trailer.iter().all(|b| *b == 0);
                if is_zero {
                    match Self::decode_with_hash(bytes, kind) {
                        Ok(index) => return Ok(index),
                        Err(error) => zero_trailer_error = Some(error),
                    }
                } else if kind.digest(&bytes[..hash_at]) == trailer {
                    return Self::decode_with_hash(bytes, kind);
                }
            }
        }
        Err(zero_trailer_error
            .unwrap_or_else(|| Error::fatal("index file corrupt: checksum mismatch")))
    }

    /// Decode an index when its repository's hash algorithm is already known.
    pub fn decode_with_hash(bytes: &[u8], hash_kind: HashKind) -> Result<Self> {
        let trailer_size = hash_kind.size();
        if bytes.len() < HEADER_SIZE + trailer_size {
            return Err(Error::fatal("index file corrupt"));
        }
        let hash_at = bytes.len() - trailer_size;
        let trailer = &bytes[hash_at..];
        if !trailer.iter().all(|b| *b == 0) && hash_kind.digest(&bytes[..hash_at]) != trailer {
            return Err(Error::fatal("index file corrupt: checksum mismatch"));
        }
        if &bytes[..4] != b"DIRC" {
            return Err(Error::fatal("index file corrupt"));
        }
        let version = read_u32(bytes, 4)?;
        check_version(version)?;
        let count = read_u32(bytes, 8)? as usize;
        let mut at = HEADER_SIZE;
        let mut entries = Vec::with_capacity(count.min(1_000_000));
        let mut previous_path = Vec::new();
        for _ in 0..count {
            let start = at;
            let entry = parse_entry(bytes, &mut at, hash_at, hash_kind, version, &previous_path)?;
            if let Some(last) = entries.last()
                && compare_entries(last, &entry).is_gt()
            {
                return Err(Error::fatal("index file corrupt"));
            }
            previous_path.clone_from(&entry.path);
            entries.push(entry);
            if at <= start {
                return Err(Error::fatal("index file corrupt"));
            }
        }
        let mut extensions = Vec::new();
        while at < hash_at {
            if hash_at - at < 8 {
                return Err(Error::fatal("index file corrupt"));
            }
            let signature: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
            let size = read_u32(bytes, at + 4)? as usize;
            at += 8;
            let end = at.checked_add(size).ok_or_else(corrupt)?;
            if end > hash_at {
                return Err(Error::fatal("index file corrupt"));
            }
            let known = is_known_signature(&signature);
            if !known && !signature[0].is_ascii_uppercase() {
                let signature = String::from_utf8_lossy(&signature);
                return Err(Error::Exit(
                    128,
                    format!(
                        "error: index uses {signature} extension, which we do not understand\nfatal: index file corrupt"
                    ),
                ));
            }
            extensions.push(IndexExtension::from_parts(
                signature,
                bytes[at..end].to_vec(),
            ));
            at = end;
        }
        if entries.iter().any(|entry| entry.path.is_empty())
            && !extensions
                .iter()
                .any(|extension| extension.signature() == *b"link")
        {
            return Err(corrupt());
        }
        let mut index = Self {
            version,
            entries,
            extensions,
            hash_kind,
            source: Some(bytes.to_vec()),
            snapshot: None,
        };
        index.refresh_snapshot();
        Ok(index)
    }

    /// Read an index from disk. A split index is transparently resolved using
    /// the adjacent `sharedindex.<oid>` file while its wire representation is
    /// retained for byte-exact rewriting.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bytes = fs::read(path)?;
        let mut index = Self::decode(&bytes)?;
        if index.extensions.iter().any(|e| e.signature() == *b"link") {
            index.resolve_split_index(path)?;
            index.refresh_snapshot();
        }
        Ok(index)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if let (Some(source), Some(snapshot)) = (&self.source, &self.snapshot)
            && snapshot.version == self.version
            && snapshot.entries == self.entries
            && snapshot.extensions == self.extensions
        {
            return Ok(source.clone());
        }
        self.encode_with_skip_hash(false)
    }

    /// Encode with Git's `index.skipHash` trailer policy. When enabled, the
    /// checksum-width trailer is all zeroes instead of a digest.
    pub fn encode_with_skip_hash(&self, skip_hash: bool) -> Result<Vec<u8>> {
        if let (Some(source), Some(snapshot)) = (&self.source, &self.snapshot)
            && snapshot.version == self.version
            && snapshot.entries == self.entries
            && snapshot.extensions == self.extensions
        {
            let hash_at = source.len() - self.hash_kind.size();
            let source_skips_hash = source[hash_at..].iter().all(|byte| *byte == 0);
            if source_skips_hash == skip_hash {
                return Ok(source.clone());
            }
        }
        check_version(self.version)?;
        if self.entries.iter().any(|e| e.oid.kind() != self.hash_kind) {
            return Err(Error::fatal("index entry object name has wrong hash kind"));
        }
        let count = u32::try_from(self.entries.len())
            .map_err(|_| Error::fatal("too many index entries"))?;
        let mut out = Vec::new();
        out.extend_from_slice(b"DIRC");
        push_u32(&mut out, self.version);
        push_u32(&mut out, count);
        let mut previous_path = Vec::new();
        for entry in &self.entries {
            validate_entry(entry, self.version)?;
            encode_entry(&mut out, entry, self.version, &previous_path)?;
            previous_path.clone_from(&entry.path);
        }
        let unchanged = self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.version == self.version
                && snapshot.entries == self.entries
                && snapshot.extensions == self.extensions
        });
        let invalidate_derived = self.source.is_some() && !unchanged;
        for extension in &self.extensions {
            let signature = extension.signature();
            // These extensions cache entry-derived data. A changed index drops
            // them rather than emit stale metadata.
            if invalidate_derived
                && matches!(
                    &signature,
                    b"TREE" | b"REUC" | b"UNTR" | b"FSMN" | b"EOIE" | b"IEOT"
                )
            {
                continue;
            }
            // A split-index delta no longer describes the resolved entries.
            if signature == *b"link" && invalidate_derived {
                continue;
            }
            let length = u32::try_from(extension.data().len())
                .map_err(|_| Error::fatal("index extension too large"))?;
            out.extend_from_slice(&signature);
            push_u32(&mut out, length);
            out.extend_from_slice(extension.data());
        }
        if skip_hash {
            out.resize(out.len() + self.hash_kind.size(), 0);
        } else {
            let checksum = self.hash_kind.digest(&out);
            out.extend_from_slice(&checksum);
        }
        Ok(out)
    }

    /// Find an entry by its byte path and merge stage.
    pub fn find(&self, path: &[u8], stage: u8) -> Option<&IndexEntry> {
        self.entries
            .binary_search_by(|entry| {
                entry
                    .path
                    .as_slice()
                    .cmp(path)
                    .then(entry.stage().cmp(&stage))
            })
            .ok()
            .map(|i| &self.entries[i])
    }

    /// Iterate entries immediately contained in a directory. The empty path
    /// iterates all entries; a non-empty path is treated as a directory name.
    pub fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> impl Iterator<Item = &'a IndexEntry> + 'a {
        let prefix = prefix.to_vec();
        self.entries
            .iter()
            .filter(move |entry| entry.path.starts_with(&prefix))
    }

    /// Iterate all entries below a directory (recursively), using byte paths.
    pub fn iter_directory<'a>(
        &'a self,
        directory: &[u8],
    ) -> impl Iterator<Item = &'a IndexEntry> + 'a {
        let mut prefix = directory.to_vec();
        if !prefix.is_empty() && !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        self.entries
            .iter()
            .filter(move |entry| entry.path.starts_with(&prefix))
    }

    /// Insert or replace an entry while preserving Git's path/stage order.
    pub fn insert(&mut self, entry: IndexEntry) -> Result<Option<IndexEntry>> {
        if entry.oid.kind() != self.hash_kind {
            return Err(Error::fatal("index entry object name has wrong hash kind"));
        }
        validate_entry(&entry, self.version)?;
        if self.entries.iter().any(|existing| {
            entry.stage() == 0
                && existing.stage() == 0
                && existing.path != entry.path
                && (entry
                    .path
                    .starts_with(&[existing.path.as_slice(), b"/"].concat())
                    || existing
                        .path
                        .starts_with(&[entry.path.as_slice(), b"/"].concat()))
        }) {
            return Err(Error::fatal(
                "invalid path: file/directory conflict in index",
            ));
        }
        let key = (entry.path.as_slice(), entry.stage());
        match self.entries.binary_search_by(|existing| {
            existing
                .path
                .as_slice()
                .cmp(key.0)
                .then(existing.stage().cmp(&key.1))
        }) {
            Ok(position) => Ok(Some(std::mem::replace(&mut self.entries[position], entry))),
            Err(position) => {
                self.entries.insert(position, entry);
                Ok(None)
            }
        }
    }

    /// Remove and return an entry with the given byte path and stage.
    pub fn remove(&mut self, path: &[u8], stage: u8) -> Option<IndexEntry> {
        let position = self
            .entries
            .binary_search_by(|entry| {
                entry
                    .path
                    .as_slice()
                    .cmp(path)
                    .then(entry.stage().cmp(&stage))
            })
            .ok()?;
        Some(self.entries.remove(position))
    }

    fn refresh_snapshot(&mut self) {
        self.snapshot = Some(Snapshot {
            version: self.version,
            entries: self.entries.clone(),
            extensions: self.extensions.clone(),
        });
    }

    fn resolve_split_index(&mut self, index_path: &Path) -> Result<()> {
        let link = self
            .extensions
            .iter()
            .find(|e| e.signature() == *b"link")
            .unwrap();
        let data = link.data();
        let oid_size = self.hash_kind.size();
        if data.len() < oid_size {
            return Err(Error::fatal("index file corrupt"));
        }
        let oid = ObjectId::from_bytes(self.hash_kind, &data[..oid_size])?;
        if oid.is_null() {
            return Ok(());
        }
        let shared_path = index_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("sharedindex.{}", oid.to_hex()));
        let shared = Self::decode_with_hash(&fs::read(&shared_path)?, self.hash_kind)?;
        let mut at = oid_size;
        let deleted = Ewah::parse(data, &mut at, shared.entries.len())?;
        let replaced = Ewah::parse(data, &mut at, shared.entries.len())?;
        if at != data.len() {
            return Err(Error::fatal("index file corrupt"));
        }
        let replacement_count = replaced.bits.iter().filter(|b| **b).count();
        if replacement_count > self.entries.len() {
            return Err(Error::fatal("index file corrupt"));
        }
        let mut replacement_iter = self.entries[..replacement_count].iter();
        let mut resolved = Vec::with_capacity(shared.entries.len() + self.entries.len());
        for (position, original) in shared.entries.iter().enumerate() {
            let is_replaced = replaced.get(position);
            let is_deleted = deleted.get(position);
            if is_replaced {
                let mut entry = replacement_iter.next().ok_or_else(corrupt)?.clone();
                if entry.path.is_empty() {
                    entry.path.clone_from(&original.path);
                }
                resolved.push(entry);
            } else if !is_deleted {
                resolved.push(original.clone());
            }
        }
        resolved.extend_from_slice(&self.entries[replacement_count..]);
        resolved.sort_by(compare_entries);
        self.entries = resolved;
        Ok(())
    }
}

fn check_version(version: u32) -> Result<()> {
    if (2..=4).contains(&version) {
        Ok(())
    } else {
        Err(Error::fatal(format!(
            "index version {version} not supported"
        )))
    }
}

fn corrupt() -> Error {
    Error::fatal("index file corrupt")
}

fn is_known_signature(signature: &[u8; 4]) -> bool {
    matches!(
        signature,
        b"TREE" | b"REUC" | b"link" | b"UNTR" | b"FSMN" | b"EOIE" | b"IEOT" | b"sdir"
    )
}

fn compare_entries(left: &IndexEntry, right: &IndexEntry) -> std::cmp::Ordering {
    left.path
        .cmp(&right.path)
        .then(left.stage().cmp(&right.stage()))
}

fn validate_entry(entry: &IndexEntry, version: u32) -> Result<()> {
    if entry.flags.stage > 3 || entry.path.is_empty() || entry.path.contains(&0) {
        return Err(Error::fatal("invalid index entry"));
    }
    if entry.flags.extended && version < 3 {
        return Err(Error::fatal("extended index flags require version 3"));
    }
    if (entry.flags.intent_to_add || entry.flags.skip_worktree) && !entry.flags.extended {
        return Err(Error::fatal(
            "extended index flags require the extended flag",
        ));
    }
    Ok(())
}

fn parse_entry(
    bytes: &[u8],
    at: &mut usize,
    hash_at: usize,
    hash_kind: HashKind,
    version: u32,
    previous_path: &[u8],
) -> Result<IndexEntry> {
    let start = *at;
    let mut stat = [0u32; 10];
    for value in &mut stat {
        *value = take_u32(bytes, at, hash_at)?;
    }
    let oid_end = at.checked_add(hash_kind.size()).ok_or_else(corrupt)?;
    if oid_end > hash_at {
        return Err(corrupt());
    }
    let oid = ObjectId::from_bytes(hash_kind, &bytes[*at..oid_end])?;
    *at = oid_end;
    let raw_flags = take_u16(bytes, at, hash_at)?;
    let extended = raw_flags & ENTRY_EXTENDED != 0;
    let mut intent_to_add = false;
    let mut skip_worktree = false;
    if extended {
        if version < 3 {
            return Err(corrupt());
        }
        let ext_flags = take_u16(bytes, at, hash_at)?;
        skip_worktree = ext_flags & EXT_SKIP_WORKTREE != 0;
        intent_to_add = ext_flags & EXT_INTENT_TO_ADD != 0;
    }
    let path = if version == 4 {
        let strip = read_ofs_varint(bytes, at, hash_at)?;
        if strip > previous_path.len() {
            return Err(corrupt());
        }
        let nul = bytes[*at..hash_at]
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(corrupt)?
            + *at;
        let mut path = previous_path[..previous_path.len() - strip].to_vec();
        path.extend_from_slice(&bytes[*at..nul]);
        *at = nul + 1;
        path
    } else {
        let nul = bytes[*at..hash_at]
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(corrupt)?
            + *at;
        let path = bytes[*at..nul].to_vec();
        *at = nul + 1;
        let relative = *at - start;
        let padding = (8 - relative % 8) % 8;
        let end = at.checked_add(padding).ok_or_else(corrupt)?;
        if end > hash_at || bytes[*at..end].iter().any(|b| *b != 0) {
            return Err(corrupt());
        }
        *at = end;
        path
    };
    let name_length = (raw_flags & ENTRY_NAME_LENGTH) as usize;
    if (name_length < ENTRY_NAME_LENGTH as usize && name_length != path.len()) || path.contains(&0)
    {
        return Err(corrupt());
    }
    Ok(IndexEntry {
        ctime_seconds: stat[0],
        ctime_nanoseconds: stat[1],
        mtime_seconds: stat[2],
        mtime_nanoseconds: stat[3],
        dev: stat[4],
        ino: stat[5],
        mode: stat[6],
        uid: stat[7],
        gid: stat[8],
        size: stat[9],
        oid,
        flags: EntryFlags {
            stage: ((raw_flags & ENTRY_STAGE) >> 12) as u8,
            assume_valid: raw_flags & ENTRY_ASSUME_VALID != 0,
            extended,
            intent_to_add,
            skip_worktree,
        },
        path,
    })
}

fn encode_entry(
    out: &mut Vec<u8>,
    entry: &IndexEntry,
    version: u32,
    previous_path: &[u8],
) -> Result<()> {
    let start = out.len();
    for value in [
        entry.ctime_seconds,
        entry.ctime_nanoseconds,
        entry.mtime_seconds,
        entry.mtime_nanoseconds,
        entry.dev,
        entry.ino,
        entry.mode,
        entry.uid,
        entry.gid,
        entry.size,
    ] {
        push_u32(out, value);
    }
    out.extend_from_slice(entry.oid.as_bytes());
    let name_length = entry.path.len().min(ENTRY_NAME_LENGTH as usize) as u16;
    let flags = (if entry.flags.assume_valid {
        ENTRY_ASSUME_VALID
    } else {
        0
    }) | (if entry.flags.extended {
        ENTRY_EXTENDED
    } else {
        0
    }) | (u16::from(entry.flags.stage) << 12)
        | name_length;
    push_u16(out, flags);
    if entry.flags.extended {
        let ext = (if entry.flags.skip_worktree {
            EXT_SKIP_WORKTREE
        } else {
            0
        }) | (if entry.flags.intent_to_add {
            EXT_INTENT_TO_ADD
        } else {
            0
        });
        push_u16(out, ext);
    }
    if version == 4 {
        let common = previous_path
            .iter()
            .zip(entry.path.iter())
            .take_while(|(a, b)| a == b)
            .count();
        encode_ofs_varint(out, previous_path.len() - common);
        out.extend_from_slice(&entry.path[common..]);
        out.push(0);
    } else {
        out.extend_from_slice(&entry.path);
        out.push(0);
        while !(out.len() - start).is_multiple_of(8) {
            out.push(0);
        }
    }
    Ok(())
}

fn read_ofs_varint(bytes: &[u8], at: &mut usize, end: usize) -> Result<usize> {
    if *at >= end {
        return Err(corrupt());
    }
    let mut byte = bytes[*at];
    *at += 1;
    let mut value = usize::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        if *at >= end || value > (usize::MAX >> 7) - 1 {
            return Err(corrupt());
        }
        value = ((value + 1) << 7) | usize::from(bytes[*at] & 0x7f);
        byte = bytes[*at];
        *at += 1;
    }
    Ok(value)
}

fn encode_ofs_varint(out: &mut Vec<u8>, mut value: usize) {
    let mut bytes = [0u8; 10];
    let mut position = bytes.len() - 1;
    bytes[position] = (value & 0x7f) as u8;
    while value > 0x7f {
        value >>= 7;
        value -= 1;
        position -= 1;
        bytes[position] = ((value & 0x7f) as u8) | 0x80;
    }
    out.extend_from_slice(&bytes[position..]);
}

#[derive(Debug)]
struct Ewah {
    bits: Vec<bool>,
}

impl Ewah {
    fn parse(data: &[u8], at: &mut usize, max_bits: usize) -> Result<Self> {
        let bit_size = take_u32(data, at, data.len())? as usize;
        let word_count = take_u32(data, at, data.len())? as usize;
        if bit_size > max_bits || word_count > data.len() / 8 {
            return Err(corrupt());
        }
        let byte_count = word_count.checked_mul(8).ok_or_else(corrupt)?;
        let words_end = at.checked_add(byte_count).ok_or_else(corrupt)?;
        if words_end.checked_add(4).ok_or_else(corrupt)? > data.len() {
            return Err(corrupt());
        }
        let mut words = Vec::with_capacity(word_count);
        while *at < words_end {
            words.push(take_u64(data, at, words_end)?);
        }
        let rlw = take_u32(data, at, data.len())? as usize;
        if (word_count == 0 && rlw != 0) || (word_count > 0 && rlw >= word_count) {
            return Err(corrupt());
        }
        let mut bits = Vec::with_capacity(bit_size);
        let mut index = 0;
        while index < words.len() {
            let header = words[index];
            index += 1;
            let run_bit = header & 1 != 0;
            let run_length = ((header >> 1) & 0xffff_ffff) as usize;
            let literal_count = (header >> 33) as usize;
            if run_length > bit_size.saturating_sub(bits.len()) {
                return Err(corrupt());
            }
            bits.extend(std::iter::repeat_n(run_bit, run_length));
            let literal_end = index.checked_add(literal_count).ok_or_else(corrupt)?;
            if literal_end > words.len() {
                return Err(corrupt());
            }
            for &word in &words[index..literal_end] {
                for bit in 0..64 {
                    if bits.len() == bit_size {
                        break;
                    }
                    bits.push(word & (1u64 << bit) != 0);
                }
            }
            index = literal_end;
        }
        if bits.len() != bit_size {
            return Err(corrupt());
        }
        Ok(Self { bits })
    }

    fn get(&self, position: usize) -> bool {
        self.bits.get(position).copied().unwrap_or(false)
    }
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32> {
    let data = bytes.get(at..at + 4).ok_or_else(corrupt)?;
    Ok(u32::from_be_bytes(data.try_into().unwrap()))
}

fn take_u32(bytes: &[u8], at: &mut usize, end: usize) -> Result<u32> {
    if at.checked_add(4).ok_or_else(corrupt)? > end {
        return Err(corrupt());
    }
    let value = read_u32(bytes, *at)?;
    *at += 4;
    Ok(value)
}

fn take_u16(bytes: &[u8], at: &mut usize, end: usize) -> Result<u16> {
    if at.checked_add(2).ok_or_else(corrupt)? > end {
        return Err(corrupt());
    }
    let value = u16::from_be_bytes(bytes[*at..*at + 2].try_into().unwrap());
    *at += 2;
    Ok(value)
}

fn take_u64(bytes: &[u8], at: &mut usize, end: usize) -> Result<u64> {
    if at.checked_add(8).ok_or_else(corrupt)? > end {
        return Err(corrupt());
    }
    let value = u64::from_be_bytes(bytes[*at..*at + 8].try_into().unwrap());
    *at += 8;
    Ok(value)
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
