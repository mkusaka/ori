//! Dense two-parent diffs. The result is the common coordinate system: each
//! parent contributes deleted lines at gaps and a bit for each added line.
use super::{Names, Options};
use crate::{output_error, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    Item, quote_path,
    text::{Workspace, is_binary},
};
use fori_odb::{Batch, Body, ObjectStore};
use std::io::Write;

pub(super) struct Combined<'a, H: HashKind> {
    pub path: &'a [u8],
    pub parents: &'a [Item<H>],
    pub sources: &'a [&'a [u8]],
    pub result: Item<H>,
    pub work: Option<&'a [u8]>,
}

impl<H: HashKind> Combined<'_, H> {
    pub(super) fn render(
        &self,
        store: &ObjectStore<H>,
        opts: &Options,
        high: bool,
        minimum: usize,
        full: bool,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if opts.quiet {
            return Ok(());
        }
        let c = self.result;
        let oid = |id: Id<H>, out: &mut Vec<u8>| -> Result<()> {
            let hex = id.hex();
            let wide = if opts.names == Names::Raw { full } else { opts.full_index };
            out.extend_from_slice(if wide { hex.as_bytes() } else { revision::abbreviated(store, id, &hex, minimum)? });
            Ok(())
        };
        if opts.names != Names::None {
            if opts.names == Names::Raw {
                out.extend(std::iter::repeat_n(b':', self.parents.len()));
                for item in self.parents.iter().chain([&c]) {
                    write!(out, "{:06o} ", item.mode).map_err(output_error)?;
                }
                for id in self.parents.iter().chain([&c]).map(|i| i.id) {
                    let start = out.len();
                    oid(id, out)?;
                    if opts.ellipsis && out.len() - start < H::LEN * 2 {
                        out.extend_from_slice(b"...");
                    }
                    out.push(b' ');
                }
            }
            if opts.names != Names::Only {
                for (i, parent) in self.parents.iter().enumerate() {
                    out.push(if self.sources.get(i).is_some_and(|p| *p != self.path) {
                        b'R'
                    } else if self.work.is_some() {
                        b'M'
                    } else if parent.mode == 0 {
                        b'A'
                    } else if c.mode == 0 {
                        b'D'
                    } else {
                        b'M'
                    });
                }
                out.push(if opts.z { 0 } else { b'\t' });
                for source in self.sources.iter().filter(|_| opts.combined_paths) {
                    if opts.z {
                        out.extend_from_slice(source);
                    } else {
                        quote_path(out, source, high);
                    }
                    out.push(if opts.z { 0 } else { b'\t' });
                }
            }
            if opts.z {
                out.extend_from_slice(self.path);
            } else {
                quote_path(out, self.path, high);
            }
            out.push(opts.term());
            return Ok(());
        }
        if !opts.patch {
            return Ok(());
        }
        let Some(first) = self.parents.first() else { return Err(Error::corrupt("missing combined parent")) };
        if self.parents.len() >= u64::BITS as usize {
            return Err(Error::unsupported("too many combined patch parents"));
        }
        out.extend_from_slice(if opts.non_dense { b"diff --combined " } else { b"diff --cc " });
        quote_path(out, self.path, high);
        out.extend_from_slice(b"\nindex ");
        for (i, parent) in self.parents.iter().enumerate() {
            if i != 0 {
                out.push(b',');
            }
            oid(parent.id, out)?;
        }
        out.extend_from_slice(b"..");
        oid(c.id, out)?;
        out.push(b'\n');
        let created = self.parents.iter().all(|p| p.mode == 0);
        if created {
            writeln!(out, "new file mode {:06o}", c.mode).map_err(output_error)?;
        } else if self.parents.iter().any(|p| p.mode != c.mode) {
            if c.mode == 0 {
                out.extend_from_slice(b"deleted file ");
            }
            out.extend_from_slice(b"mode ");
            for (i, p) in self.parents.iter().enumerate() {
                if i != 0 {
                    out.push(b',');
                }
                write!(out, "{:06o}", p.mode).map_err(output_error)?;
            }
            if c.mode != 0 {
                write!(out, "..{:06o}", c.mode).map_err(output_error)?;
            }
            out.push(b'\n');
        }
        let items = self.parents.iter().copied().chain([c]);
        let ids: Vec<_> = items
            .clone()
            .filter(|item| item.mode != 0 && !item.id.is_null() && item.mode != 0o160000)
            .map(|item| item.id)
            .collect();
        let mut page = Batch::new(4 * 1024 * 1024);
        let mut reader = store.reader();
        let mut bodies = reader.read_into(&ids, &mut page);
        let mut load = |item: Item<H>| -> Result<std::borrow::Cow<'_, [u8]>> {
            if item.mode == 0 {
                return Ok(std::borrow::Cow::Borrowed(b""));
            }
            if item.id.is_null() {
                return self.work.map(std::borrow::Cow::Borrowed).ok_or_else(|| Error::corrupt("null blob id"));
            }
            if item.mode == 0o160000 {
                return Ok(std::borrow::Cow::Owned(format!("Subproject commit {}\n", item.id).into_bytes()));
            }
            match bodies.next().ok_or_else(|| Error::corrupt("missing combined diff body"))?? {
                Body::Bytes(ObjectKind::Blob, data) => Ok(std::borrow::Cow::Borrowed(data)),
                Body::Stream(id) => {
                    let mut data = Vec::new();
                    if reader.read(&id, &mut data)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected blob"));
                    }
                    Ok(std::borrow::Cow::Owned(data))
                }
                _ => Err(Error::corrupt("expected blob")),
            }
        };
        let mut contents = items.clone().map(&mut load).collect::<Result<Vec<_>>>()?;
        let mut binary = None;
        if let Some(drivers) = &opts.drivers {
            let choice = drivers.choose(self.path, if c.mode == 0 { first.mode } else { c.mode });
            binary = choice.binary;
            for (item, bytes) in items.zip(&mut contents) {
                if let std::borrow::Cow::Owned(converted) = choice.convert_blob(
                    self.path,
                    bytes,
                    item.mode,
                    item.id.is_null(),
                    Some(item.id.hex().as_bytes()),
                )? {
                    *bytes = std::borrow::Cow::Owned(converted);
                    binary = Some(false);
                }
            }
        }
        if !opts.unified.force_text
            && binary
                .unwrap_or_else(|| contents.iter().any(|data| data.len() > opts.big_file_threshold || is_binary(data)))
        {
            out.extend_from_slice(b"Binary files differ\n");
            return Ok(());
        }
        let mut header = |mark: &[u8], prefix: &[u8], path: &[u8], absent: bool| {
            out.extend_from_slice(mark);
            if absent {
                out.extend_from_slice(b"/dev/null");
            } else {
                quote_path(out, &[prefix, path].concat(), high);
            }
            out.push(b'\n');
        };
        if !opts.combined_paths {
            header(b"--- ", b"a/", self.path, created);
        } else {
            for (source, parent) in self.sources.iter().zip(self.parents) {
                header(b"--- ", b"a/", source, parent.mode == 0);
            }
        }
        header(b"+++ ", b"b/", self.path, c.mode == 0);
        if (c.mode != 0 || self.work.is_none())
            && let Some((result, parents)) = contents.split_last()
        {
            hunks(parents, result, opts, out)?;
        }
        Ok(())
    }
}

