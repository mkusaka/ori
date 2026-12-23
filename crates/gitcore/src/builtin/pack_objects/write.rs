//! Writing the pack.

use super::{Packer, WRITE_BITMAP_QUIET};
use crate::csum_file::{CSUM_CLOSE, CSUM_FSYNC, CSUM_HASH_IN_STREAM, HashfdOptions, Hashfile};
use crate::diff_delta::diff_delta;
use crate::environment::{FSYNC_COMPONENT_NONE, FSYNC_COMPONENT_PACK};
use crate::ewah::BITS_IN_EWORD;
use crate::git_zlib::{GitZstream, Z_BUF_ERROR, Z_FINISH, Z_OK, Z_STREAM_END, deflate_buffer};
use crate::midx::BitmappedPack;
use crate::object::ObjectType;
use crate::odb::streaming::OdbStream;
use crate::pack_bitmap_write::BitmapWriter;
use crate::pack_objects::{ObjectEntry, PackingData};
use crate::pack_write::{
    MAX_PACK_OBJECT_HEADER, WRITE_MTIMES, create_tmp_packfile, encode_in_pack_object_header, fixup_pack_header_footer,
    rename_tmp_packfile_idx, stage_tmp_packfiles, write_pack_header,
};
use crate::packfile::{OBJ_BAD, OBJ_OFS_DELTA, OBJ_REF_DELTA, PACK_HEADER_SIZE, PackCursor, PackedGit};
use crate::pkt_line::LARGE_PACKET_DATA_MAX;
use crate::progress::start_progress;
use crate::refs::get_main_ref_store;
use crate::stdio::puts;
use crate::trace2;
use crate::usage::b;
use crate::wrapper::write_in_full;
use std::rc::Rc;

/// we are going to reuse the existing object data as is.  make
/// sure it is not corrupt.
fn check_pack_inflate(p: &PackedGit, cursor: &mut PackCursor, mut offset: i64, len: i64, expect: usize) -> bool {
    let mut stream = GitZstream::inflate_init();
    let mut fakebuf = [0; 4096];
    let status = loop {
        let io = stream.inflate(p.use_pack(cursor, offset), &mut fakebuf, Z_FINISH);
        offset += io.consumed as i64;
        if io.status != Z_OK && io.status != Z_BUF_ERROR {
            break io.status;
        }
    };
    stream.inflate_end();
    status == Z_STREAM_END && stream.total_out() == expect && stream.total_in() as i64 == len
}

fn copy_pack_data(f: &mut Hashfile, p: &PackedGit, cursor: &mut PackCursor, mut offset: i64, mut len: i64) {
    while len != 0 {
        let data = p.use_pack(cursor, offset);
        let avail = data.len().min(usize::try_from(len).unwrap_or(usize::MAX));
        f.write(&data[..avail]);
        offset += avail as i64;
        len -= avail as i64;
    }
}

/// Deltas with relative base contain an additional encoding of the relative
/// offset for the delta base from this object's position in the pack.
fn encode_ofs_delta(mut ofs: i64, buf: &mut [u8; MAX_PACK_OBJECT_HEADER]) -> &[u8] {
    let mut pos = buf.len() - 1;
    buf[pos] = (ofs & 127) as u8;
    ofs >>= 7;
    while ofs != 0 {
        ofs -= 1;
        pos -= 1;
        buf[pos] = 128 | (ofs & 127) as u8;
        ofs >>= 7;
    }
    &buf[pos..]
}

/// `compute_write_order()` and its helpers
struct WriteOrder<'a> {
    to_pack: &'a mut PackingData,
    write_layer: u8,
    order: Vec<usize>,
}

