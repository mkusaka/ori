use super::{ObjectStore, PackOptions, RepackReceipt, invalid};
use crate::{PackIndex, ReceiveOptions, ReceivedPack, receive::install_rows};
use fori_core::{Error, HashKind, Id, Result};
use std::io::BufWriter;

impl<H: HashKind> ObjectStore<H> {
    /// Repack a unique set of local objects. Unlike a network receipt the
    /// producer knows the IDs, order and CRCs; no second scan is needed to
    /// build the index. This is not a proof for retiring any source pack.
    pub fn install_repack(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
    ) -> Result<ReceivedPack<H>> {
        self.install_repack_from(ids, pack, options, &[]).map(RepackReceipt::into_pack)
    }

    /// Prefer previously inspected indexes. This neither adds a source to
    /// the object's search path nor exempts the pinned file from checks.
    pub fn install_repack_from(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
        prior: &[&PackIndex<H>],
    ) -> Result<RepackReceipt<H>> {
        if pack.thin
            || options.explicit_keep
            || options.pack_path.is_some()
            || options.output.is_some()
            || options.promisor.is_some()
            || options.strict
            || options.fsck_objects
            || options.fix_thin
            || options.pipe
            || options.compression.is_some()
            || options.workers.is_some()
        {
            return Err(Error::invalid("invalid repack installation options"));
        }
        let mut temp = self.pack_temp()?;
        let sink = BufWriter::with_capacity(65536, &mut temp);
        let result = self.pack_ids(ids, &[], &Default::default(), pack, sink, Some(prior))?;
        let rows = result.rows.filter(|rows| rows.len() == ids.len()).ok_or_else(invalid)?;
        let _phase = fori_core::trace::region("fori-repack", "index-install");
        let fingerprint = RepackReceipt::fingerprint(&rows);
        let installed = install_rows(
            Some(temp),
            rows,
            result.checksum,
            &self.root.join("pack"),
            options,
            self.options.shared_repository,
        )?;
        Ok(RepackReceipt::new(installed, fingerprint))
    }
}
