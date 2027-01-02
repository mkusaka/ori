use super::{
    options::{Names, Options},
    queue::Pair,
    stats::Stats,
};
use crate::output_error;
use fori_core::{HashKind, Id, Result};
use fori_diff::{
    quote_path,
    text::{Stat, Workspace},
};
use std::io::Write;

#[derive(Default, PartialEq)]
pub(super) enum Pass {
    #[default]
    All,
    Search,
    Records,
    Patch,
}

#[derive(Default)]
pub(super) struct Render {
    pub conflicts: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    pub(super) remerge_order: bool,
    /// Line history's ranges, by the start of each pair's path.
    pub lines: std::collections::HashMap<usize, Vec<std::ops::Range<usize>>>,
    pub external_failed: bool,
    pub check_failed: bool,
    pub(super) pass: Pass,
    pub(super) preselected: bool,
    pub(super) request: super::Request,
    picked: bool,
    pub(super) suppressed: bool,
    pub(super) selected: bool,
    pub(super) patch_start: Option<usize>,
    // Only an emitted heading advances format: separators across batch requests.
    pub(super) previous_heading: Option<bool>,
    status_hit: bool,
    pub omitted: std::collections::HashSet<usize>,
    pub moves: super::colour::moved::Buffer,
    pub raw: Vec<u8>,
    pub patch: Vec<u8>,
    pub stats: Stats,
    pub directories: super::dirstat::Directories,
    text: Workspace,
    words: super::words::Buffer,
    continuations: Vec<usize>,
    hunks: Vec<u8>,
    a: Vec<u8>,
    b: Vec<u8>,
    scratch: Vec<u8>,
}

pub(super) struct File<'a, H: HashKind> {
    pub pair: &'a Pair<H>,
    pub from: Option<&'a [u8]>,
    pub path: &'a [u8],
    pub old: &'a [u8],
    pub new: &'a [u8],
    pub widths: [usize; 2],
    pub null_width: usize,
    pub high: bool,
}

pub(super) fn raw_ids<H: HashKind>(p: &Pair<H>, opts: &Options) -> [Id<H>; 2] {
    // A content filter runs a quiet patch before emitting the raw record.
    let unhashed = !opts.content_filter();
    let unknown = (unhashed || p.status == b'U') && p.unknown;
    let reverse = opts.reverse && p.status != b'U';
    let unscored = unhashed && opts.filesystem && (!opts.filesystem_renames || p.status == b'M');
    let copy_source = opts.filesystem_renames && opts.detection == super::Detection::Copies;
    [
        if unscored && !copy_source || unknown && reverse { Id::null() } else { p.old.id },
        if unscored || unknown && !reverse { Id::null() } else { p.new.id },
    ]
}

fn oid<H: HashKind>(out: &mut Vec<u8>, id: Id<H>, width: usize) {
    let hex = id.hex();
    out.extend_from_slice(hex.as_bytes().get(..width).unwrap_or(hex.as_bytes()));
}

