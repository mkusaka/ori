use crate::Config;
use fori_core::{Error, FsyncMethod, Result};

#[derive(Debug, Clone, Copy)]
pub struct Storage {
    pub fsync_method: FsyncMethod,
    pub fsync_loose: bool,
    pub fsync_pack: bool,
    pub fsync_pack_metadata: bool,
    pub fsync_commit_graph: bool,
    pub fsync_index: bool,
    pub fsync_reference: bool,
    pub write_reverse_index: bool,
    pub loose_compression: i32,
    pub pack_compression: i32,
    pub shared_repository: i32,
    pub delta_cache_bytes: Option<usize>,
    pub pack_threads: Option<usize>,
}
const LOOSE: u8 = 1;
const PACK: u8 = 2;
const META: u8 = 4;
const GRAPH: u8 = 8;
const INDEX: u8 = 16;
const REF: u8 = 32;
const OBJECTS: u8 = LOOSE | PACK;
const DERIVED: u8 = META | GRAPH;
const COMMITTED: u8 = OBJECTS | REF;
// Component groups from Git write-or-die.h and environment.c.
const COMPONENTS: &[(&[u8], u8)] = &[
    (b"loose-object", LOOSE),
    (b"pack", PACK),
    (b"pack-metadata", META),
    (b"commit-graph", GRAPH),
    (b"index", INDEX),
    (b"objects", OBJECTS),
    (b"reference", REF),
    (b"derived-metadata", DERIVED),
    (b"committed", COMMITTED),
    (b"added", COMMITTED | INDEX),
    (b"all", COMMITTED | INDEX | DERIVED),
];
fn durability(config: &Config) -> Result<u8> {
    let mut defaults = PACK | DERIVED;
    let mut add = 0;
    let mut remove = 0;
    if let Some(value) = config.raw("core.fsync") {
        let text = value.ok_or_else(|| Error::invalid("missing core.fsync value"))?;
        let mut parts = text.split(|c| *c == b',').peekable();
        while let Some(part) = parts.next() {
            let part = part.trim_ascii_start();
            if part.is_empty() {
                continue;
            }
            if part == b"none" {
                if parts.peek().is_none() {
                    defaults = 0
                }
                continue;
            }
            let name = part.strip_prefix(b"-").unwrap_or(part);
            if name.is_empty() {
                return Err(Error::invalid("empty core.fsync component"));
            }
            let mut bits = 0;
            for &(candidate, mask) in COMPONENTS {
                if candidate.starts_with(name) {
                    bits |= mask
                }
            }
            if bits == 0 {
                return Err(Error::unsupported("core.fsync component"));
            }
            if part.starts_with(b"-") { remove |= bits } else { add |= bits }
        }
    }
    if config.boolean("core.fsyncobjectfiles", false)? {
        add |= LOOSE
    }
    Ok((defaults & !remove) | add)
}
fn shared(config: &Config) -> Result<i32> {
    let Some(v) = config.raw("core.sharedrepository") else { return Ok(0) };
    match v {
        None | Some(b"group") => Ok(0o660),
        Some(b"all" | b"world" | b"everybody") => Ok(0o664),
        Some(b"umask") => Ok(0),
        Some(v) => match std::str::from_utf8(v).ok().and_then(|s| i32::from_str_radix(s, 8).ok()) {
            Some(0) => Ok(0),
            Some(1) => Ok(0o660),
            Some(2) => Ok(0o664),
            Some(n) if n & 0o600 == 0o600 => Ok(-(n & 0o666)),
            Some(_) => Err(Error::invalid("shared mode needs owner read/write")),
            None => Ok(if crate::config::boolean(Some(v))? { 0o660 } else { 0 }),
        },
    }
}
fn compression(config: &Config, key: &str) -> Result<Option<i32>> {
    match config.optional_integer(key)? {
        None => Ok(None),
        Some(level @ -1..=9) => Ok(Some(level as i32)),
        _ => Err(Error::invalid("bad compression level")),
    }
}
fn size(config: &Config, key: &str) -> Result<Option<usize>> {
    config
        .optional_integer(key)?
        .map(|n| usize::try_from(n).map_err(|_| Error::invalid("invalid storage size")))
        .transpose()
}
fn fsync_method(config: &Config) -> Result<FsyncMethod> {
    match config.raw("core.fsyncmethod") {
        None => Ok(FsyncMethod::default()),
        Some(Some(s)) if s.eq_ignore_ascii_case(b"fsync") => Ok(FsyncMethod::Fsync),
        Some(Some(s)) if s.eq_ignore_ascii_case(b"batch") => Ok(FsyncMethod::Batch),
        Some(Some(s)) if s.eq_ignore_ascii_case(b"writeout-only") => Ok(FsyncMethod::WriteoutOnly),
        _ => Err(Error::unsupported("core.fsyncMethod")),
    }
}
impl Storage {
    pub fn new(config: &Config) -> Result<Self> {
        let fsync_method = fsync_method(config)?;
        let mask = durability(config)?;
        let base = compression(config, "core.compression")?;
        Ok(Self {
            fsync_method,
            fsync_loose: mask & LOOSE != 0,
            fsync_pack: mask & PACK != 0,
            fsync_pack_metadata: mask & META != 0,
            fsync_commit_graph: mask & GRAPH != 0,
            fsync_index: mask & INDEX != 0,
            fsync_reference: mask & REF != 0,
            write_reverse_index: config.boolean("pack.writereverseindex", true)?,
            loose_compression: compression(config, "core.loosecompression")?.or(base).unwrap_or(1),
            pack_compression: compression(config, "pack.compression")?.or(base).unwrap_or(-1),
            shared_repository: shared(config)?,
            delta_cache_bytes: size(config, "core.deltabasecachelimit")?,
            pack_threads: size(config, "pack.threads")?.filter(|n| *n != 0),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scope, Source};
    #[test]
    fn flush_policy() -> Result<()> {
        let mut c = Config::default();
        assert_eq!(Storage::new(&c)?.fsync_method, FsyncMethod::default());
        let source = || Source { scope: Scope::Local, file: None };
        c.parse(source(), b"[core]\nfsyncMethod=FsYnC\n")?;
        assert_eq!(Storage::new(&c)?.fsync_method, FsyncMethod::Fsync);
        c.parse(source(), b"[core]\nfsyncMethod=Batch\nfsync=loose-object,index,reference\n")?;
        let storage = Storage::new(&c)?;
        assert_eq!(storage.fsync_method, FsyncMethod::Batch);
        assert!(storage.fsync_loose && storage.fsync_index && storage.fsync_reference);
        c.parse(source(), b"[core]\nfsyncMethod=writeout-only\n")?;
        assert_eq!(Storage::new(&c)?.fsync_method, FsyncMethod::WriteoutOnly);
        for invalid in [b"fsyncMethod=other".as_slice(), b"fsyncMethod"] {
            c.parse(source(), &[b"[core]\n", invalid].concat())?;
            assert!(Storage::new(&c).is_err());
        }
        Ok(())
    }
    #[test]
    fn optional_numbers_keep_validation_and_independent_defaults() -> Result<()> {
        let source = || Source { scope: Scope::Local, file: None };
        for (input, levels, threads, cache) in [
            ("[core]\ncompression=-1", (-1, -1), None, None),
            ("[core]\ncompression=0\n[pack]\nthreads=0", (0, 0), None, None),
            ("[pack]\ncompression=4\nthreads=2", (1, 4), Some(2), None),
            ("[core]\nlooseCompression=9\ndeltaBaseCacheLimit=0", (9, -1), None, Some(0)),
            (
                "[core]\ncompression=4\ncompression=8\nlooseCompression=0\ndeltaBaseCacheLimit=2k",
                (0, 8),
                None,
                Some(2048),
            ),
        ] {
            let mut c = Config::default();
            c.parse(source(), input.as_bytes())?;
            let s = Storage::new(&c)?;
            assert_eq!((s.loose_compression, s.pack_compression), levels);
            assert_eq!(s.pack_threads, threads);
            assert_eq!(s.delta_cache_bytes, cache);
        }
        for input in [
            "[core]\ncompression=10\nlooseCompression=1\n[pack]\ncompression=1",
            "[core]\ncompression",
            "[core]\nlooseCompression=-2",
            "[pack]\ncompression=10",
            "[pack]\nthreads=1\nthreads",
            "[pack]\nthreads=-1",
            "[core]\ndeltaBaseCacheLimit",
            "[core]\ndeltaBaseCacheLimit=-1",
            "[core]\ndeltaBaseCacheLimit=9999999999999999999999g",
        ] {
            let mut c = Config::default();
            c.parse(source(), input.as_bytes())?;
            assert!(Storage::new(&c).is_err(), "{input}");
        }
        Ok(())
    }
    #[test]
    fn settings() -> Result<()> {
        let mut c = Config::default();
        let s = Storage::new(&c)?;
        assert!(s.fsync_pack && s.fsync_pack_metadata && s.fsync_commit_graph);
        assert!(!s.fsync_loose && !s.fsync_reference && !s.fsync_index);
        assert_eq!((s.loose_compression, s.pack_compression), (1, -1));
        c.parse(Source{scope:Scope::Local,file:None},b"[core]\nfsync = -pack,reference,loose-object\nsharedRepository=0640\ncompression=7\ndeltaBaseCacheLimit=4m\n[pack]\ncompression=3\nthreads=2\n")?;
        let s = Storage::new(&c)?;
        assert!(!s.fsync_pack && !s.fsync_pack_metadata && s.fsync_loose && s.fsync_reference);
        assert_eq!(s.shared_repository, -0o640);
        assert_eq!((s.loose_compression, s.pack_compression), (7, 3));
        assert_eq!(s.delta_cache_bytes, Some(4 << 20));
        Ok(())
    }
}
