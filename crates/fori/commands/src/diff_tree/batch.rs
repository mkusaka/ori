mod parallel;
use super::{
    options::{Names, Options},
    queue::{Pair, Queue, name},
    render::{File, Pass, Render},
};
use crate::output_error;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::Item;
use fori_odb::{Batch, Body, ObjectStore, Reader};
use std::io::Write;

pub(super) struct Batches<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    pub(super) reader: Reader<'a, H>,
    pub(super) display_only: bool,
    pub(super) defer: bool,
    page: Batch<H>,
    ids: Vec<Id<H>>,
    widths: Vec<usize>,
    old: Vec<u8>,
    new: Vec<u8>,
    minimum: usize,
    pub high: bool,
}

pub(super) fn unchanged_blob_body<H: HashKind>(opts: &Options, p: &Pair<H>) -> bool {
    // Identical blobs may have different textconv drivers across a rename.
    p.old.id == p.new.id
        && (p.from.is_some() || p.old.mode != p.new.mode)
        && blob(p.old)
        && (opts.stat || opts.numstat || opts.drivers.as_ref().is_some_and(|d| d.has_program()))
}

fn blob<H: HashKind>(item: Item<H>) -> bool {
    item.mode != 0 && item.mode != 0o160000
}

fn body<'a, 'p: 'a, H: HashKind>(
    reader: &mut Reader<'_, H>,
    display_only: bool,
    q: &'a Queue<H>,
    item: Item<H>,
    dirty: bool,
    buf: &'a mut Vec<u8>,
    results: &mut impl Iterator<Item = Result<Body<'p, H>>>,
) -> Result<&'a [u8]> {
    if item.mode == 0 {
        return Ok(b"");
    }
    if item.mode == 0o160000 {
        buf.clear();
        writeln!(buf, "Subproject commit {}{}", item.id, if dirty { "-dirty" } else { "" }).map_err(output_error)?;
        return Ok(buf);
    }
    if let Some(data) = q.content(item.id) {
        return Ok(data);
    }
    match results.next().ok_or_else(|| Error::corrupt("missing object result"))?? {
        Body::Bytes(ObjectKind::Blob, bytes) => Ok(bytes),
        Body::Stream(id) => {
            let kind = if display_only { reader.read_display(&id, buf)? } else { reader.read(&id, buf)? };
            if kind != ObjectKind::Blob {
                return Err(Error::corrupt("expected blob"));
            }
            Ok(buf)
        }
        _ => Err(Error::corrupt("expected blob")),
    }
}

impl<'a, H: HashKind> Batches<'a, H> {
    pub(super) fn new(store: &'a ObjectStore<H>, minimum: usize, high: bool) -> Self {
        Self {
            store,
            reader: store.reader(),
            display_only: false,
            defer: false,
            page: Batch::new(4 * 1024 * 1024),
            ids: Vec::new(),
            widths: Vec::new(),
            old: Vec::new(),
            new: Vec::new(),
            minimum,
            high,
        }
    }

    pub(super) fn minimum(&mut self) -> Result<usize> {
        if self.minimum == 0 {
            self.minimum = crate::revision::auto_minimum(self.store)?;
        }
        Ok(self.minimum)
    }

    // A combined patch intersects selected pairs, not rendered hunks. Keep the
    // entire parent queue until pickaxe-all and all-or-none status are known.
    pub(super) fn select(&mut self, q: &mut Queue<H>, opts: &Options) -> Result<()> {
        let mut selection = Render::default();
        selection.pass = Pass::Search;
        if !self.pairs(q, &q.pairs, opts, &mut selection, None)? {
            q.clear();
        } else if !selection.omitted.is_empty() {
            q.pairs.retain(|p| !selection.omitted.contains(&p.path.start));
        }
        Ok(())
    }

    pub(super) fn render(
        &mut self,
        q: &Queue<H>,
        opts: &Options,
        out: &mut Render,
        links: Option<&super::gitlinks::Links<'_>>,
    ) -> Result<bool> {
        let _phase = fori_core::trace::region("diff", "render");
        let workers = parallel::workers(q, opts);
        // Worker-local renderers do not own the remerge conflict headers.
        if workers > 1 && !out.remerge_order && out.conflicts.is_empty() {
            return parallel::render(self, q, opts, out, workers);
        }
        // Git probes all raw records before converting any patch bodies. A helper
        // can return different contents on the second call, even for one path.
        if opts.patch && opts.names == Names::Raw && !opts.quiet && opts.driver_probe() {
            out.pass = Pass::Records;
            let records = self.pairs(q, &q.pairs, opts, out, links)?;
            out.pass = Pass::Patch;
            let patches = self.pairs(q, &q.pairs, opts, out, links)?;
            out.pass = Pass::All;
            return Ok(patches || records && !opts.line_stats());
        }
        self.pairs(q, &q.pairs, opts, out, links)
    }

