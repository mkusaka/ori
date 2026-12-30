//! A pack with no known object count yet. Only its owner can read it.
use super::{Output, PackOptions, Prepared, Request, Window, compress, invalid};
use crate::{
    KeepGuard, ObjectStore, PackIndex, ReceiveOptions, ReceivedPack, delta,
    index::PackStamp,
    loose::Decoder,
    pack::{self, Entry, Region},
    receive::seal,
};
use fori_core::{Error, FileMode, HashKind, Id, ObjectHasher, ObjectKind, Result, TempFile, hash_object};
mod catalog;
use catalog::Catalog;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, Status};

struct Pin<H: HashKind> {
    guard: KeepGuard,
    path: PathBuf,
    pack: PackStamp,
    index: PackStamp,
    catalog: PackIndex<H>,
}

fn stamp(path: &Path) -> Result<PackStamp> {
    let meta = path.symlink_metadata().map_err(|e| Error::io("stat import source", path, e))?;
    if !meta.is_file() {
        return Err(invalid());
    }
    Ok(meta.into())
}

// Entries below the producer's delta cutoff cannot be bases either.
const TINY: usize = 49;

struct Sink {
    file: BufWriter<TempFile>,
    crc: crc32fast::Hasher,
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.crc.update(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone, Copy)]
struct Slot {
    offset: u64,
    order: u32,
    crc: u32,
}

/// A failed append poisons the writer: a partial entry can never be installed.
pub struct OpenPack<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    options: PackOptions,
    threshold: u64,
    out: Output<H, Sink>,
    entries: Catalog<H>,
    window: Window<H>,
    z: Deflate,
    tiny: Deflate,
    permissions: std::fs::Permissions,
    pins: Option<Vec<Pin<H>>>,
    failed: bool,
}

fn failure(e: io::Error) -> Error {
    Error::io("build pack", "pack", e)
}

impl<H: HashKind> ObjectStore<H> {
    pub fn open_pack(&self, options: &PackOptions, big_file_threshold: u64) -> Result<OpenPack<'_, H>> {
        if !(-1..=9).contains(&options.compression) {
            return Err(Error::invalid("invalid compression level"));
        }
        let mut options = options.clone();
        options.delta_base_offset = true;
        options.reuse_deltas = false;
        // Create privately from the first open. A chmod after creation would
        // leave a race for another process to retain a readable descriptor.
        let probe = self.pack_temp()?;
        let permissions = probe.file().metadata().map_err(failure)?.permissions();
        crate::discard_pack_draft(probe)?;
        let temp = TempFile::new(&self.root.join("pack"), FileMode::Private)?;
        let sink = Sink { file: BufWriter::with_capacity(65536, temp), crc: Default::default() };
        let mut out = Output::start(sink, 0, options.version_three)?;
        // Rehash once the count is known, as when completing a thin pack.
        out.hash = None;
        Ok(OpenPack {
            store: self,
            threshold: big_file_threshold.min(32 << 20),
            out,
            entries: Catalog::default(),
            window: Window::new(&options),
            z: Deflate::new(options.compression, true, 15),
            tiny: Deflate::new_with_config(DeflateConfig {
                level: options.compression,
                window_bits: 9,
                mem_level: 2,
                ..Default::default()
            }),
            options,
            permissions,
            pins: None,
            failed: false,
        })
    }
}

