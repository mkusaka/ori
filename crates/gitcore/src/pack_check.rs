//! Verifying packs. Ported from pack-check.c.

use crate::bswap::get_be32;
use crate::csum_file::hashfile_checksum_valid;
use crate::git_zlib::crc32;
use crate::hash::{HashCtx, ObjectId};
use crate::object::ObjectType;
use crate::object_file::{check_object_signature, stream_object_signature};
use crate::odb::FsckObjectCb;
use crate::packfile::{OBJ_BLOB, PackCursor, PackedGit};
use crate::progress::Progress;
use crate::qsort::qsort_by_key;
use crate::usage::b;

impl PackedGit {
    /// `check_pack_crc()`: whether the data of the entry at position `nr` of the
    /// index matches its checksum there.
    pub fn check_pack_crc(&self, cursor: &mut PackCursor, mut offset: i64, mut len: i64, nr: u32) -> bool {
        let mut data_crc = 0;
        loop {
            let data = self.use_pack(cursor, offset);
            let avail = data.len().min(usize::try_from(len).unwrap_or(0));
            data_crc = crc32(data_crc, &data[..avail]);
            offset += avail as i64;
            len -= avail as i64;
            if len <= 0 {
                break;
            }
        }
        self.with_index(|idx| get_be32(idx, self.crc_offset() + 4 * nr as usize)) == Some(data_crc)
    }

    fn verify_packfile(
        &'static self,
        cursor: &mut PackCursor,
        cb: &mut FsckObjectCb<'_>,
        progress: &mut Option<Progress>,
        base_count: u32,
    ) -> i32 {
        let r = self.repo;
        let algo = r.hash_algo();
        let name = b(&self.pack_name);
        if !self.is_valid() {
            return error!(raw "packfile {} cannot be accessed", name);
        }

        let mut err = 0;
        let mut ctx = HashCtx::new(algo);
        let mut offset = 0;
        let mut pack_sig_ofs = 0;
        loop {
            let data = self.use_pack(cursor, offset);
            offset += data.len() as i64;
            if pack_sig_ofs == 0 {
                pack_sig_ofs = self.pack_size.get() - algo.rawsz() as i64;
            }
            ctx.update(&data[..data.len() - (offset - pack_sig_ofs).max(0) as usize]);
            if offset >= pack_sig_ofs {
                break;
            }
        }
        let hash = ctx.finish();
        let pack_sig = ObjectId::from_raw(self.use_pack(cursor, pack_sig_ofs), algo);
        if hash != pack_sig {
            err = error!("{} pack checksum mismatch", name);
        }
        if self.with_index(|idx| ObjectId::from_raw(&idx[idx.len() - algo.hexsz()..], algo)) != Some(pack_sig) {
            err = error!("{} pack checksum does not match its index", name);
        }
        cursor.unuse();

        // Make sure everything reachable from idx is valid.  Since we
        // have verified that nr_objects matches between idx and pack,
        // we do not do scan-streaming check on the pack file.
        let nr_objects = self.num_objects.get();
        // first sort entries by pack offset, since unpacking them is more efficient that way
        let mut entries: Vec<(i64, u32)> = (0..nr_objects).map(|i| (self.nth_packed_object_offset(i), i)).collect();
        qsort_by_key(&mut entries, |&(offset, _)| offset);
        entries.push((pack_sig_ofs, 0));

        for (i, pair) in entries.windows(2).enumerate() {
            let [(offset, nr), (end, _)] = [pair[0], pair[1]];
            let Some(oid) = self.nth_packed_object_id(nr) else {
                BUG!("unable to get oid of object {} from {}", nr, name);
            };
            if self.index_version() > 1 && !self.check_pack_crc(cursor, offset, end - offset, nr) {
                err = error!("index CRC mismatch for object {} from {} at offset {}", oid, name, offset);
            }

            let mut curpos = offset;
            let (ty, size) = self.unpack_object_header(cursor, &mut curpos);
            cursor.unuse();

            if ty == OBJ_BLOB && r.big_file_threshold() < size as u64 {
                // Let stream_object_signature() check it with
                // the streaming interface; no point slurping
                // the data in-core only to discard.
                let valid = self
                    .read_object_stream(&oid, offset)
                    .is_some_and(|mut stream| stream_object_signature(r, &mut stream, &oid));
                if valid {
                    err |= cb(&oid, ObjectType::Blob, size, None);
                } else {
                    err = error!("packed {} from {} is corrupt", oid, name);
                }
            } else {
                match self.unpack_entry(offset) {
                    None => err = error!("cannot unpack {} from {} at offset {}", oid, name, offset),
                    Some((ty, data)) if !check_object_signature(r, &oid, &data, ty) => {
                        err = error!("packed {} from {} is corrupt", oid, name);
                    }
                    Some((ty, data)) => err |= cb(&oid, ty, data.len(), Some(data)),
                }
            }
            let count = u64::from(base_count) + i as u64;
            if count & 1023 == 0
                && let Some(progress) = progress
            {
                progress.display(count);
            }
        }
        if let Some(progress) = progress {
            progress.display(u64::from(base_count) + u64::from(nr_objects));
        }
        err
    }

    /// `verify_pack_index()`: 0 if the checksum of the index is right.
    pub fn verify_pack_index(&self) -> i32 {
        if !self.open_pack_index() {
            return error!("packfile {} index not opened", b(&self.pack_name));
        }
        // Verify SHA1 sum of the index file
        if self.with_index(|idx| hashfile_checksum_valid(self.repo.hash_algo(), idx)) != Some(true) {
            return error!("Packfile index for {} hash mismatch", b(&self.pack_name));
        }
        0
    }

    /// `verify_pack()`: `cb` gets every valid object, without the contents if it
    /// is a large blob. Nonzero if anything is wrong.
    pub fn verify_pack(
        &'static self,
        cb: &mut FsckObjectCb<'_>,
        progress: &mut Option<Progress>,
        base_count: u32,
    ) -> i32 {
        let err = self.verify_pack_index();
        if self.with_index(|_| ()).is_none() {
            return -1;
        }
        err | self.verify_packfile(&mut PackCursor::default(), cb, progress, base_count)
    }
}