mod coalesce;

#[derive(Clone, Copy)]
struct Row<'a> {
    text: &'a [u8],
    mask: u64,
    removed: bool,
}

fn lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|&c| c == b'\n').collect()
}

fn hunks(old: &[std::borrow::Cow<'_, [u8]>], result: &[u8], opts: &Options, out: &mut Vec<u8>) -> Result<()> {
    let mut workspace = Workspace::default();
    let new = lines(result);
    let mut added = vec![0u64; new.len()];
    let mut deleted = Vec::new();
    for (i, base) in old.iter().enumerate() {
        let bit = 1u64 << i;
        let original = lines(base);
        for edit in workspace.diff(base, result, opts.unified.diff) {
            if edit.ignorable {
                continue;
            }
            for mask in added.get_mut(edit.new.clone()).unwrap_or_default() {
                *mask |= bit;
            }
            for &text in original.get(edit.old.clone()).unwrap_or_default() {
                deleted.push((edit.new.start, Row { text, mask: bit, removed: true }));
            }
        }
    }
    deleted.sort_by_key(|(at, _)| *at);
    let mut deleted = deleted.as_slice();
    let mut alignment = coalesce::Alignment::default();
    let mut previous = Vec::new();
    let mut rows: Vec<Row<'_>> = Vec::new();
    let mut changes = Vec::new();
    for i in 0..=new.len() {
        let mut mask = added.get(i).copied().unwrap_or_default();
        if deleted.first().is_some_and(|(at, _)| *at == i) {
            let (lost, rest) = deleted.split_at(deleted.partition_point(|(at, _)| *at == i));
            deleted = rest;
            let start = rows.len();
            for group in lost.chunk_by(|(_, a), (_, b)| a.mask == b.mask) {
                if let Some((_, row)) = group.first() {
                    mask |= row.mask;
                }
                previous.clear();
                previous.extend(rows.drain(start..).map(|r| (i, r)));
                alignment.append(&previous, group, opts.unified.diff.whitespace, &mut rows);
            }
        }
        if let Some((&text, &mask)) = new.get(i).zip(added.get(i)) {
            rows.push(Row { text, mask, removed: false });
        }
        if mask != 0 {
            changes.push((i, mask));
        }
    }
    let ctx = opts.unified.context;
    let mut ranges: Vec<(usize, usize, u64)> = Vec::new();
    for (i, mask) in changes {
        let start = i.saturating_sub(ctx);
        let end = i.saturating_add(ctx).saturating_add(1).min(new.len());
        if let Some((_, last, bits)) = ranges.last_mut()
            && start <= *last
        {
            *last = end;
            *bits |= mask;
        } else {
            ranges.push((start, end, mask));
        }
    }
    let mut coords = vec![0usize; old.len() + 1];
    let mut rows = rows.into_iter().peekable();
    let mut body = Vec::new();
    for (start, end, mask) in ranges {
        if mask != (1u64 << old.len()) - 1 && !opts.non_dense {
            continue;
        }
        body.clear();
        let mut comment = None;
        let mut from = None;
        while let Some(row) = rows.peek() {
            let at = coords.last().copied().unwrap_or_default();
            if at >= end && !(row.removed && at == new.len()) {
                break;
            }
            if at >= start {
                from.get_or_insert_with(|| coords.clone());
            } else if !row.removed
                && row.text.first().is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
            {
                comment = Some(row.text);
            }
            for (i, n) in coords.iter_mut().take(old.len()).enumerate() {
                let marked = row.mask & (1u64 << i) != 0;
                if marked == row.removed {
                    *n = n.saturating_add(1);
                }
                if at >= start {
                    body.push(if !marked {
                        b' '
                    } else if row.removed {
                        b'-'
                    } else {
                        b'+'
                    });
                }
            }
            if !row.removed
                && let Some(n) = coords.last_mut()
            {
                *n = n.saturating_add(1);
            }
            if at >= start {
                body.extend_from_slice(row.text);
                if !row.text.ends_with(b"\n") {
                    body.push(b'\n');
                }
            }
            rows.next();
        }
        if let Some(from) = from {
            out.extend(std::iter::repeat_n(b'@', coords.len()));
            for (i, (a, b)) in from.into_iter().zip(&coords).enumerate() {
                let sign = if i == old.len() { '+' } else { '-' };
                write!(out, " {sign}{},{}", a.saturating_add(1), b.saturating_sub(a)).map_err(output_error)?;
            }
            out.push(b' ');
            out.extend(std::iter::repeat_n(b'@', coords.len()));
            // combine-diff.c uses the final non-space offset as the byte count.
            if let Some(line) = comment
                && let Some(end) = line[..line.len().min(40)].iter().rposition(|b| !b.is_ascii_whitespace())
                && end != 0
            {
                out.push(b' ');
                out.extend_from_slice(&line[..end]);
            }
            out.push(b'\n');
            out.extend_from_slice(&body);
        }
    }
    Ok(())
}