impl<H: HashKind> OpenPack<'_, H> {
    // Only fast-import keeps the pins alive through reference publication.
    pub fn reuse_import_sources(&mut self, prior: Option<&mut Self>) {
        self.pins = Some(prior.and_then(|p| p.pins.take()).unwrap_or_default());
    }

    pub fn check_import_sources(&self) -> Result<()> {
        for pin in self.pins.iter().flatten() {
            if !pin.guard.current()
                || stamp(&pin.path)? != pin.pack
                || stamp(&pin.path.with_extension("idx"))? != pin.index
            {
                return Err(Error::invalid("fast-import source changed"));
            }
        }
        Ok(())
    }

    fn duplicate(&mut self, id: &Id<H>) -> Result<bool> {
        if self.contains(id)? {
            return Ok(true);
        }
        let Some(pins) = &mut self.pins else { return Ok(false) };
        for pin in pins.iter() {
            if pin.catalog.find(id)?.is_some() {
                return Ok(true);
            }
        }
        let dir = self.store.root.join("pack");
        for source in self.store.indexes(false)?.iter() {
            let path = &source.path;
            if path.parent() != Some(&dir)
                || crate::temporary_pack(path)
                || source.find(id)?.is_none()
                || ["mtimes", "promisor"].iter().any(|ext| path.with_extension(ext).try_exists().unwrap_or(true))
            {
                continue;
            }
            let Some(guard) = KeepGuard::pin(path)? else { continue };
            let idx = path.with_extension("idx");
            let pack = stamp(path)?;
            let index = stamp(&idx)?;
            let catalog = PackIndex::<H>::open(path.clone(), &idx)?.ok_or_else(invalid)?;
            catalog.verify_checksum()?;
            catalog.verify_contents()?;
            if catalog.find(id)?.is_none() {
                return Err(invalid());
            }
            pins.push(Pin { guard, path: path.clone(), pack, index, catalog });
            return Ok(true);
        }
        Ok(false)
    }

    pub fn contains(&self, id: &Id<H>) -> Result<bool> {
        Ok(self.entries.get(id)?.is_some())
    }
    pub fn is_empty(&self) -> bool {
        self.entries.len() == 0
    }

    fn begin(&mut self) -> Result<u64> {
        if self.failed || self.entries.len() == u32::MAX {
            return Err(invalid());
        }
        self.failed = true;
        self.out.sink.crc.reset();
        Ok(self.out.pos)
    }
    fn record(&mut self, id: Id<H>, offset: u64) -> Result<()> {
        let crc = std::mem::take(&mut self.out.sink.crc).finalize();
        let dir = self.out.sink.file.get_ref().path().parent().ok_or_else(invalid)?;
        self.entries.insert(dir, id, offset, crc)?;
        self.failed = false;
        Ok(())
    }

    pub fn append(&mut self, kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
        if self.failed {
            return Err(invalid());
        }
        let result = if data.len() as u64 > self.threshold {
            self.stream(kind, data.len() as u64, data)
        } else if data.len() <= TINY {
            self.tiny(kind, data)
        } else {
            self.small(kind, data.to_vec())
        };
        self.failed = result.is_err();
        result
    }
    // No heap copy, large hash table reset or second deflate call for the
    // many short blobs and single-entry trees of a stream.
    fn tiny(&mut self, kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(kind, data)?;
        if self.duplicate(&id)? {
            return Ok(id);
        }
        let mut compressed = [0; 128];
        self.tiny.reset();
        let status = self.tiny.compress(data, &mut compressed, DeflateFlush::Finish).map_err(|_| invalid())?;
        if status != Status::StreamEnd || self.tiny.total_in() != data.len() as u64 {
            return Err(invalid());
        }
        let bytes = compressed.get(..self.tiny.total_out() as usize).ok_or_else(invalid)?;
        let offset = self.begin()?;
        self.out.entry(kind, None, data.len(), bytes, &self.options)?;
        self.record(id, offset)?;
        Ok(id)
    }

    fn small(&mut self, kind: ObjectKind, data: Vec<u8>) -> Result<Id<H>> {
        let id = hash_object(kind, &data)?;
        if self.duplicate(&id)? {
            return Ok(id);
        }
        // Let the shared window pick a delta before compressing the full object.
        let req = Request { id, kind, size: data.len() as u64, external: false, data: None };
        let ready = Prepared { data, whole: Vec::new(), reuse: None, copied: false };
        let offset = self.begin()?;
        self.window.append(req, ready, &self.options, &mut self.out)?;
        self.record(id, offset)?;
        Ok(id)
    }

    /// For a known length leave the next byte unread. Unknown lengths need a
    /// private spool because both the object hash and pack header start with size.
    pub fn append_reader(&mut self, kind: ObjectKind, size: Option<u64>, input: impl Read) -> Result<Id<H>> {
        if self.failed {
            return Err(invalid());
        }
        let result = self.ingest(kind, size, input);
        self.failed = result.is_err();
        result
    }
    fn ingest(&mut self, kind: ObjectKind, size: Option<u64>, mut input: impl Read) -> Result<Id<H>> {
        let Some(size) = size else {
            let mut spool = TempFile::new(&self.store.root.join("pack"), FileMode::Private)?;
            let n = io::copy(&mut input, &mut spool).map_err(failure)?;
            let id = self.ingest(kind, Some(n), Region { file: spool.file(), pos: 0, end: n })?;
            crate::discard_pack_draft(spool)?;
            return Ok(id);
        };
        if size > self.threshold {
            return self.stream(kind, size, input);
        }
        if size <= TINY as u64 {
            let mut bytes = [0; TINY];
            let data = bytes.get_mut(..size as usize).ok_or_else(invalid)?;
            input.read_exact(data).map_err(failure)?;
            return self.tiny(kind, data);
        }
        let mut bytes = Vec::new();
        input.take(size).read_to_end(&mut bytes).map_err(failure)?;
        if bytes.len() as u64 != size {
            return Err(Error::invalid("truncated object data"));
        }
        self.small(kind, bytes)
    }
    fn stream(&mut self, kind: ObjectKind, size: u64, mut input: impl Read) -> Result<Id<H>> {
        let offset = self.begin()?;
        self.out.entry(kind, None, usize::try_from(size).map_err(|_| invalid())?, &[], &self.options)?;
        let mut hash = ObjectHasher::<H>::new(kind, size);
        let mut buf = [0; 65536];
        let mut remaining = size;
        self.z.reset();
        while remaining != 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            let bytes = buf.get_mut(..len).ok_or_else(invalid)?;
            input.read_exact(bytes).map_err(failure)?;
            hash.update(bytes);
            compress(&mut self.z, bytes, &mut self.out.sink)?;
            remaining -= len as u64;
        }
        compress(&mut self.z, &[], &mut self.out.sink)?;
        let id = hash.finish()?;
        if self.duplicate(&id)? {
            let writer = &mut self.out.sink.file;
            writer.flush().map_err(failure)?;
            writer.get_mut().file_mut().seek(SeekFrom::Start(offset)).map_err(failure)?;
            writer.get_ref().file().set_len(offset).map_err(failure)?;
            self.out.pos = offset;
            self.failed = false;
        } else {
            self.out.pos = self.out.pos.checked_add(self.z.total_out()).ok_or_else(invalid)?;
            self.record(id, offset)?;
        }
        Ok(id)
    }

    fn region(&mut self, id: &Id<H>) -> Result<Region<'_>> {
        let pos = self.entries.get(id)?.ok_or_else(|| id.missing())?.offset;
        self.out.sink.flush().map_err(failure)?;
        Ok(Region { file: self.out.sink.file.get_ref().file(), pos, end: self.out.pos })
    }
    /// Queries must not inflate a large whole blob just to announce its size.
    pub fn header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        let (entry, size) = self.region(id)?.header::<H>()?;
        if let Entry::Whole(kind) = entry {
            return Ok((kind, size));
        }
        let mut bytes = Vec::new();
        let kind = self.read(id, &mut bytes)?;
        Ok((kind, bytes.len() as u64))
    }
    pub fn read(&mut self, id: &Id<H>, out: &mut Vec<u8>) -> Result<ObjectKind> {
        Self::decode(self.region(id)?, id, out)
    }
    fn decode(mut region: Region<'_>, id: &Id<H>, out: &mut Vec<u8>) -> Result<ObjectKind> {
        let mut chain = Vec::new();
        let kind = loop {
            let (entry, size) = region.header::<H>()?;
            match entry {
                Entry::Whole(kind) => {
                    pack::inflate(&mut region, size, out)?;
                    break kind;
                }
                Entry::Ofs(base) => {
                    chain.push((region.pos, size));
                    region.pos = base;
                }
                Entry::Ref(_) => return Err(invalid()),
            }
        };
        let mut instructions = Vec::new();
        let mut result = Vec::new();
        for (pos, size) in chain.into_iter().rev() {
            region.pos = pos;
            pack::inflate(&mut region, size, &mut instructions)?;
            delta::apply(out, &instructions, &mut result)?;
            std::mem::swap(&mut result, out);
        }
        if hash_object(kind, out)? != *id {
            return Err(invalid());
        }
        Ok(kind)
    }
    /// Stream whole entries directly; only bounded window objects can be deltas.
    pub fn copy_blob(&mut self, id: &Id<H>, out: &mut impl Write) -> Result<u64> {
        let mut input = BufReader::new(self.region(id)?);
        let offset = input.get_ref().pos;
        let (entry, size) = pack::buffered_header::<H>(&mut input, offset)?;
        if matches!(entry, Entry::Whole(ObjectKind::Blob)) {
            let n = io::copy(&mut Decoder::new(input).take(size), out).map_err(failure)?;
            if n != size {
                return Err(invalid());
            }
            return Ok(n);
        }
        let mut data = Vec::new();
        if self.read(id, &mut data)? != ObjectKind::Blob {
            return Err(Error::invalid("expected blob"));
        }
        out.write_all(&data).map_err(failure)?;
        Ok(data.len() as u64)
    }

    /// Small imports publish loose objects instead of exposing a transient pack.
    /// Stream whole entries regardless of size; only windowed objects can be deltas.
    pub fn finish_import(mut self, options: &ReceiveOptions, limit: u32) -> Result<Option<ReceivedPack<H>>> {
        if self.entries.len() > limit {
            return self.finish(options).map(Some);
        }
        if self.failed {
            return Err(invalid());
        }
        if self.is_empty() {
            crate::discard_pack_draft(self.out.sink.file.into_parts().0)?;
            return Ok(None);
        }
        self.out.sink.flush().map_err(failure)?;
        let file = self.out.sink.file.get_ref().file();
        let mut data = Vec::new();
        let mut loose = self.store.transaction();
        let mut staged = 0;
        self.entries.visit(|id, pos| {
            // A user-supplied unpack limit can exceed the in-memory catalog.
            if staged == 1024 {
                std::mem::replace(&mut loose, self.store.transaction()).commit()?;
                staged = 0;
            }
            let mut input = BufReader::new(Region { file, pos, end: self.out.pos });
            let (entry, size) = pack::buffered_header::<H>(&mut input, pos)?;
            if let Entry::Whole(kind) = entry {
                let mut decoder = Decoder::new(input);
                loose.write_stream(kind, size, &mut decoder, Some(id))?;
                // Reading exactly the advertised size need not consume the zlib trailer.
                if decoder.read(&mut [0]).map_err(failure)? != 0 {
                    return Err(invalid());
                }
            } else {
                let mut region = input.into_inner();
                region.pos = pos;
                let kind = Self::decode(region, &id, &mut data)?;
                if loose.write(kind, &data)? != id {
                    return Err(invalid());
                }
            }
            staged += 1;
            Ok(())
        })?;
        crate::discard_pack_draft(self.out.sink.file.into_inner().map_err(|e| failure(e.into_error()))?)?;
        loose.commit()?;
        Ok(None)
    }

    pub fn finish(self, options: &ReceiveOptions) -> Result<ReceivedPack<H>> {
        if self.failed {
            return Err(invalid());
        }
        if options.explicit_keep
            || options.pack_path.is_some()
            || options.output.is_some()
            || options.promisor.is_some()
            || options.strict
            || options.fsck_objects
        {
            return Err(Error::invalid("invalid open pack installation options"));
        }
        let temp = self.out.sink.file.into_inner().map_err(|e| failure(e.into_error()))?;
        let count = self.entries.len();
        let checksum = seal(temp.file(), count, self.out.pos)?;
        temp.file().set_permissions(self.permissions).map_err(failure)?;
        drop(self.window);
        self.entries.install(
            temp,
            checksum,
            &self.store.root.join("pack"),
            options,
            self.store.options.shared_repository,
        )
    }
}
