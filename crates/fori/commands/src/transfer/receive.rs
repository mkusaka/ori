use super::transport_error;
use crate::Context;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_net::{block_on, session::Session};
use fori_odb::{ObjectStore, ReceiveOptions, ReceivedPack};

pub(crate) fn options(ctx: &Context<'_>) -> Result<ReceiveOptions> {
    let storage = ctx.storage()?;
    Ok(ReceiveOptions {
        strict: true,
        fix_thin: true,
        keep: Some(format!("fetch {}", std::process::id()).into_bytes()),
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        compression: Some(storage.loose_compression),
        index_v1: match ctx.repo.config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    })
}

pub(crate) fn branch<H: HashKind>(
    session: Session<H>,
    store: &ObjectStore<H>,
    tip: Id<H>,
    options: &ReceiveOptions,
) -> Result<ReceivedPack<H>> {
    let mut stream = block_on(session.fetch(&[tip], &[])).map_err(transport_error)?;
    let incoming = store.receive(&mut stream, options)?;
    block_on(stream.finish()).map_err(transport_error)?;
    let verified = incoming.verify(&mut &*store)?;
    let installed = verified.install()?;
    if store.header(&tip)?.0 != ObjectKind::Commit {
        return Err(Error::corrupt("remote branch does not point to a commit"));
    }
    Ok(installed)
}