impl WriteOrder<'_> {
    fn add(&mut self, e: usize) {
        if self.to_pack.node(e).filled || self.to_pack.layer(e) != self.write_layer {
            return;
        }
        self.order.push(e);
        self.to_pack.objects[e].filled = true;
    }

    fn sibling(&self, e: usize) -> Option<usize> {
        (self.to_pack.node(e).delta_sibling_idx as usize).checked_sub(1)
    }

    fn add_descendants(&mut self, mut e: usize) {
        let mut add_to_order = true;
        loop {
            if add_to_order {
                // add this node...
                self.add(e);
                // all its siblings...
                let mut s = self.sibling(e);
                while let Some(next) = s {
                    self.add(next);
                    s = self.sibling(next);
                }
            }
            // drop down a level to add left subtree nodes if possible
            if let Some(child) = (self.to_pack.node(e).delta_child_idx as usize).checked_sub(1) {
                add_to_order = true;
                e = child;
                continue;
            }
            add_to_order = false;
            // our sibling might have some children, it is next; or go back to our
            // parent node, and if we're on the right side of a subtree, keep
            // going up until we can go right again
            e = loop {
                if let Some(sibling) = self.sibling(e) {
                    break sibling;
                }
                match self.to_pack.delta(e) {
                    Some(parent) => e = parent,
                    // done- we hit our original root node
                    None => return,
                }
            };
        }
    }

    fn add_family(&mut self, e: usize) {
        let mut root = e;
        while let Some(base) = self.to_pack.delta(root) {
            root = base;
        }
        self.add_descendants(root);
    }

    fn compute_layer_order(&mut self) {
        let nr = self.to_pack.objects.len();
        let last_untagged = (0..nr).find(|&e| self.to_pack.objects[e].tagged).unwrap_or(nr);
        for e in 0..last_untagged {
            self.add(e);
        }

        // Then fill all the tagged tips.
        for e in last_untagged..nr {
            if self.to_pack.objects[e].tagged {
                self.add(e);
            }
        }

        // And then all remaining commits and tags.
        for e in last_untagged..nr {
            if matches!(self.to_pack.objects[e].type_, Some(ObjectType::Commit | ObjectType::Tag)) {
                self.add(e);
            }
        }

        // And then all the trees.
        for e in last_untagged..nr {
            if self.to_pack.objects[e].type_ == Some(ObjectType::Tree) {
                self.add(e);
            }
        }

        // Finally all the rest in really tight order
        for e in last_untagged..nr {
            if !self.to_pack.objects[e].filled && self.to_pack.layer(e) == self.write_layer {
                self.add_family(e);
            }
        }
    }
}

/// `enum write_one_status`
#[derive(PartialEq, Eq)]
enum WriteOne {
    /// already written
    Skip,
    /// writing this will bust the limit; not written
    Break,
    /// normal
    Written,
    /// already scheduled to be written
    Recursive,
}

enum Source {
    Stream(OdbStream),
    /// Not compressed yet
    Plain(Vec<u8>),
    Compressed(Box<[u8]>),
}

impl Packer {
    fn get_delta(&self, e: usize) -> Vec<u8> {
        let to_pack = &self.to_pack;
        let read = |e: usize, is_base: bool| {
            let oid = &to_pack.node(e).idx.oid;
            match self.r.objects().read_object(oid) {
                Some((_, data)) => data,
                None if is_base => die!(raw "unable to read {}", oid),
                None => die!("unable to read {}", oid),
            }
        };
        let buf = read(e, false);
        let base_buf = read(to_pack.delta(e).expect("it is a delta"), true);
        // We successfully computed this delta once but dropped it for
        // memory reasons. Something is very wrong if this time we
        // recompute and create a different delta.
        diff_delta(&base_buf, &buf, 0)
            .filter(|delta| delta.len() == to_pack.delta_size(e))
            .unwrap_or_else(|| BUG!("delta size changed"))
    }

    fn write_large_blob_data(&self, st: &mut OdbStream, f: &mut Hashfile, e: usize) -> i64 {
        let oid = self.to_pack.objects[e].idx.oid;
        let mut stream = GitZstream::deflate_init(self.r.cfg().pack_compression_level.get());
        let mut ibuf = [0; 1024 * 16];
        let mut obuf = [0; 1024 * 16];
        let mut olen = 0;
        loop {
            let readlen = st.read(&mut ibuf);
            if readlen < 0 {
                die!("unable to read {}", oid);
            }
            let mut input = &ibuf[..readlen as usize];
            let mut zret = Z_OK;
            while (!input.is_empty() || readlen == 0) && (zret == Z_OK || zret == Z_BUF_ERROR) {
                let io = stream.deflate(input, &mut obuf, if readlen != 0 { 0 } else { Z_FINISH });
                zret = io.status;
                input = &input[io.consumed..];
                f.write(&obuf[..io.produced]);
                olen += io.produced as i64;
            }
            if !input.is_empty() || (readlen == 0 && zret != Z_STREAM_END) {
                die!("deflate error ({})", zret);
            }
            if readlen == 0 {
                break;
            }
        }
        stream.deflate_end();
        olen
    }

