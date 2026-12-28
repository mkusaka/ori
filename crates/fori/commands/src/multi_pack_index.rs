use crate::prune_packed::{Pack, Stamp, catalogs};
use crate::{Context, ExitStatus, repack};
use fori_core::{Error, FileMode, Format, HashKind, Lock, Reason, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, PackIndex, PackOptions};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut dir = ctx.repo.layout.objects_dir.clone();
    let mut action = None;
    let mut preferred = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--progress" | b"--no-progress" => (),
            b"--object-dir" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                dir = ctx.cwd.join(value);
            }
            value if value.starts_with(b"--object-dir=") => {
                dir = ctx.cwd.join(OsStr::from_bytes(value.strip_prefix(b"--object-dir=").unwrap_or_default()));
            }
            b"write" | b"verify" | b"expire" | b"repack" if action.is_none() => action = Some(arg.as_bytes()),
            b"--no-incremental" | b"--no-bitmap" if action == Some(b"write") => (),
            b"--preferred-pack" if action == Some(b"write") => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                preferred = Some(value.as_bytes());
            }
            value if action == Some(b"write") && value.starts_with(b"--preferred-pack=") => {
                preferred = value.strip_prefix(b"--preferred-pack=")
            }
            _ => return Err(Error::unsupported("multi-pack-index operation")),
        }
    }
    let Some(action) = action else { return Ok(ExitStatus::Usage) };
    let dir = dir.canonicalize().map_err(|e| Error::io("open object directory", &dir, e))?;
    let preferred =
        preferred.map(|name| name.strip_suffix(b".idx").or_else(|| name.strip_suffix(b".pack")).unwrap_or(name));
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &dir, action, preferred),
        Format::Sha256 => execute::<Sha256>(ctx, &dir, action, preferred),
    }
}

fn execute<H: HashKind>(ctx: &Context<'_>, dir: &Path, action: &[u8], preferred: Option<&[u8]>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    if !store.dirs().any(|root| root == dir) {
        return Err(Error::unsupported("unknown object directory"));
    }
    if action == b"verify" {
        return match store.verify_multi_pack_index(dir) {
            Ok(()) => Ok(ExitStatus::Success),
            Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => Err(e),
            Err(e) => {
                eprintln!("error: {e}");
                Ok(ExitStatus::Negative)
            }
        };
    }
    let writer = Writer::prepare(ctx, dir)?;
    if matches!(action, b"expire" | b"repack") {
        if writer.prior.is_none() {
            return Ok(ExitStatus::Success);
        }
        if ctx.repo.layout.precious_objects || store.dirs().next() != Some(dir) {
            return Err(Error::unsupported("maintenance of non-local or precious MIDX"));
        }
        return maintain(ctx, &store, dir, writer, action == b"expire");
    }
    let packs = catalogs::<H>(&dir.join("pack"))?;
    if packs.is_empty() {
        eprintln!("error: no pack files to index.");
        return Ok(ExitStatus::Code(255));
    }
    writer.publish(&packs, preferred)?;
    Ok(ExitStatus::Success)
}

pub(super) struct Writer {
    path: std::path::PathBuf,
    chain: std::path::PathBuf,
    prior: Option<Stamp>,
    version: u8,
    sync: bool,
}
impl Writer {
    pub(super) fn prepare(ctx: &Context<'_>, dir: &Path) -> Result<Self> {
        let storage = ctx.storage()?;
        if storage.shared_repository != 0 {
            return Err(Error::unsupported("shared MIDX permissions"));
        }
        let version = ctx.repo.config.integer("midx.version", 1)?;
        let version = u8::try_from(version).map_err(|_| Error::invalid("unknown MIDX version"))?;
        let pack = dir.join("pack");
        let path = pack.join("multi-pack-index");
        let chain = pack.join("multi-pack-index.d/multi-pack-index-chain");
        if Stamp::get(&chain)?.is_some() {
            return Err(Error::unsupported("incremental multi-pack-index"));
        }
        let prior = Stamp::get(&path)?;
        if prior.is_some() {
            let data = fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
            let count = *data.get(6).ok_or_else(|| Error::corrupt("truncated MIDX"))?;
            for i in 0..usize::from(count) {
                let at = 12 + i * 12;
                if !matches!(data.get(at..at + 4), Some(b"PNAM" | b"OIDF" | b"OIDL" | b"OOFF" | b"LOFF")) {
                    return Err(Error::unsupported("MIDX with extra chunks"));
                }
            }
        }
        if !matches!(version, 1 | 2) {
            return Err(Error::invalid("unknown MIDX version"));
        }
        Ok(Self { path, chain, prior, version, sync: storage.fsync_pack_metadata })
    }
    pub(super) fn publish<H: HashKind>(self, packs: &[Pack<H>], preferred: Option<&[u8]>) -> Result<Stamp> {
        let Self { path, chain, prior, version, sync } = self;
        let bytes = PackIndex::encode_multi_pack_index(packs.iter().map(|p| &p.catalog), version, preferred)?;
        let mut lock = Lock::take(&path, FileMode::Normal)?;
        lock.write_all(&bytes).map_err(|e| Error::io("write", &path, e))?;
        if sync {
            fori_core::fsync(lock.file()).map_err(|e| Error::io("sync", &path, e))?;
        }
        if Stamp::get(&path)? != prior || Stamp::get(&chain)?.is_some() || !packs.iter().all(|p| p.unchanged()) {
            return Err(Error::invalid("pack directory changed while writing multi-pack-index"));
        }
        lock.commit()?;
        Stamp::get(&path)?.ok_or_else(|| Error::invalid("MIDX vanished after install"))
    }
}