impl<H: HashKind> File<'_, H> {
    pub(super) fn move_header(&self, out: &mut Vec<u8>, from: &[u8], to: &[u8]) -> Result<()> {
        let what = match self.pair.status {
            b'C' => "copy",
            b'R' => "rename",
            _ => return Ok(()),
        };
        write!(out, "similarity index {}%\n{what} from ", self.pair.score).map_err(output_error)?;
        quote_path(out, from, self.high);
        write!(out, "\n{what} to ").map_err(output_error)?;
        quote_path(out, to, self.high);
        out.push(b'\n');
        Ok(())
    }

    pub(super) fn index_line(&self, out: &mut Vec<u8>, full: bool) -> Result<()> {
        let p = self.pair;
        let [left, right] = if full { [usize::MAX; 2] } else { self.widths };
        out.extend_from_slice(b"index ");
        oid(out, p.old.id, left);
        out.extend_from_slice(b"..");
        oid(out, p.new.id, right);
        if p.old.mode == p.new.mode {
            write!(out, " {:06o}", p.old.mode).map_err(output_error)?;
        }
        out.push(b'\n');
        Ok(())
    }

    fn names(&self, opts: &Options, out: &mut Vec<u8>) -> Result<()> {
        let p = self.pair;
        if opts.record_prefix && opts.z {
            out.extend_from_slice(&opts.line_prefix);
        }
        if opts.names == Names::Raw {
            write!(out, ":{:06o} {:06o} ", p.old.mode, p.new.mode).map_err(output_error)?;
            // Internal tool records need the actual child tip and dirtiness.
            let ids = if opts.tool_raw && (p.old.mode == 0o160000 || p.new.mode == 0o160000) {
                let mut ids = raw_ids(p, opts);
                for (id, side) in ids.iter_mut().zip([p.old, p.new]) {
                    if side.mode == 0o160000 {
                        *id = side.id;
                    }
                }
                ids
            } else {
                raw_ids(p, opts)
            };
            for (id, width) in ids.into_iter().zip(self.widths) {
                let width = if opts.full_raw {
                    usize::MAX
                } else if id.is_null() {
                    self.null_width
                } else {
                    width
                };
                oid(out, id, width);
                if opts.ellipsis && width < H::LEN * 2 {
                    out.extend_from_slice(b"...");
                }
                out.push(b' ');
            }
            if opts.tool_raw && p.dirty != *b".." {
                out.extend_from_slice(if opts.reverse { b"dirty-left " } else { b"dirty-right " });
            }
        }
        let path = |out: &mut Vec<u8>, name: &[u8]| {
            if opts.z {
                out.extend_from_slice(name);
            } else {
                quote_path(out, name, self.high);
            }
        };
        if opts.names != Names::Only {
            out.push(p.status);
            if matches!(p.status, b'M' | b'T') && p.score != 0 {
                write!(out, "{:03}", p.score).map_err(output_error)?;
            }
            let sep = if opts.z { 0 } else { b'\t' };
            if let Some(from) = self.from {
                if !matches!(p.status, b'C' | b'R') {
                    out.push(sep);
                    path(out, from);
                    out.push(opts.term());
                    return Ok(());
                }
                write!(out, "{:03}", p.score).map_err(output_error)?;
                out.push(sep);
                path(out, from);
            }
            out.push(sep);
        }
        if opts.filesystem && opts.names == Names::Only && p.new.mode == 0 {
            path(out, b"/dev/null");
        } else {
            path(out, self.path);
        }
        out.push(opts.term());
        Ok(())
    }
}

fn label(out: &mut Vec<u8>, scratch: &mut Vec<u8>, prefix: &[u8], base: &[u8], name: &[u8], high: bool) {
    scratch.clear();
    scratch.extend_from_slice(prefix);
    scratch.extend_from_slice(base);
    scratch.extend_from_slice(name);
    out.clear();
    quote_path(out, scratch, high);
}

impl Render {
    pub(super) fn clear_patch(&mut self) {
        self.patch.clear();
        self.continuations.clear();
    }

    // Capture before adding text stats: raw names and numstat can contain literal LF.
    pub(super) fn framed_len(&self, opts: &Options) -> usize {
        if opts.record_prefix && (opts.z || opts.check) { self.raw.len() + self.stats.numbers.len() } else { 0 }
    }

    pub(super) fn write(&self, opts: &Options, out: &mut dyn Write, records: usize) -> Result<()> {
        let (framed, text) = self
            .raw
            .split_at_checked(records)
            .ok_or_else(|| fori_core::Error::corrupt("invalid diff record boundary"))?;
        out.write_all(framed).map_err(output_error)?;
        opts.write_output(out, text)?;
        if self.continuations.is_empty() {
            return opts.write_output(out, &self.patch);
        }
        let mut offsets = self.continuations.iter().copied().peekable();
        let mut at = 0;
        for line in self.patch.split_inclusive(|&c| c == b'\n') {
            if offsets.next_if_eq(&at).is_none() {
                out.write_all(&opts.line_prefix).map_err(output_error)?;
            }
            out.write_all(line).map_err(output_error)?;
            at += line.len();
        }
        Ok(())
    }

    // Retain the text workspace and scratch buffers, not decisions or totals
    // from an earlier diff-tree --stdin comparison.
    pub(super) fn next_request(&mut self) {
        self.conflicts.clear();
        self.remerge_order = false;
        self.stats = Stats::default();
        self.directories = Default::default();
        self.omitted.clear();
        self.picked = false;
        self.status_hit = false;
        self.selected = false;
        self.patch_start = None;
    }