    /// How a delta is stored: relative to a base that comes before it in the pack
    /// if possible.
    fn delta_type(&self, e: usize) -> i32 {
        let base = self.to_pack.delta(e).expect("it is a delta");
        if self.opt.allow_ofs_delta && self.to_pack.node(base).idx.offset != 0 { OBJ_OFS_DELTA } else { OBJ_REF_DELTA }
    }

    /// The headers of an object, or `None` if we will bust the pack-size limit.
    fn write_header(&self, f: &mut Hashfile, e: usize, ty: i32, size: usize, datalen: i64, limit: u64) -> Option<i64> {
        // The object header is a byte of 'type' followed by zero or
        // more bytes of length.
        let mut header = [0; MAX_PACK_OBJECT_HEADER];
        let hdrlen = encode_in_pack_object_header(&mut header, ty, size as u64);

        let mut ofs = [0; MAX_PACK_OBJECT_HEADER];
        let base = self.to_pack.delta(e).map(|base| &self.to_pack.node(base).idx);
        let dheader = match (ty, base) {
            (OBJ_OFS_DELTA, Some(base)) => encode_ofs_delta(self.to_pack.objects[e].idx.offset - base.offset, &mut ofs),
            // Deltas with a base reference contain
            // additional bytes for the base object ID.
            (OBJ_REF_DELTA, Some(base)) => base.oid.raw(),
            _ => &[],
        };
        let hashsz = self.r.hash_algo().rawsz();
        let total = (hdrlen + dheader.len()) as i64 + datalen;
        if limit != 0 && total as u64 + hashsz as u64 >= limit {
            return None;
        }
        f.write(&header[..hdrlen]);
        f.write(dheader);
        Some(total)
    }

    /// Return 0 if we will bust the pack-size limit
    fn write_no_reuse_object(&mut self, f: &mut Hashfile, e: usize, limit: u64, usable_delta: bool) -> i64 {
        let entry = &mut self.to_pack.objects[e];
        let oid = entry.idx.oid;
        let z_delta_size = std::mem::take(&mut entry.z_delta_size);
        let cached = entry.delta_data.take();
        let (ty, size, source) = if !usable_delta {
            // no cached delta data remains from a
            // previous attempt before a pack split occurred.
            let objects = self.r.objects();
            let big = self.to_pack.objects[e].type_ == Some(ObjectType::Blob)
                && self.to_pack.size_greater_than(e, self.r.big_file_threshold() as usize);
            match big.then(|| objects.stream_object(&oid, None)).flatten() {
                Some(st) => (st.type_ as i32, st.size, Source::Stream(st)),
                None => match objects.read_object(&oid) {
                    Some((ty, data)) => (ty as i32, data.len(), Source::Plain(data)),
                    None => die!("unable to read {}", oid),
                },
            }
        } else {
            let source = match cached {
                Some(data) if z_delta_size != 0 => Source::Compressed(data),
                Some(data) => Source::Plain(data.into_vec()),
                None => Source::Plain(self.get_delta(e)),
            };
            (self.delta_type(e), self.to_pack.delta_size(e), source)
        };

        let source = match source {
            Source::Plain(data) => {
                let level = self.r.cfg().pack_compression_level.get();
                Source::Compressed(deflate_buffer(&data, level).into_boxed_slice())
            }
            source => source,
        };
        match source {
            // large blob case, just assume we don't compress well
            Source::Stream(mut st) => match self.write_header(f, e, ty, size, size as i64, limit) {
                Some(total) => total - size as i64 + self.write_large_blob_data(&mut st, f, e),
                None => 0,
            },
            Source::Compressed(data) => match self.write_header(f, e, ty, size, data.len() as i64, limit) {
                Some(total) => {
                    f.write(&data);
                    total
                }
                None => 0,
            },
            Source::Plain(_) => unreachable!("it has been compressed"),
        }
    }

