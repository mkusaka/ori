use super::transport_error;
use crate::{Context, ranges};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::History;
use fori_net::session::Session;
use fori_odb::{FsckScope, ObjectStore, ReceiveOptions, ReceivedPack};
use fori_refs::RefStore;

fn options<H: HashKind>(ctx: &Context<'_>) -> Result<ReceiveOptions> {
    let storage = ctx.storage()?;
    let config = &ctx.repo.config;
    let mut options = ReceiveOptions {
        strict: config.boolean("fetch.fsckobjects", config.boolean("transfer.fsckobjects", false)?)?,
        fix_thin: true,
        keep: Some(format!("fetch {}", std::process::id()).into_bytes()),
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        compression: Some(storage.loose_compression),
        index_v1: match config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    options.fsck.modules = Some(crate::index_pack::modules);
    if options.strict {
        options.fsck.configure::<H>(FsckScope::Fetch, &ctx.cwd, config.entries().map(|(_, k, v)| (k, v)))?;
    }
    Ok(options)
}

pub(crate) fn fetch<H: HashKind>(
    ctx: &Context<'_>,
    session: Session<H>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    tips: impl Iterator<Item = Id<H>>,
) -> Result<Option<ReceivedPack<H>>> {
    let mut wants: Vec<_> = tips.collect();
    wants.sort_unstable();
    wants.dedup();
    let mut present = Vec::new();
    store.probe(&wants, &mut present)?;
    let mut present = present.into_iter();
    wants.retain(|_| !present.next().unwrap_or(false));
    if wants.is_empty() {
        session.finish().map_err(transport_error)?;
        return Ok(None);
    }
    let options = options::<H>(ctx)?;
    let mut haves = Vec::new();
    for prefix in [b"refs/heads/".as_slice(), b"refs/remotes/"] {
        ranges::ref_pages(refs, prefix, |page| {
            haves.extend(page.rows().filter(|row| row.symbolic.is_none()).map(|row| row.id));
            Ok(())
        })?;
    }
    haves.sort_unstable();
    haves.dedup();
    let mut stream = session.fetch(&wants, &haves).map_err(transport_error)?;
    let incoming = store.receive(&mut stream, &options)?;
    stream.finish().map_err(transport_error)?;
    let verified = incoming.verify_tips(&mut History::new(store, Default::default()), &wants)?;
    verified.install().map(Some)
}