    pub(super) fn discard(&self, opts: &Options) -> bool {
        !self.preselected
            && (opts.pickaxe_all && !self.picked
                || opts.pickaxe.is_some() && opts.statuses.all_or_none() && !self.status_hit)
    }

    pub(super) fn finish_patch(&mut self, opts: &Options) {
        self.moves.finish(opts.moved, &opts.colour, opts.highlight, &mut self.patch);
        let Some([plus, minus, context]) = opts.indicators else { return };
        if opts.words.is_some() {
            return;
        }
        // Substitute only after moved-line and whitespace classification;
        // neither the file labels nor a literal leading '+' are indicators.
        let mut hunk = false;
        let mut omit = Vec::new();
        let mut offset = 0;
        for mut line in self.patch.split_mut(|&b| b == b'\n') {
            let end = offset + line.len();
            offset = end + 1;
            while line.starts_with(b"\x1b[")
                && let Some(end) = line.iter().position(|&c| c == b'm')
            {
                line = &mut line[end + 1..];
            }
            if line.starts_with(b"diff --") {
                hunk = false;
            } else if line.starts_with(b"@@ ") {
                hunk = true;
            } else if hunk && let Some(sign) = line.first_mut() {
                *sign = match *sign {
                    b'+' => plus,
                    b'-' => minus,
                    b' ' => context,
                    _ => continue,
                };
                if *sign == 0 {
                    omit.push(end - line.len());
                }
            }
        }
        // Empty indicators suppress just the marker, not NUL bytes in forced text.
        if !omit.is_empty() {
            let mut indices = omit.into_iter().peekable();
            let mut i = 0;
            self.patch.retain(|_| {
                let keep = indices.next_if_eq(&i).is_none();
                i += 1;
                keep
            });
        }
    }