    /// Return 0 if we will bust the pack-size limit
    fn write_reuse_object(&mut self, f: &mut Hashfile, e: usize, limit: u64, usable_delta: bool) -> i64 {
        let entry = &self.to_pack.objects[e];
        let oid = entry.idx.oid;
        let (mut offset, header_size) = (entry.in_pack_offset, i64::from(entry.in_pack_header_size));
        let p = self.to_pack.in_pack(e).expect("it is in a pack");
        let mut cursor = PackCursor::default();

        let mut cur = offset;
        let (in_pack_type, entry_size) = p.unpack_object_header(&mut cursor, &mut cur);
        if in_pack_type == OBJ_BAD {
            die!("write_reuse_object: unable to parse object header of {}", oid);
        }
        let ty = match entry.type_ {
            _ if entry.delta_idx != 0 => self.delta_type(e),
            ty => ty.map_or(OBJ_BAD, |ty| ty as i32),
        };

        let Some(pos) = p.offset_to_pack_pos(offset) else {
            die!(
                "write_reuse_object: could not locate {}, expected at offset {} in pack {}",
                oid,
                offset,
                b(&p.pack_name)
            );
        };
        let mut datalen = p.pack_pos_to_offset(pos + 1) - offset;
        if !self.opt.pack_to_stdout
            && p.index_version() > 1
            && !p.check_pack_crc(&mut cursor, offset, datalen, p.pack_pos_to_index(pos))
        {
            error!("bad packed object CRC for {}", oid);
            return self.write_no_reuse_object(f, e, limit, usable_delta);
        }

        offset += header_size;
        datalen -= header_size;

        if !self.opt.pack_to_stdout
            && p.index_version() == 1
            && !check_pack_inflate(p, &mut cursor, offset, datalen, entry_size)
        {
            error!("corrupt packed object for {}", oid);
            return self.write_no_reuse_object(f, e, limit, usable_delta);
        }

        let Some(total) = self.write_header(f, e, ty, entry_size, datalen, limit) else { return 0 };
        if ty == OBJ_OFS_DELTA || ty == OBJ_REF_DELTA {
            self.reused_delta += 1;
        }
        copy_pack_data(f, p, &mut cursor, offset, datalen);
        self.reused += 1;
        total
    }

    /// Return 0 if we will bust the pack-size limit
    fn write_object(&mut self, f: &mut Hashfile, e: usize, write_offset: i64) -> i64 {
        let opt = &self.opt;
        if !opt.pack_to_stdout {
            f.crc32_begin();
        }

        // apply size limit if limited packsize and not first object
        let limit = if opt.pack_size_limit == 0 || self.written_list.is_empty() {
            0
        } else {
            // if the earlier object did not fit the limit; avoid
            // mistaking this with unlimited (i.e. limit = 0).
            opt.pack_size_limit.saturating_sub(write_offset as u64).max(1)
        };

        let entry = &self.to_pack.objects[e];
        let usable_delta = match self.to_pack.delta(e) {
            None => false,                               // no delta
            Some(_) if opt.pack_size_limit == 0 => true, // unlimited packfile
            Some(base) => match self.to_pack.node(base).idx.offset {
                -1 => false, // base was written to another pack
                0 => false,  // base could end up in another pack
                _ => true,   // base already exists in this pack
            },
        };

        let to_reuse = if !opt.reuse_object || self.to_pack.in_pack(e).is_none() {
            false // explicit, or can't reuse what we don't have
        } else if matches!(entry.type_, Some(ObjectType::RefDelta | ObjectType::OfsDelta)) {
            // check_object() decided it for us ...
            // ... but pack split may override that
            usable_delta
        } else if entry.type_ != Some(entry.in_pack_type) {
            false // pack has delta which is unusable
        } else {
            // if it is a delta, we want to pack afresh; otherwise
            // we have it in-pack undeltified,
            // and we do not need to deltify it.
            entry.delta_idx == 0
        };

        let len = if to_reuse {
            self.write_reuse_object(f, e, limit, usable_delta)
        } else {
            self.write_no_reuse_object(f, e, limit, usable_delta)
        };
        if len == 0 {
            return 0;
        }

        if usable_delta {
            self.written_delta += 1;
        }
        self.written += 1;
        if !self.opt.pack_to_stdout {
            self.to_pack.objects[e].idx.crc32 = f.crc32_end();
        }
        len
    }