    fn pairs(
        &mut self,
        q: &Queue<H>,
        pairs: &[Pair<H>],
        opts: &Options,
        out: &mut Render,
        links: Option<&super::gitlinks::Links<'_>>,
    ) -> Result<bool> {
        let stop_on_change =
            if out.pass == Pass::Search { opts.pickaxe_all } else { opts.quiet && opts.driver_probe() };
        let mut changed = false;
        let mut patches = Vec::new();
        // Probe each loose fanout directory once per queue slice, not once per body page.
        self.widths.clear();
        let mut null_width = usize::MAX;
        if out.pass != Pass::Search
            && ((opts.patch || opts.driver_probe()) && !opts.full_index || opts.names == Names::Raw && !opts.full_raw)
        {
            self.ids.clear();
            for p in pairs {
                self.ids.extend([p.old.id, p.new.id]);
            }
            let raw_abbrev = opts.names == Names::Raw && !opts.full_raw;
            if raw_abbrev {
                self.ids.push(Id::null());
            }
            self.widths.resize(self.ids.len(), 0);
            let minimum = self.minimum()?;
            #[cfg(test)]
            tests::WIDTH_BATCHES.set(tests::WIDTH_BATCHES.get() + 1);
            self.store.abbreviations(&self.ids, minimum, &mut self.widths)?;
            if raw_abbrev {
                null_width = self.widths.pop().unwrap_or(usize::MAX);
            }
        }
        let mut sizes = self.widths.as_chunks::<2>().0.iter();
        for group in pairs.chunks(64) {
            self.ids.clear();
            if opts.bodies() {
                for p in group {
                    if p.status == b'U' && opts.pickaxe.is_none() || p.directory() {
                        continue;
                    }
                    if unchanged_blob_body(opts, p) && q.content(p.old.id).is_none() {
                        self.ids.push(p.old.id);
                    }
                    for item in [p.old, p.new] {
                        if !blob(item) {
                            continue;
                        }
                        // Raw output preserves invalid tree entries, but a present
                        // file with a null id is not the empty side of a patch.
                        if item.id.is_null() {
                            return Err(Error::corrupt("null blob id"));
                        }
                        if p.old.id != p.new.id && q.content(item.id).is_none() {
                            self.ids.push(item.id);
                        }
                    }
                }
            }
            opts.blob_ids(&mut self.ids)?;
            let mut results = self.reader.read_for_display_if(self.display_only, &self.ids, &mut self.page);
            for pair in group {
                let widths = sizes.next().copied().unwrap_or([usize::MAX; 2]);
                let path = name(&q.paths, pair.path.clone())?;
                let from = pair.from.clone().map(|r| name(&q.paths, r)).transpose()?;
                let dirty = pair.dirty != *b"..";
                let (old, new) = if pair.directory() || pair.status == b'U' && opts.pickaxe.is_none() {
                    (b"".as_slice(), b"".as_slice())
                } else if unchanged_blob_body(opts, pair) {
                    let data =
                        body(&mut self.reader, self.display_only, q, pair.old, false, &mut self.old, &mut results)?;
                    (data, data)
                } else if opts.bodies() && (pair.old.id != pair.new.id || dirty) {
                    (
                        body(
                            &mut self.reader,
                            self.display_only,
                            q,
                            pair.old,
                            dirty && opts.reverse,
                            &mut self.old,
                            &mut results,
                        )?,
                        body(
                            &mut self.reader,
                            self.display_only,
                            q,
                            pair.new,
                            dirty && !opts.reverse,
                            &mut self.new,
                            &mut results,
                        )?,
                    )
                } else {
                    (b"".as_slice(), b"".as_slice())
                };
                #[cfg(test)]
                tests::observe(new);
                let start = out.patch.len();
                changed |=
                    out.file(opts, File { pair, from, path, old, new, widths, null_width, high: self.high }, links)?;
                if out.remerge_order && start < out.patch.len() {
                    patches.push((from.unwrap_or(path), start..out.patch.len()));
                }
                if changed && stop_on_change {
                    return Ok(true);
                }
            }
        }
        // Reorder complete patches only, without repeating body reads or conversions.
        if !patches.is_sorted_by_key(|(path, _)| *path) {
            patches.sort_by_key(|(path, _)| *path);
            let mut sorted = Vec::with_capacity(out.patch.len());
            for (_, span) in patches {
                sorted.extend_from_slice(&out.patch[span]);
            }
            out.patch = sorted;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests;