    pub(super) fn file<H: HashKind>(
        &mut self,
        opts: &Options,
        file: File<'_, H>,
        links: Option<&super::gitlinks::Links<'_>>,
    ) -> Result<bool> {
        let selecting = self.pass == Pass::Search;
        let mut patch = opts.patch && self.pass != Pass::Records;
        let mut external = None;
        let names = opts.names != Names::None && self.pass != Pass::Patch;
        let mut rewritten;
        // A tree participates in raw output and summaries, but has no file
        // contents to check, convert, count or emit as a patch.
        if file.pair.directory() {
            if opts.pickaxe.is_some() {
                return Err(fori_core::Error::invalid("unable to read files to diff"));
            }
            self.suppressed = true;
            let path = opts.display_path(file.path);
            if !opts.content_filter() && !opts.quiet && names {
                let from = file.from.map(|p| opts.display_path(p));
                File { path, from, ..file }.names(opts, &mut self.raw)?;
            }
            if self.pass != Pass::Records
                && let Some(settings) = opts.dirstat
                && file.pair.old.id != file.pair.new.id
            {
                self.directories.tree(settings, path);
            }
            return Ok(!opts.content_filter());
        }
        let file = if opts.break_rewrites && !opts.filesystem && !opts.queue_rewrites() && file.pair.rewrite_candidate()
        {
            rewritten = file.pair.clone();
            rewritten.score = super::rewrite::score(file.old, file.new, opts.break_scores).unwrap_or_default();
            File { pair: &rewritten, ..file }
        } else {
            file
        };
        let p = file.pair;
        let mut unified = opts.unified;
        let anchors;
        if !opts.anchors.is_empty() {
            anchors = opts.anchors.iter().map(Vec::as_slice).collect::<Vec<_>>();
            unified.diff.algorithm = fori_diff::text::Algorithm::Patience(&anchors);
        }
        let raw = (file.old, file.new);
        let mut driver_binary = None;
        let (old, new);
        let drivers = opts.drivers.as_ref().filter(|_| selecting || !opts.check || opts.driver_probe());
        let file = if let Some(drivers) = drivers {
            let mode = if p.old.mode == 0 { p.new.mode } else { p.old.mode };
            let choice = drivers.choose(file.from.unwrap_or(file.path), mode);
            if !opts.explicit_algorithm
                && let Some(algorithm) = choice.algorithm
            {
                (unified.diff.algorithm, unified.diff.minimal) = algorithm;
            }
            if !selecting && (patch || opts.content_probe()) {
                let start = self.patch.len();
                let visible = patch && !opts.quiet;
                external = choice
                    .external(opts, &file, visible.then_some(&mut self.patch))
                    .inspect_err(|_| self.external_failed = true)?;
                if external.is_some() && opts.record_prefix && visible {
                    // The helper owns its stdout. Only the metadata passed to it gets a line prefix.
                    let mut offset = start;
                    for line in self.patch.get(start..).unwrap_or_default().split_inclusive(|&c| c == b'\n') {
                        self.continuations.push(offset);
                        offset += line.len();
                    }
                }
                patch &= external.is_none();
                if let Some(changed) = external
                    && (opts.quiet || !names && !opts.line_stats() && opts.dirstat.is_none() && !opts.check)
                {
                    return Ok(changed);
                }
            }
            if !selecting
                && (patch || opts.functions)
                && let Some(driver) = choice.hunk_driver(&mut self.text)?
            {
                unified.driver = driver;
            }
            let destination =
                (file.from.is_some() || p.new.mode != mode).then(|| drivers.choose(file.path, p.new.mode));
            let after = destination.as_ref().unwrap_or(&choice);
            let left = choice.converter(p.old.mode).is_some();
            let right = after.converter(p.new.mode).is_some();
            let binary = |attr: Option<bool>, bytes: &[u8]| {
                attr.unwrap_or_else(|| bytes.len() > opts.big_file_threshold || fori_diff::text::is_binary(bytes))
            };
            let old_binary = p.old.mode != 0 && binary(choice.binary, file.old);
            let new_binary = p.new.mode != 0 && binary(after.binary, file.new);
            if choice.binary.is_some() || after.binary.is_some() || left || right {
                driver_binary = Some(old_binary || new_binary);
            }
            // -G and patch generation test the unconverted sides before starting either helper.
            let blocked = !unified.force_text && ((!left && old_binary) || (!right && new_binary));
            let count = selecting && matches!(opts.pickaxe, Some(super::pickaxe::Search::Occurrences { .. }));
            let display = (patch && !opts.quiet || opts.content_probe()) && !choice.external_command();
            if (selecting || display) && (left || right) && (!blocked || count) {
                old = choice.convert_blob(
                    file.from.unwrap_or(file.path),
                    file.old,
                    p.old.mode,
                    p.unknown && opts.reverse,
                    (!opts.filesystem && opts.blob_id(p.old.id)? == p.old.id).then_some(p.old.id.hex().as_bytes()),
                )?;
                new = after.convert_blob(
                    file.path,
                    file.new,
                    p.new.mode,
                    p.unknown && !opts.reverse,
                    (!opts.filesystem && opts.blob_id(p.new.id)? == p.new.id).then_some(p.new.id.hex().as_bytes()),
                )?;
                unified.force_text = true;
                File { old: &old, new: &new, ..file }
            } else {
                unified.force_text |= driver_binary == Some(false);
                file
            }
        } else {
            file
        };
        if let Some(search) = &opts.pickaxe
            && !self.preselected
        {
            let hit = search.matches(&mut self.text, file.old, file.new, unified.force_text, driver_binary)?;
            if selecting {
                if !hit && !opts.pickaxe_all {
                    self.omitted.insert(p.path.start);
                }
                return Ok(hit);
            }
            self.picked |= hit;
            // With --pickaxe-all the search hit and the matching status may be on different paths.
            let mut selected = hit || opts.pickaxe_all;
            if opts.statuses.all_or_none() {
                self.status_hit |= selected && opts.statuses.matches(p.filter_status());
            } else if opts.pickaxe_all && opts.statuses.active() {
                selected = opts.statuses.matches(p.filter_status());
            }
            if !selected {
                if opts.merge_summary.is_some() {
                    self.omitted.insert(p.path.start);
                }
                return Ok(false);
            }
        }
        let check = |render: &mut Self| {
            if !opts.quiet {
                // Conversion can select a file, but whitespace diagnostics use the original postimage.
                let original = File { old: raw.0, new: raw.1, ..file };
                render.check_failed |= super::check::inspect(opts, &original, &mut render.text, &mut render.raw)?;
            }
            Ok(true)
        };
        let notification = p.status == b'U' && self.conflicts.contains_key(file.path);
        if opts.check && !opts.content_filter() && !notification {
            return check(self);
        }
        // Driver lookup and conversion use repository paths. Only the
        // labels and statistics use the caller's requested prefix.
        let file = File { path: opts.display_path(file.path), from: file.from.map(|p| opts.display_path(p)), ..file };
        if notification {
            if patch && !opts.quiet {
                let start = self.patch.len();
                self.patch(&file, opts, Stat::Text { added: 0, deleted: 0 })?;
                if opts.colour.enabled() {
                    self.scratch.clear();
                    self.scratch.extend_from_slice(&self.patch[start..]);
                    self.patch.truncate(start);
                    super::colour::patch(&opts.colour, &self.scratch, &mut self.patch);
                }
            }
            // A synthetic conflict notification selects the heading, not a changed pair.
            self.selected = true;
            return Ok(false);
        }
        if p.status == b'U' && !opts.quiet {
            if opts.stats() && self.pass != Pass::Records {
                self.stats.record(opts, None, &file, false)?;
            }
            if patch {
                if opts.record_prefix {
                    self.continuations.push(self.patch.len());
                }
                self.patch.extend_from_slice(b"* Unmerged path ");
                self.patch.extend_from_slice(file.path);
                self.patch.push(b'\n');
            }
            if names {
                file.names(opts, &mut self.raw)?;
            }
            return Ok(true);
        }
        self.hunks.clear();
        let unchanged_blob = super::batch::unchanged_blob_body(opts, p);
        let rewrite = p.status == b'M' && p.score != 0;
        let large = raw.0.len().max(raw.1.len()) > opts.big_file_threshold;
        // --binary needs the whole payload. A preceding stat pass can already
        // have classified the file from its size alone.
        let size_only = large && (opts.binary_level.is_none() || opts.stat || opts.shortstat || opts.numstat);
        let binary = !unified.force_text && driver_binary.unwrap_or(size_only);
        // Git matches the line with its newline under REG_NEWLINE: nothing but the
        // empty match is found after it, so `^$` takes any whole line.
        let ignore = |line: &[u8]| {
            let body = line.strip_suffix(b"\n");
            let matches =
                |re: &regex::bytes::Regex| re.is_match(body.unwrap_or(line)) || body.is_some() && re.is_match(b"");
            opts.ignored.iter().any(matches)
        };
        let lines = self.lines.get(&p.path.start).cloned().unwrap_or_default();
        let unified = fori_diff::text::Unified { lines: &lines, ..unified };
        let stat = if binary
            || unchanged_blob && driver_binary.is_none() && fori_diff::text::is_binary(file.old)
            || rewrite
                && !unified.force_text
                && (fori_diff::text::is_binary(file.old) || fori_diff::text::is_binary(file.new))
        {
            Stat::Binary { old: file.old.len(), new: file.new.len() }
        } else if rewrite {
            super::rewrite::render(file.old, file.new, patch.then_some(&mut self.hunks), opts.irreversible)?
        } else if opts.functions || !opts.ignored.is_empty() {
            self.text.filtered(
                file.old,
                file.new,
                unified,
                patch.then_some(&mut self.hunks),
                opts.functions,
                if opts.ignored.is_empty() { None } else { Some(&ignore) },
            )?
        } else if patch && let Some(words) = &opts.words {
            words.unified(&mut self.text, &file, unified, &mut self.hunks)?
        } else if patch {
            self.text.unified(file.old, file.new, unified, &mut self.hunks)?
        } else if opts.bodies() {
            self.text.stat(file.old, file.new, unified)?
        } else {
            Stat::Text { added: 0, deleted: 0 }
        };
        let unchanged = |counts| {
            counts == (Stat::Text { added: 0, deleted: 0 })
                && p.status == b'M'
                && p.old.mode == p.new.mode
                && p.dirty == *b".."
        };
        let suppressed = unchanged(stat) && (opts.bodies() || !opts.ignored.is_empty());
        self.suppressed |= suppressed;
        let show_record = external.unwrap_or(!suppressed) || !opts.content_filter();
        if opts.check {
            return if show_record { check(self) } else { Ok(false) };
        }
        if show_record && !opts.quiet && names {
            file.names(opts, &mut self.raw)?;
        }
        if self.pass == Pass::Records || external.is_some() && !opts.line_stats() && opts.dirstat.is_none() {
            return Ok(external.unwrap_or(!suppressed));
        }
        let converted = !std::ptr::eq(raw.0, file.old) || !std::ptr::eq(raw.1, file.new);
        // Diffstat replaces the record probe's change bit. Only a visible patch can add it back.
        let raw_stats = converted && (suppressed || !patch) && opts.line_stats() && !opts.quiet;
        if suppressed && !raw_stats {
            // File and change dirstats measure raw pairs, not the displayed hunks.
            if !opts.quiet
                && let Some(settings) = opts.dirstat.filter(|mode| !mode.by_line())
            {
                self.directories.record(settings, file.path, stat, raw.0, raw.1, opts.filesystem);
            }
            return Ok(external.unwrap_or(false));
        }
        if !opts.quiet {
            if opts.stats() {
                // A dirty worktree changes the synthetic patch line, not the
                // recorded gitlink. Diffstat counts only commit movement.
                let counts = if p.old.id == p.new.id && p.dirty != *b".." {
                    Stat::Text { added: 0, deleted: 0 }
                } else if unified.force_text
                    && driver_binary.unwrap_or_else(|| {
                        large || fori_diff::text::is_binary(raw.0) || fori_diff::text::is_binary(raw.1)
                    })
                {
                    // Diffstat counts the original blobs, even with --text or textconv.
                    Stat::Binary { old: raw.0.len(), new: raw.1.len() }
                } else if converted && !opts.ignored.is_empty() {
                    self.text.filtered(raw.0, raw.1, unified, None, false, Some(&ignore))?
                } else if converted {
                    self.text.stat(raw.0, raw.1, unified)?
                } else {
                    stat
                };
                if !unchanged(counts)
                    && let Some(settings) = opts.dirstat
                {
                    let path = if opts.filesystem && p.new.mode == 0 { b"/dev/null" } else { file.path };
                    self.directories.record(settings, path, counts, raw.0, raw.1, opts.filesystem);
                }
                if (opts.stat || opts.shortstat || opts.numstat) && !unchanged(counts) {
                    self.stats.record(opts, Some(counts), &file, unchanged_blob)?;
                }
                if raw_stats {
                    return Ok(!unchanged(counts));
                }
            }
            if patch {
                let start = self.patch.len();
                let links = links.filter(|_| opts.submodule != super::options::Submodule::Short);
                if p.old.mode != 0 && p.new.mode != 0 && p.old.mode & 0o170000 != p.new.mode & 0o170000 {
                    self.split_type(&file, opts, links)?;
                } else if (p.old.mode == 0o160000 || p.new.mode == 0o160000)
                    && let Some(links) = links
                {
                    links.patch(file.path, p, opts, &mut self.patch)?;
                    // Gitlink headings are plain; the child patch or log colours its own lines.
                    if opts.words.is_none() {
                        return Ok(true);
                    }
                } else {
                    self.patch(&file, opts, stat)?;
                }
                let words = opts.words.as_ref().filter(|_| !rewrite && !matches!(stat, Stat::Binary { .. }));
                if opts.colour.enabled() || words.is_some() {
                    self.scratch.clear();
                    self.scratch.extend_from_slice(self.patch.get(start..).unwrap_or_default());
                    self.patch.truncate(start);
                    if let Some(words) = words {
                        words.render(
                            &mut self.words,
                            &opts.colour,
                            file.path,
                            &self.scratch,
                            opts.record_prefix.then_some(&mut self.continuations),
                            &mut self.patch,
                        )?;
                    } else {
                        let style = opts
                            .whitespace
                            .as_ref()
                            .map(|rules| rules.style(file.path))
                            .transpose()?
                            .unwrap_or_default();
                        super::colour::file(&opts.colour, &self.scratch, &mut self.patch, style, opts.highlight, &file);
                        if opts.moved.active() {
                            self.moves.record(
                                opts.moved,
                                &self.scratch,
                                self.patch.get(start..).unwrap_or_default(),
                                start,
                                style,
                            );
                        }
                    }
                }
            }
        }
        Ok(true)
    }