    fn write_one(&mut self, f: &mut Hashfile, e: usize, offset: &mut i64) -> WriteOne {
        // we set offset to 1 (which is an impossible value) to mark
        // the fact that this object is involved in "write its base
        // first before writing a deltified object" recursion.
        let entry = self.to_pack.node(e);
        if entry.idx.offset == 1 {
            warning!("recursive delta detected for object {}", entry.idx.oid);
            return WriteOne::Recursive;
        } else if entry.idx.offset != 0 || entry.preferred_base {
            // offset is non zero if object is written already.
            return WriteOne::Skip;
        }

        // if we are deltified, write out base object first.
        if let Some(base) = self.to_pack.delta(e) {
            self.to_pack.objects[e].idx.offset = 1; // now recurse
            match self.write_one(f, base, offset) {
                // we cannot depend on this one
                WriteOne::Recursive => self.to_pack.set_delta(e, None),
                WriteOne::Break => {
                    self.to_pack.objects[e].idx.offset = 0;
                    return WriteOne::Break;
                }
                _ => {}
            }
        }

        self.to_pack.objects[e].idx.offset = *offset;
        let size = self.write_object(f, e, *offset);
        if size == 0 {
            self.to_pack.objects[e].idx.offset = 0;
            return WriteOne::Break;
        }
        self.written_list.push(e);

        // make sure off_t is sufficiently large not to wrap
        *offset = match offset.checked_add(size) {
            Some(offset) => offset,
            None => die!("pack too large for current definition of off_t"),
        };
        WriteOne::Written
    }

    fn compute_write_order(&mut self) -> Vec<usize> {
        let to_pack = &mut self.to_pack;
        for entry in &mut to_pack.objects {
            entry.tagged = false;
            entry.filled = false;
            entry.delta_child_idx = 0;
            entry.delta_sibling_idx = 0;
        }

        // Fully connect delta_child/delta_sibling network.
        // Make sure delta_sibling is sorted in the original
        // recency order.
        for e in (0..to_pack.objects.len()).rev() {
            if let Some(base) = to_pack.delta(e) {
                // Mark me as the first child
                to_pack.make_first_child(base, e);
            }
        }

        // Mark objects that are at the tip of tags.
        get_main_ref_store(self.r).for_each_tag_ref(&mut |reference| {
            for oid in [Some(reference.oid), reference.get_peeled_oid(self.r)].into_iter().flatten() {
                if let Some(e) = to_pack.find(&oid) {
                    to_pack.objects[e].tagged = true;
                }
            }
            0
        });

        let mut max_layers = 1;
        if let Some(islands) = self.islands.take() {
            max_layers = islands.compute_pack_layers(to_pack);
        }

        let nr = to_pack.objects.len();
        let mut wo = WriteOrder { to_pack, write_layer: 0, order: Vec::with_capacity(nr) };
        while wo.write_layer < max_layers {
            wo.compute_layer_order();
            wo.write_layer += 1;
        }
        if wo.order.len() != nr {
            die!("ordered {} objects, expected {}", wo.order.len(), nr);
        }
        wo.order
    }

    fn write_reused_pack_one(
        &mut self,
        p: &'static PackedGit,
        pos: u32,
        out: &mut Hashfile,
        pack_start: i64,
        cursor: &mut PackCursor,
    ) {
        let offset = p.pack_pos_to_offset(pos);
        let next = p.pack_pos_to_offset(pos + 1);
        self.reused_chunks.record(offset, offset - (out.total() as i64 - pack_start));

        let mut cur = offset;
        let (ty, size) = p.unpack_object_header(cursor, &mut cur);
        assert!(ty >= 0);

        if ty == OBJ_OFS_DELTA {
            let Some(base_offset) = p.get_delta_base(cursor, &mut cur, ty, offset) else {
                die!("the base of the delta at offset {} in pack {} is invalid", offset, b(&p.pack_name));
            };
            let mut header = [0; MAX_PACK_OBJECT_HEADER];

            // Convert to REF_DELTA if we must...
            if !self.opt.allow_ofs_delta {
                let base_oid =
                    p.offset_to_pack_pos(base_offset).and_then(|pos| p.nth_packed_object_id(p.pack_pos_to_index(pos)));
                let Some(base_oid) = base_oid else {
                    die!("expected object at offset {} in pack {}", base_offset, b(&p.pack_name));
                };
                let len = encode_in_pack_object_header(&mut header, OBJ_REF_DELTA, size as u64);
                out.write(&header[..len]);
                out.write(base_oid.raw());
                copy_pack_data(out, p, cursor, cur, next - cur);
                return;
            }

            // Otherwise see if we need to rewrite the offset...
            let fixup = self.reused_chunks.find(offset) - self.reused_chunks.find(base_offset);
            if fixup != 0 {
                let len = encode_in_pack_object_header(&mut header, OBJ_OFS_DELTA, size as u64);
                out.write(&header[..len]);
                let mut ofs_header = [0; MAX_PACK_OBJECT_HEADER];
                out.write(encode_ofs_delta(offset - base_offset - fixup, &mut ofs_header));
                copy_pack_data(out, p, cursor, cur, next - cur);
                return;
            }

            // ...otherwise we have no fixup, and can write it verbatim
        }

        copy_pack_data(out, p, cursor, offset, next - offset);
    }