fn maintain<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    dir: &Path,
    writer: Writer,
    expire: bool,
) -> Result<ExitStatus> {
    let pack_dir = dir.join("pack");
    let mut packs = catalogs::<H>(&pack_dir)?;
    let mut selected = HashSet::new();
    for pack in &packs {
        if repack::plain(&pack.path) && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none() {
            selected.insert(pack.catalog.checksum());
        }
    }
    let mut ids = Vec::new();
    let included = store.visit_multi_pack_index(dir, |id, pack| {
        if expire {
            selected.remove(&pack);
        } else if selected.contains(&pack) {
            ids.push(id);
        }
    })?;
    let members = included.into_iter().collect::<HashSet<_>>();
    selected.retain(|id| members.contains(id));
    if selected.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if !expire {
        if selected.len() == 1 || ids.is_empty() {
            return Ok(ExitStatus::Success);
        }
        if u32::try_from(ids.len()).is_err() {
            return Err(Error::unsupported("MIDX repack too large"));
        }
        let storage = ctx.storage()?;
        let cfg = &ctx.repo.config;
        if cfg.boolean("repack.usedeltaislands", false)? {
            return Err(Error::unsupported("delta islands"));
        }
        let options = PackOptions {
            compression: storage.pack_compression,
            threads: storage.pack_threads.unwrap_or(0),
            delta_base_offset: cfg.boolean("repack.usedeltabaseoffset", true)?,
            window: usize::try_from(cfg.integer("pack.window", 10)?).map_err(|_| Error::invalid("pack.window"))?,
            depth: usize::try_from(cfg.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
            ..Default::default()
        };
        let installed = repack::install(ctx, store, &ids, &options)?;
        let preferred = format!("pack-{}", installed.checksum);
        packs = catalogs::<H>(&pack_dir)?;
        writer.publish(&packs, Some(preferred.as_bytes()))?;
        drop(installed);
        return Ok(ExitStatus::Success);
    }
    let (mut unused, mut retained): (Vec<_>, Vec<_>) =
        packs.into_iter().partition(|p| selected.contains(&p.catalog.checksum()));
    if unused.is_empty() || retained.is_empty() {
        return Ok(ExitStatus::Success);
    }
    // Never infer redundancy from the MIDX alone: an incomplete index might
    // simply omit the last copy of an object. Prove coverage independently.
    let mut need = HashSet::new();
    for pack in &mut unused {
        pack.verify(store)?;
        for pos in 0..pack.catalog.count() {
            need.insert(pack.catalog.id(pos)?);
        }
    }
    for pack in &mut retained {
        pack.verify(store)?;
        for pos in 0..pack.catalog.count() {
            need.remove(&pack.catalog.id(pos)?);
        }
    }
    if !need.is_empty() {
        return Err(Error::corrupt("MIDX omits required pack entries"));
    }
    let old = unused.into_iter().map(repack::Old::for_expiry).collect::<Result<Vec<_>>>()?;
    if !retained.iter_mut().all(Pack::pin) {
        return Err(Error::invalid("cannot protect remaining packs"));
    }
    let published = writer.publish(&retained, None)?;
    for entry in old {
        if !retained.iter().all(Pack::pinned) {
            break;
        }
        entry.retire(&pack_dir, Some(published))?;
    }
    Ok(ExitStatus::Success)
}