    // A type change is one raw/stat record, but a deletion and an addition
    // in patch output. Only the gitlink half belongs to the submodule log.
    fn split_type<H: HashKind>(
        &mut self,
        file: &File<'_, H>,
        opts: &Options,
        links: Option<&super::gitlinks::Links<'_>>,
    ) -> Result<()> {
        let empty = fori_diff::Item { mode: 0, id: Id::null() };
        let deleted = Pair { new: empty, status: b'D', ..file.pair.clone() };
        let added = Pair { old: empty, status: b'A', ..file.pair.clone() };
        for part in [
            File { pair: &deleted, path: file.from.unwrap_or(file.path), from: None, new: b"", ..*file },
            File { pair: &added, from: None, old: b"", ..*file },
        ] {
            if (part.pair.old.mode == 0o160000 || part.pair.new.mode == 0o160000)
                && let Some(links) = links
            {
                links.patch(part.path, part.pair, opts, &mut self.patch)?;
            } else {
                self.hunks.clear();
                let stat = self.text.unified(part.old, part.new, opts.unified, &mut self.hunks)?;
                self.patch(&part, opts, stat)?;
            }
        }
        Ok(())
    }

    fn patch<H: HashKind>(&mut self, file: &File<'_, H>, opts: &Options, stat: Stat) -> Result<()> {
        let p = file.pair;
        let out = &mut self.patch;
        let (a, b) = opts.patch_prefixes();
        let (a, b) = if opts.reverse { (b, a) } else { (a, b) };
        label(&mut self.a, &mut self.scratch, a, &opts.submodule_prefix, file.from.unwrap_or(file.path), file.high);
        label(&mut self.b, &mut self.scratch, b, &opts.submodule_prefix, file.path, file.high);
        out.extend_from_slice(b"diff --git ");
        out.extend_from_slice(&self.a);
        out.push(b' ');
        out.extend_from_slice(&self.b);
        out.push(b'\n');
        if p.status == b'U' {
            if let Some(header) = self.conflicts.get(file.path) {
                out.extend_from_slice(header);
            }
            return Ok(());
        }
        if p.old.mode == 0 {
            writeln!(out, "new file mode {:06o}", p.new.mode).map_err(output_error)?;
        } else if p.new.mode == 0 {
            writeln!(out, "deleted file mode {:06o}", p.old.mode).map_err(output_error)?;
        } else if p.old.mode != p.new.mode {
            writeln!(out, "old mode {:06o}\nnew mode {:06o}", p.old.mode, p.new.mode).map_err(output_error)?;
        }
        if p.status == b'M' && p.score != 0 {
            writeln!(out, "dissimilarity index {}%", p.score).map_err(output_error)?;
            // Complete rewrites reverse the hunk labels only with mnemonic prefixes.
            if opts.reverse && !opts.mnemonic && !matches!(stat, Stat::Binary { .. }) {
                std::mem::swap(&mut self.a, &mut self.b);
            }
        }
        if let Some(from) = file.from {
            file.move_header(out, from, file.path)?;
        }
        if let Some(header) = self.conflicts.get(file.from.unwrap_or(file.path)) {
            out.extend_from_slice(header);
        }
        if p.old.id == p.new.id {
            // Stdin and pipe operands have null object IDs even for distinct contents.
            if p.dirty == *b".." && !p.old.id.is_null() && self.hunks.is_empty() {
                return Ok(());
            }
        } else {
            let full = opts.full_index || opts.binary_level.is_some() && matches!(stat, Stat::Binary { .. });
            file.index_line(out, full)?;
        }
        if opts.irreversible && p.new.mode == 0 {
            return Ok(());
        }
        let a = if p.old.mode == 0 { b"/dev/null".as_slice() } else { &self.a };
        let b = if p.new.mode == 0 { b"/dev/null".as_slice() } else { &self.b };
        if matches!(stat, Stat::Binary { .. }) {
            if let Some(level) = opts.binary_level {
                return super::binary::patch(file.old, file.new, level, out);
            }
            out.extend_from_slice(b"Binary files ");
            out.extend_from_slice(a);
            out.extend_from_slice(b" and ");
            out.extend_from_slice(b);
            out.extend_from_slice(b" differ\n");
        } else if !self.hunks.is_empty() {
            for (prefix, path) in [(b"--- ", a), (b"+++ ", b)] {
                out.extend_from_slice(prefix);
                out.extend_from_slice(path);
                if path.contains(&b' ') {
                    out.push(b'\t');
                }
                out.push(b'\n');
            }
            out.extend_from_slice(&self.hunks);
        }
        Ok(())
    }
}