    /// Returns the word of the bitmap to continue with.
    fn write_reused_pack_verbatim(
        &mut self,
        pack: &BitmappedPack,
        words: &[u64],
        out: &mut Hashfile,
        cursor: &mut PackCursor,
    ) -> usize {
        if pack.bitmap_pos != 0 {
            // We can't reuse whole chunks verbatim out of
            // non-preferred packs since we can't guarantee that
            // all duplicate objects were resolved in favor of
            // that pack.
            //
            // Even if we have a whole eword_t worth of bits that
            // could be reused, there may be objects between the
            // objects corresponding to the first and last bit of
            // that word which were selected from a different
            // pack, causing us to send duplicate or unwanted
            // objects.
            //
            // Handle non-preferred packs from within
            // write_reused_pack(), which inspects and reuses
            // individual bits.
            return pack.bitmap_pos as usize / BITS_IN_EWORD;
        }

        // Only read through the last word whose bits all correspond
        // to objects in the given packfile, since we must stop at a
        // word boundary.
        //
        // If there is no whole word to read (i.e. the packfile
        // contains fewer than BITS_IN_EWORD objects), then we'll
        // inspect bits one-by-one in write_reused_pack().
        let end = pack.bitmap_nr as usize / BITS_IN_EWORD;
        if words.len() < end {
            BUG!("fewer words than expected in reuse_packfile_bitmap");
        }
        let pos = words[..end].iter().take_while(|&&word| word == !0).count();
        if pos != 0 {
            self.written = (pos * BITS_IN_EWORD) as u32;
            let header = PACK_HEADER_SIZE as i64;
            let to_write = pack.p.pack_pos_to_offset(self.written) - header;

            // We're recording one chunk, not one object.
            self.reused_chunks.record(header, 0);
            out.flush();
            copy_pack_data(out, pack.p, cursor, header, to_write);
            self.display_progress(self.written);
        }
        pos
    }

    fn write_reused_pack(&mut self, pack: &BitmappedPack, words: &[u64], f: &mut Hashfile) {
        let pack_start = f.total() as i64 - PACK_HEADER_SIZE as i64;
        let mut cursor = PackCursor::default();
        let first = if self.opt.allow_ofs_delta {
            self.write_reused_pack_verbatim(pack, words, f, &mut cursor)
        } else {
            pack.bitmap_pos as usize / BITS_IN_EWORD
        };

        for (i, &word) in words.iter().enumerate().skip(first) {
            let mut word = word;
            while word != 0 {
                let pos = (i * BITS_IN_EWORD) as u32 + word.trailing_zeros();
                word &= word - 1;
                if pos < pack.bitmap_pos {
                    continue;
                }
                if pos >= pack.bitmap_pos + pack.bitmap_nr {
                    return;
                }

                let pack_pos = if pack.bitmap_pos != 0 {
                    // When doing multi-pack reuse on a
                    // non-preferred pack, translate bit positions
                    // from the MIDX pseudo-pack order back to their
                    // pack-relative positions before attempting
                    // reuse.
                    let Some(m) = &pack.from_midx else { BUG!("non-zero bitmap position without MIDX") };
                    let pack_ofs = m.nth_midxed_offset(m.pack_pos_to_midx(pos));
                    pack.p.offset_to_pack_pos(pack_ofs).unwrap_or_else(|| {
                        BUG!("could not find expected object at offset {} in pack {}", pack_ofs, b(pack.p.basename()))
                    })
                } else {
                    // Can use bit positions directly, even for MIDX
                    // bitmaps. See comment in try_partial_reuse()
                    // for why.
                    pos
                };

                self.write_reused_pack_one(pack.p, pack_pos, f, pack_start, &mut cursor);
                self.written += 1;
                self.display_progress(self.written);
            }
        }
    }

