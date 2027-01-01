//! Combined diffs. The result is the common coordinate system: each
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
    pub sources: &'a [(u8, &'a [u8])],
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
        names: Names,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if opts.quiet {
            return Ok(());
        }
        let c = self.result;
        let items = self.parents.iter().copied().chain([c]);
        let oid = |id: Id<H>, out: &mut Vec<u8>| -> Result<()> {
            let hex = id.hex();
            let wide = if names == Names::Raw { opts.full_raw } else { opts.full_index };
            out.extend_from_slice(if wide { hex.as_bytes() } else { revision::abbreviated(store, id, &hex, minimum)? });
            Ok(())
        };
        if names != Names::None {
            if names == Names::Raw {
                out.extend_from_slice(&opts.line_prefix);
                out.extend(std::iter::repeat_n(b':', self.parents.len()));
                for item in items.clone() {
                    write!(out, "{:06o} ", item.mode).map_err(output_error)?;
                }
                for id in items.clone().map(|i| i.id) {
                    let start = out.len();
                    oid(id, out)?;
                    if opts.ellipsis && out.len() - start < H::LEN * 2 {
                        out.extend_from_slice(b"...");
                    }
                    out.push(b' ');
                }
            }
            if names != Names::Only {
                for (i, parent) in self.parents.iter().enumerate() {
                    out.push(if let Some(&(status, _)) = self.sources.get(i) {
                        status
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
            }
            let sources =
                self.sources.iter().map(|&(_, path)| path).filter(|_| opts.combined_paths && names != Names::Only);
            for path in sources.chain([self.path]) {
                if names != Names::Only {
                    out.push(if opts.z { 0 } else { b'\t' });
                }
                if opts.z {
                    out.extend_from_slice(path);
                } else {
                    quote_path(out, path, high);
                }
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
        let start = out.len();
        let meta = opts.colour.slot("meta", b"\x1b[1m");
        let reset = opts.colour.reset();
        let begin = |out: &mut Vec<u8>| {
            if opts.record_prefix {
                out.extend_from_slice(&opts.line_prefix);
            }
            out.extend_from_slice(meta);
        };
        let end = |out: &mut Vec<u8>| {
            out.extend_from_slice(reset);
            out.push(b'\n');
        };
        begin(out);
        out.extend_from_slice(if opts.non_dense { b"diff --combined " } else { b"diff --cc " });
        quote_path(out, self.path, high);
        end(out);
        begin(out);
        out.extend_from_slice(b"index ");
        for (i, parent) in self.parents.iter().enumerate() {
            if i != 0 {
                out.push(b',');
            }
            oid(parent.id, out)?;
        }
        out.extend_from_slice(b"..");
        oid(c.id, out)?;
        end(out);
        let created = self.parents.iter().all(|p| p.mode == 0);
        let mode_differs = self.parents.iter().any(|p| p.mode != c.mode);
        if created {
            begin(out);
            write!(out, "new file mode {:06o}", c.mode).map_err(output_error)?;
            end(out);
        } else if mode_differs {
            // Only creation and deletion carry the metadata prefix and colour.
            if c.mode == 0 {
                begin(out);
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
            end(out);
        }
        let mut ids: Vec<_> = items
            .clone()
            .filter(|item| item.mode != 0 && !item.id.is_null() && item.mode != 0o160000)
            .map(|item| item.id)
            .collect();
        opts.blob_ids(&mut ids)?;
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
                    (opts.blob_id(item.id)? == item.id).then_some(item.id.hex().as_bytes()),
                )? {
                    *bytes = std::borrow::Cow::Owned(converted);
                    binary = Some(false);
                }
            }
        }
        // -a affects parent selection, not the combined renderer's binary notice.
        if binary.unwrap_or_else(|| contents.iter().any(|data| is_binary(data))) {
            out.extend_from_slice(b"Binary files differ\n");
            return Ok(());
        }
        let mut header = |mark: &[u8], prefix: &[u8], path: &[u8], absent: bool| {
            begin(out);
            out.extend_from_slice(mark);
            if absent {
                out.extend_from_slice(b"/dev/null");
            } else {
                quote_path(out, &[prefix, path].concat(), high);
            }
            end(out);
        };
        let (a, b) = opts.patch_prefixes();
        if !opts.combined_paths {
            header(b"--- ", a, self.path, created);
        } else {
            for ((_, source), parent) in self.sources.iter().zip(self.parents) {
                header(b"--- ", a, source, parent.mode == 0);
            }
        }
        header(b"+++ ", b, self.path, c.mode == 0);
        if (c.mode != 0 || self.work.is_none())
            && let Some((result, parents)) = contents.split_last()
        {
            let body = out.len();
            hunks(parents, result, opts, out)?;
            // Dense selection or an exact rename can leave no patch after the raw record.
            if body == out.len() && !mode_differs && self.work.is_none() {
                out.truncate(start);
            }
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
    let prefix = if opts.record_prefix { opts.line_prefix.as_slice() } else { &[] };
    let old_colour = opts.colour.slot("old", b"\x1b[31m");
    let new_colour = opts.colour.slot("new", b"\x1b[32m");
    let context = opts.colour.slot("context", b"");
    let reset = opts.colour.reset();
    let mut workspace = Workspace::default();
    let new = lines(result);
    let mut added = vec![0u64; new.len()];
    let mut deleted = Vec::new();
    for (i, base) in old.iter().enumerate() {
        let bit = 1u64 << i;
        let original = lines(base);
        for edit in workspace.diff_without_context(base, result, opts.unified.diff) {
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
        if let Some(&mask) = added.get(i).filter(|&&mask| mask != 0) {
            changes.push((i, mask));
        }
        if deleted.first().is_some_and(|(at, _)| *at == i) {
            let (lost, rest) = deleted.split_at(deleted.partition_point(|(at, _)| *at == i));
            deleted = rest;
            let start = rows.len();
            for group in lost.chunk_by(|(_, a), (_, b)| a.mask == b.mask) {
                previous.clear();
                previous.extend(rows.drain(start..).map(|r| (i, r)));
                alignment.append(&previous, group, opts.unified.diff.whitespace, &mut rows);
            }
            changes.extend(rows.get(start..).unwrap_or_default().iter().map(|r| (i, r.mask)));
        }
        if let Some((&text, &mask)) = new.get(i).zip(added.get(i)) {
            rows.push(Row { text, mask, removed: false });
        }
    }
    changes.sort_by_key(|&(at, _)| at);
    let ctx = opts.unified.context;
    let all = (1u64 << old.len()) - 1;
    let (shown, hidden) = select(&added, &changes, ctx, (!opts.non_dense).then_some(all));
    let mut coords = vec![0usize; old.len() + 1];
    let mut rows = rows.into_iter().peekable();
    let mut body = Vec::new();
    let mut start = 0;
    while let Some(first) = shown.get(start..).and_then(|s| s.iter().position(|&s| s)) {
        start += first;
        let end = start + shown.iter().skip(start).take_while(|&&s| s).count();
        // With no context, a line that only holds removed lines is not shown.
        let unchanged = |at: usize| added.get(at).is_none_or(|&mask| mask == 0);
        let null_context = if ctx == 0 { (start..end).filter(|&at| unchanged(at)).count() } else { 0 };
        body.clear();
        let mut comment = None;
        let mut from = None;
        while let Some(row) = rows.peek() {
            let at = coords.last().copied().unwrap_or_default();
            if at >= end {
                break;
            }
            if at >= start {
                from.get_or_insert_with(|| coords.clone());
            }
            let print = at >= start
                && if row.removed { !hidden.get(at).copied().unwrap_or_default() } else { ctx != 0 || !unchanged(at) };
            if print {
                body.extend_from_slice(prefix);
                body.extend_from_slice(if row.removed {
                    old_colour
                } else if row.mask != 0 {
                    new_colour
                } else {
                    context
                });
            } else if at < start
                && !row.removed
                && row.text.first().is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
            {
                comment = Some(row.text);
            }
            for (i, n) in coords.iter_mut().take(old.len()).enumerate() {
                let marked = row.mask & (1u64 << i) != 0;
                if marked == row.removed {
                    *n = n.saturating_add(1);
                }
                if print {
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
            if print {
                let line = row.text.strip_suffix(b"\n").unwrap_or(row.text);
                let text = line.strip_suffix(b"\r").unwrap_or(line);
                body.extend_from_slice(text);
                body.extend_from_slice(reset);
                if text.len() != line.len() {
                    body.push(b'\r');
                }
                body.push(b'\n');
            }
            rows.next();
        }
        if let Some(from) = from {
            out.extend_from_slice(prefix);
            out.extend_from_slice(opts.colour.slot("frag", b"\x1b[36m"));
            out.extend(std::iter::repeat_n(b'@', coords.len()));
            for (i, (a, b)) in from.into_iter().zip(&coords).enumerate() {
                let sign = if i == old.len() { '+' } else { '-' };
                // The result's range stops before the place after its last line.
                let count = b.saturating_sub(a).min(if i == old.len() { new.len() - start } else { usize::MAX });
                let count = count.saturating_sub(null_context);
                write!(out, " {sign}{},{count}", a.saturating_add(1)).map_err(output_error)?;
            }
            out.push(b' ');
            out.extend(std::iter::repeat_n(b'@', coords.len()));
            // combine-diff.c uses the final non-space offset as the byte count.
            if let Some(line) = comment
                && let Some(end) = line[..line.len().min(40)].iter().rposition(|b| !b.is_ascii_whitespace())
                && end != 0
            {
                out.extend_from_slice(reset);
                out.extend_from_slice(context);
                out.push(b' ');
                out.extend_from_slice(reset);
                out.extend_from_slice(opts.colour.slot("func", b""));
                out.extend_from_slice(&line[..end]);
            }
            out.extend_from_slice(reset);
            out.push(b'\n');
            out.extend_from_slice(&body);
        }
        start = end;
    }
    Ok(())
}

/// combine-diff.c `make_hunks` and `give_context`: which places to show, from
/// 0 to the one after the last line, and where removed lines stay unseen.
/// `changes` holds the parents of every added or removed line, by place.
fn select(added: &[u64], changes: &[(usize, u64)], context: usize, dense: Option<u64>) -> (Vec<bool>, Vec<bool>) {
    let len = added.len() + 1;
    let mut interesting = vec![false; len];
    for &(at, _) in changes {
        if let Some(flag) = interesting.get_mut(at) {
            *flag = true;
        }
    }
    // A last line that is there only for its removals already gives context.
    let tail = |begin: usize, i: usize| {
        if begin < i && added.get(i - 1).is_none_or(|&mask| mask == 0) { i - 1 } else { i }
    };
    let next = |flags: &[bool], from: usize, want: bool| {
        flags.iter().enumerate().skip(from).find(|&(_, &f)| f == want).map_or(len, |(i, _)| i)
    };
    if let Some(all) = dense {
        let mut begin = next(&interesting, 0, true);
        while begin < len {
            let mut end = begin + 1;
            while end < len {
                if !interesting[end] {
                    let limit = tail(begin, end).saturating_add(context).min(len);
                    let Some(at) = (end..limit).rev().find(|&i| interesting[i]) else { break };
                    end = at;
                }
                end += 1;
            }
            // Keep a hunk only if it holds more than two versions, or its
            // result differs from every parent.
            let from = changes.partition_point(|&(at, _)| at < begin);
            let mut masks = changes[from..].iter().take_while(|&&(at, _)| at < end).map(|&(_, mask)| mask);
            if let Some(mask) = masks.next()
                && mask != all
                && masks.all(|other| other == mask)
            {
                interesting[begin..end].fill(false);
            }
            begin = next(&interesting, end, true);
        }
    }
    let mut hidden = vec![false; len];
    let mut i = next(&interesting, 0, true);
    while i < len {
        for at in i.saturating_sub(context)..i {
            hidden[at] |= !interesting[at];
            interesting[at] = true;
        }
        loop {
            let j = next(&interesting, i, false);
            if j == len {
                i = len;
                break;
            }
            let k = next(&interesting, j, true);
            let j = tail(i, j);
            i = k;
            if k < j.saturating_add(context) {
                interesting[j..k].fill(true);
            } else {
                interesting[j..j.saturating_add(context).min(len)].fill(true);
                break;
            }
        }
    }
    (interesting, hidden)
}