    pub(super) fn write_excluded_by_configs(&self) {
        // In C, these are in no particular order.
        let mut oids: Vec<_> = self.excluded_by_config.iter().collect();
        oids.sort();
        for oid in oids {
            let Some((pack_hash_hex, uri)) = self.opt.configured_exclusions.get(oid) else {
                BUG!("configured exclusion wasn't configured");
            };
            let _ = write_in_full(1, &[pack_hash_hex, b" ".as_slice(), uri, b"\n"].concat());
        }
    }

    /// Writes the files for a pack that is complete.
    fn finish_pack(&mut self, pack_tmp_name: &[u8], hash: &crate::hash::ObjectId, last_mtime: &mut Option<i64>) {
        // Packs are runtime accessed in their mtime
        // order since newer packs are more likely to contain
        // younger objects.  So if we are creating multiple
        // packs then we should modify the mtime of later ones
        // to preserve this property.
        match crate::wrapper::stat(pack_tmp_name) {
            None => {
                warning_errno!("failed to stat {}", b(pack_tmp_name));
            }
            Some(st) => match last_mtime {
                None => *last_mtime = Some(st.st_mtime),
                Some(mtime) => {
                    *mtime -= 1;
                    if !crate::wrapper::utime(pack_tmp_name, st.st_atime, *mtime) {
                        warning_errno!("failed utime() on {}", b(pack_tmp_name));
                    }
                }
            },
        }

        let mut name = self.base_name.clone().expect("not to stdout");
        addf!(name, "-{}.", hash);

        let mut bitmap_writer = (self.opt.write_bitmap_index != 0).then(|| {
            let mut writer = BitmapWriter::new(self.r, None);
            writer.set_checksum(hash);
            writer.build_type_index(&mut self.to_pack, &self.written_list);
            writer
        });

        if self.opt.cruft {
            self.opt.idx.flags |= WRITE_MTIMES;
        }

        let to_pack = &self.to_pack;
        let mut written: Vec<&ObjectEntry> = self.written_list.iter().map(|&e| &to_pack.objects[e]).collect();
        let mtime = |entry: &ObjectEntry| to_pack.find(&entry.idx.oid).map_or(0, |e| to_pack.cruft_mtime(e));
        let idx_tmp_name =
            stage_tmp_packfiles(self.r, &name, pack_tmp_name, &mut written, Some(&mtime), &self.opt.idx, hash);

        if let Some(writer) = &mut bitmap_writer {
            // The bitmap needs the objects in the order of the index.
            self.written_list.sort_by_key(|&e| self.to_pack.objects[e].idx.oid);
            self.stop_progress();
            writer.show_progress(self.opt.progress != 0);
            writer.select_commits(&self.to_pack, std::mem::take(&mut self.indexed_commits));
            if !writer.build(&mut self.to_pack) {
                die!("failed to write bitmap index");
            }
            let bitmap_name = [&name, b"bitmap".as_slice()].concat();
            writer.finish(&self.to_pack, &self.written_list, &bitmap_name, self.opt.write_bitmap_options);
            self.opt.write_bitmap_index = 0;
        }

        rename_tmp_packfile_idx(self.r, &name, &idx_tmp_name);
        puts(hash.to_string());
    }

    pub(super) fn write_pack_file(&mut self) {
        let r = self.r;
        let mut nr_remaining = self.nr_result;
        let mut last_mtime = None;
        let mut bytes_written = 0;

        if self.opt.progress > i32::from(self.opt.pack_to_stdout) {
            self.progress.replace(Some(start_progress(r, tr!("Writing objects"), u64::from(self.nr_result))));
        }
        let write_order = self.compute_write_order();

        let mut i = 0;
        loop {
            let (mut f, pack_tmp_name) = if self.opt.pack_to_stdout {
                // This command is most often invoked via
                // git-upload-pack(1), which will typically chunk data
                // into pktlines. As such, we use the maximum data
                // length of them as buffer length.
                //
                // Note that we need to subtract one though to
                // accommodate for the sideband byte.
                let progress = Rc::clone(&self.progress);
                let throughput: Box<dyn FnMut(u64)> = Box::new(move |total| {
                    if let Some(progress) = &mut *progress.borrow_mut() {
                        progress.throughput(total);
                    }
                });
                let opts = HashfdOptions { throughput: Some(throughput), buffer_len: LARGE_PACKET_DATA_MAX - 1 };
                (Hashfile::with_options(r.hash_algo(), 1, b"<stdout>", opts), None)
            } else {
                let (f, name) = create_tmp_packfile(r);
                (f, Some(name))
            };

            let mut offset = write_pack_header(&mut f, nr_remaining);

            if let Some((packs, bitmap)) = self.reuse.take() {
                assert!(self.opt.pack_to_stdout);
                for pack in &packs {
                    self.reused_chunks.0.clear();
                    self.write_reused_pack(pack, &bitmap.words, &mut f);
                    if !self.reused_chunks.0.is_empty() {
                        self.reuse_packfiles_used_nr += 1;
                    }
                }
                offset = f.total() as i64;
            }

            self.written_list.clear();
            while i < write_order.len() {
                if self.write_one(&mut f, write_order[i], &mut offset) == WriteOne::Break {
                    break;
                }
                self.display_progress(self.written);
                i += 1;
            }
            let nr_written = self.written_list.len() as u32;

            bytes_written += f.total() as i64 + r.hash_algo().rawsz() as i64;
            let hash = if self.opt.pack_to_stdout {
                // We never fsync when writing to stdout since we may
                // not be writing to an actual pack file. For instance,
                // the upload-pack code passes a pipe here. Calling
                // fsync on a pipe results in unnecessary
                // synchronization with the reader on some platforms.
                f.finalize(FSYNC_COMPONENT_NONE, CSUM_HASH_IN_STREAM | CSUM_CLOSE).0
            } else if nr_written == nr_remaining {
                f.finalize(FSYNC_COMPONENT_PACK, CSUM_HASH_IN_STREAM | CSUM_FSYNC | CSUM_CLOSE).0
            } else {
                // If we wrote the wrong number of entries in the
                // header, rewrite it like in fast-import.
                let name = pack_tmp_name.as_deref().expect("not to stdout");
                let (hash, fd) = f.finalize(FSYNC_COMPONENT_PACK, 0);
                let hash = fixup_pack_header_footer(r.hash_algo(), fd, name, nr_written, Some((&hash, offset))).0;
                crate::wrapper::close(fd);
                if self.opt.write_bitmap_index != 0 {
                    if self.opt.write_bitmap_index != WRITE_BITMAP_QUIET {
                        warning!("disabling bitmap writing, packs are split due to pack.packSizeLimit");
                    }
                    self.opt.write_bitmap_index = 0;
                }
                hash
            };

            if let Some(pack_tmp_name) = pack_tmp_name {
                self.finish_pack(&pack_tmp_name, &hash, &mut last_mtime);
            }

            // mark written objects as written to previous pack
            for &e in &self.written_list {
                self.to_pack.objects[e].idx.offset = -1;
            }
            nr_remaining -= nr_written;
            if nr_remaining == 0 || i >= write_order.len() {
                break;
            }
        }

        self.stop_progress();
        if self.written != self.nr_result {
            die!("wrote {} objects while expecting {}", self.written, self.nr_result);
        }
        let result = i64::from(self.nr_result);
        trace2::data_intmax("pack-objects", Some(r), "write_pack_file/wrote", result);
        trace2::data_intmax("pack-objects", Some(r), "write_pack_file/wrote_bytes", bytes_written);
    }
}

/// `reused_chunks`: reused sets of objects. All objects in a chunk have the same
/// relative position in the original packfile and the generated packfile.
///
/// The first number is the offset of the first object of a chunk in the original
/// packfile; the second is the difference to its offset in the generated one.
#[derive(Default)]
pub(super) struct ReusedChunks(Vec<(i64, i64)>);

impl ReusedChunks {
    fn record(&mut self, original: i64, difference: i64) {
        if self.0.last().is_none_or(|last| last.1 != difference) {
            self.0.push((original, difference));
        }
    }

    /// Binary search to find the chunk that "original" is in. Note
    /// that we're not looking for an exact match, just the first
    /// chunk that contains it (which implicitly ends at the start
    /// of the next chunk.
    fn find(&self, original: i64) -> i64 {
        // The first chunk starts at zero, so we can't have gone below there.
        self.0[self.0.partition_point(|chunk| chunk.0 <= original) - 1].1
    }
}
