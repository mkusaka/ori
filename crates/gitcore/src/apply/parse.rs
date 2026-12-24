//! Splits the text of a patch into files and hunks.

use super::header::{linelen, parse_fragment_header, parse_git_diff_header};
use super::{ApplyState, BinaryMethod, Fragment, MAX_APPLY_SIZE, Patch, VERBOSITY_SILENT, WsErrorAction, or_null};
use crate::abspath::prefix_filename;
use crate::base85::decode_85;
use crate::cstdlib::{c_str, strtoumax};
use crate::git_zlib::{GitZstream, Z_FINISH, Z_STREAM_END};
use crate::object::{S_IFLNK, S_IFMT};
use crate::usage::b;
use crate::wildmatch::wildmatch;
use crate::ws::{WS_CR_AT_EOL, WS_INCOMPLETE_LINE, whitespace_error_string, whitespace_rule, ws_check};
use std::borrow::Cow;

fn recount_diff(mut line: &[u8], fragment: &mut Fragment<'_>) {
    if line.is_empty() {
        warning!("recount: ignore empty hunk");
        return;
    }
    let (mut oldlines, mut newlines) = (0, 0);
    loop {
        line = &line[linelen(line)..];
        let unexpected = match line.first() {
            None => break,
            Some(b' ' | b'\n') => {
                newlines += 1;
                oldlines += 1;
                continue;
            }
            Some(b'-') => {
                oldlines += 1;
                continue;
            }
            Some(b'+') => {
                newlines += 1;
                continue;
            }
            Some(b'\\') => continue,
            Some(b'@') => !line.starts_with(b"@@ "),
            Some(b'd') => !line.starts_with(b"diff "),
            Some(_) => true,
        };
        if unexpected {
            warning!("recount: unexpected line: {}", b(&line[..linelen(line)]));
            return;
        }
        break;
    }
    fragment.oldlines = oldlines;
    fragment.newlines = newlines;
}

/// Check if the patch has context lines with CRLF or
/// the patch wants to remove lines with CRLF.
fn check_old_for_crlf(patch: &mut Patch<'_>, line: &[u8]) {
    if line.ends_with(b"\r\n") {
        patch.ws_rule |= WS_CR_AT_EOL;
        patch.crlf_in_old = true;
    }
}

/// Just saw a single line in a fragment, `len` bytes long.  If it is a part of
/// this hunk that is a context " ", an added "+", or a removed "-" line, it may
/// be followed by "\\ No newline..." to signal that the last "\n" on
/// this line needs to be dropped.  Depending on locale settings when
/// the patch was produced we don't know what this line would exactly
/// say. The only thing we do know is that it begins with "\ ".
/// Checking for 12 is just for sanity check; "\ No newline..." would
/// be at least that long in any l10n.
///
/// Return 0 if the line we saw is not followed by "\ No newline...",
/// or length of that line.  The caller will use it to skip over the
/// "\ No newline..." line.
fn adjust_incomplete(line: &[u8], len: usize) -> usize {
    let (first, rest) = (line[0], &line[len..]);
    if !matches!(first, b'\n' | b' ' | b'+' | b'-') || !rest.starts_with(b"\\ ") {
        return 0;
    }
    let nextlen = linelen(rest);
    if nextlen < 12 { 0 } else { nextlen }
}

fn metadata_changes(patch: &Patch<'_>) -> bool {
    patch.is_rename
        || patch.is_copy
        || patch.is_new > 0
        || patch.is_delete != 0
        || (patch.old_mode != 0 && patch.new_mode != 0 && patch.old_mode != patch.new_mode)
}

fn inflate_it(data: &[u8], inflated_size: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; inflated_size];
    let io = GitZstream::inflate_init().inflate(data, &mut out, Z_FINISH);
    (io.status == Z_STREAM_END && io.produced == inflated_size).then_some(out)
}

impl ApplyState {
    /// Find file diff header
    ///
    /// Returns -1 if no header was found, -128 in case of error, and otherwise
    /// where the header begins and its size in bytes.
    fn find_header(&mut self, buffer: &[u8], patch: &mut Patch<'_>) -> Result<(usize, usize), i32> {
        patch.is_new = -1;
        patch.is_delete = -1;
        let mut offset = 0;
        while offset < buffer.len() {
            let line = &buffer[offset..];
            let len = linelen(line);
            'next: {
                // Testing this early allows us to take a few shortcuts..
                if len < 6 {
                    break 'next;
                }

                // Make sure we don't find any unconnected patch fragments.
                // That's a sign that we didn't find a header, and that a
                // patch has become corrupted/broken up.
                if line.starts_with(b"@@ -") {
                    if parse_fragment_header(&line[..len]).is_none() {
                        break 'next;
                    }
                    error!(
                        "patch fragment without header at {}:{}: {}",
                        b(&self.patch_input_file),
                        self.linenr,
                        b(&line[..len - 1])
                    );
                    return Err(-128);
                }

                // Git patch? It might not have a real patch, just a rename
                // or mode change, so we handle that specially
                if len > 11 && line.starts_with(b"diff --git ") {
                    let (linenr, file) = (self.linenr, &self.patch_input_file);
                    let hdrsize =
                        parse_git_diff_header(&self.root, Some(file), &mut self.linenr, self.p_value, line, len, patch)
                            .map_err(|_| -128)?;
                    if hdrsize <= len {
                        error!("corrupt patch: empty \"diff --git\" header at {}:{linenr}", b(file));
                        return Err(-128);
                    }
                    return Ok((offset, hdrsize));
                }

                if line.len() < len + 6 {
                    return Err(-1);
                }

                // --- followed by +++ ?
                if !line.starts_with(b"--- ") || !line[len..].starts_with(b"+++ ") {
                    break 'next;
                }

                // We only accept unified patches, so we want it to
                // at least have "@@ -a,b +c,d @@\n", which is 14 chars
                // minimum ("@@ -0,0 +1 @@\n" is the shortest).
                let nextlen = linelen(&line[len..]);
                if line.len() < nextlen + 14 || !line[len + nextlen..].starts_with(b"@@ -") {
                    break 'next;
                }

                // Ok, we'll consider it a patch
                if !self.parse_traditional_patch(line, &line[len..], patch) {
                    return Err(-128);
                }
                self.linenr += 2;
                return Ok((offset, len + nextlen));
            }
            offset += len;
            self.linenr += 1;
        }
        Err(-1)
    }

    /// `line` begins with the `len` bytes of the line, and has another one if
    /// that is incomplete.
    pub(super) fn record_ws_error(&mut self, result: u32, line: &[u8], len: isize, linenr: i32) {
        if result == 0 {
            return;
        }

        self.whitespace_error += 1;
        if self.squelch_whitespace_errors != 0 && self.squelch_whitespace_errors < self.whitespace_error {
            return;
        }

        // line[len] for an incomplete line points at the "\n" at the end
        // of patch input line, so "%.*s" would drop the last letter on line;
        // compensate for it.
        let len = if result & WS_INCOMPLETE_LINE != 0 { len + 1 } else { len };
        if self.apply_verbosity > VERBOSITY_SILENT {
            let line = c_str(&line[..usize::try_from(len).unwrap_or(line.len())]);
            let err = whitespace_error_string(result);
            eprintf!("{}:{linenr}: {err}.\n{}\n", b(&self.patch_input_file), b(line));
        }
    }

    fn check_whitespace(&mut self, line: &[u8], ws_rule: u32) {
        let result = ws_check(&line[1..], ws_rule);
        self.record_ws_error(result, &line[1..], line.len() as isize - 2, self.linenr);
    }

    /// Parse a unified diff. Note that this really needs to parse each
    /// fragment separately, since the only way to know the difference
    /// between a "---" that is part of a patch, and a "---" that starts
    /// the next patch is to look at the line counts..
    fn parse_fragment<'a>(&mut self, line: &'a [u8], patch: &mut Patch<'a>) -> Option<Fragment<'a>> {
        // do not complain a symbolic link being an incomplete line
        if patch.ws_rule & WS_INCOMPLETE_LINE != 0 {
            // We want to figure out if the postimage is a
            // symbolic link when applying the patch normally, or
            // if the preimage is a symbolic link when applying
            // the patch in reverse.  A normal patch only has
            // old_mode without new_mode.  If it changes the
            // filemode, new_mode has value, which is different
            // from old_mode.
            let mode = if self.apply_in_reverse || patch.new_mode == 0 { patch.old_mode } else { patch.new_mode };
            if mode & S_IFMT == S_IFLNK {
                patch.ws_rule &= !WS_INCOMPLETE_LINE;
            }
        }

        let mut fragment = Fragment { linenr: self.linenr, ..Fragment::default() };
        let mut offset = linelen(line);
        let (header, range) = parse_fragment_header(&line[..offset])?;
        fragment.oldpos = range.oldpos;
        fragment.oldlines = range.oldlines;
        fragment.newpos = range.newpos;
        fragment.newlines = range.newlines;
        if patch.recount {
            recount_diff(&line[header..], &mut fragment);
        }
        let (mut oldlines, mut newlines) = (fragment.oldlines, fragment.newlines);

        // Parse the thing..
        self.linenr += 1;
        let (mut added, mut deleted) = (0, 0);
        while offset < line.len() && (oldlines != 0 || newlines != 0) {
            let rest = &line[offset..];
            let len = linelen(rest);
            if rest[len - 1] != b'\n' {
                return None;
            }

            // For an incomplete line, drop the newline at the end. The marker
            // line "\\ No newline..." is skipped afterwards.
            let skip_len = adjust_incomplete(rest, len);
            let text = &rest[..len - usize::from(skip_len != 0)];
            match rest[0] {
                // '\n': newer GNU diff, an empty context line
                first @ (b'\n' | b' ') => {
                    oldlines = oldlines.wrapping_sub(1);
                    newlines = newlines.wrapping_sub(1);
                    if deleted == 0 && added == 0 {
                        fragment.leading += 1;
                    }
                    fragment.trailing += 1;
                    check_old_for_crlf(patch, text);
                    if !self.apply_in_reverse && self.ws_error_action == WsErrorAction::Correct {
                        self.check_whitespace(if first == b'\n' { b" \n" } else { text }, patch.ws_rule);
                    }
                }
                b'-' => {
                    if !self.apply_in_reverse {
                        check_old_for_crlf(patch, text);
                    } else if self.ws_error_action != WsErrorAction::Nowarn {
                        self.check_whitespace(text, patch.ws_rule);
                    }
                    deleted += 1;
                    oldlines = oldlines.wrapping_sub(1);
                    fragment.trailing = 0;
                }
                b'+' => {
                    if self.apply_in_reverse {
                        check_old_for_crlf(patch, text);
                    } else if self.ws_error_action != WsErrorAction::Nowarn {
                        self.check_whitespace(text, patch.ws_rule);
                    }
                    added += 1;
                    newlines = newlines.wrapping_sub(1);
                    fragment.trailing = 0;
                }
                _ => return None,
            }

            // eat the "\\ No newline..." as well, if exists
            if skip_len != 0 {
                self.linenr += 1;
            }
            offset += len + skip_len;
            self.linenr += 1;
        }
        if oldlines != 0 || newlines != 0 || !patch.recount && deleted == 0 && added == 0 {
            return None;
        }

        patch.lines_added += added;
        patch.lines_deleted += deleted;
        fragment.patch = Cow::Borrowed(&line[..offset]);
        Some(fragment)
    }

    /// We have seen "diff --git a/... b/..." header (or a traditional patch
    /// header).  Read hunks that belong to this patch into fragments and hang
    /// them to the given patch structure.
    ///
    /// Returns the number of bytes in the patch.
    fn parse_single_patch<'a>(&mut self, line: &'a [u8], patch: &mut Patch<'a>) -> Option<usize> {
        let mut offset = 0;
        let (mut oldlines, mut newlines, mut context) = (0u64, 0u64, 0u64);
        while line.len() - offset > 4 && line[offset..].starts_with(b"@@ -") {
            let Some(fragment) = self.parse_fragment(&line[offset..], patch) else {
                error!("corrupt patch at {}:{}", b(&self.patch_input_file), self.linenr);
                return None;
            };
            oldlines = oldlines.wrapping_add(fragment.oldlines);
            newlines = newlines.wrapping_add(fragment.newlines);
            context += fragment.leading + fragment.trailing;
            offset += fragment.patch.len();
            patch.fragments.push(fragment);
        }

        // If something was removed (i.e. we have old-lines) it cannot
        // be creation, and if something was added it cannot be
        // deletion.  However, the reverse is not true; --unified=0
        // patches that only add are not necessarily creation even
        // though they do not have any old lines, and ones that only
        // delete are not necessarily deletion.
        //
        // Unfortunately, a real creation/deletion patch do _not_ have
        // any context line by definition, so we cannot safely tell it
        // apart with --unified=0 insanity.  At least if the patch has
        // more than one hunk it is not creation or deletion.
        if patch.is_new < 0 && (oldlines != 0 || patch.fragments.len() > 1) {
            patch.is_new = 0;
        }
        if patch.is_delete < 0 && (newlines != 0 || patch.fragments.len() > 1) {
            patch.is_delete = 0;
        }

        if patch.is_new > 0 && oldlines != 0 {
            error!("new file {} depends on old contents", b(or_null(&patch.new_name)));
            return None;
        }
        if patch.is_delete > 0 && newlines != 0 {
            error!("deleted file {} still has contents", b(or_null(&patch.old_name)));
            return None;
        }
        if patch.is_delete == 0 && newlines == 0 && context != 0 && self.apply_verbosity > VERBOSITY_SILENT {
            eprintf!("{}\n", tr!("** warning: file {} becomes empty but is not deleted", b(or_null(&patch.new_name))));
        }
        Some(offset)
    }

    /// Read a binary hunk from the start of `buffer`, and return a new fragment
    /// with the bytes used, or `None` if there is no such hunk.
    fn parse_binary_hunk<'a>(&mut self, buffer: &[u8]) -> Result<Option<(Fragment<'a>, usize)>, i32> {
        // Expect a line that begins with binary patch method ("literal"
        // or "delta"), followed by the length of data before deflating.
        // a sequence of 'length-byte' followed by base-85 encoded data
        // should follow, terminated by a newline.
        //
        // Each 5-byte sequence of base-85 encodes up to 4 bytes,
        // and we would limit the patch line to 66 characters,
        // so one line can fit up to 13 groups that would decode
        // to 52 bytes max.  The length byte 'A'-'Z' corresponds
        // to 1-26 bytes, and 'a'-'z' corresponds to 27-52 bytes.
        let (method, size) = if let Some(size) = buffer.strip_prefix(b"delta ") {
            (BinaryMethod::DeltaDeflated, size)
        } else if let Some(size) = buffer.strip_prefix(b"literal ") {
            (BinaryMethod::LiteralDeflated, size)
        } else {
            return Ok(None);
        };
        let (origlen, _) = strtoumax(size);
        if origlen >= MAX_APPLY_SIZE as u64 {
            return Err(error!("patch too large"));
        }

        self.linenr += 1;
        let mut used = linelen(buffer);
        let mut data = Vec::new();
        let corrupt = |linenr: i32, line: &[u8]| {
            let line = &line[..line.len().saturating_sub(1)];
            Err(error!("corrupt binary patch at {}:{}: {}", b(&self.patch_input_file), linenr - 1, b(line)))
        };
        loop {
            let rest = &buffer[used..];
            let line = &rest[..linelen(rest)];
            let llen = line.len();
            self.linenr += 1;
            if llen == 1 {
                // consume the blank line
                used += 1;
                break;
            }
            // Minimum line is "A00000\n" which is 7-byte long,
            // and the line length must be multiple of 5 plus 2.
            if llen < 7 || !(llen - 2).is_multiple_of(5) {
                return corrupt(self.linenr, line);
            }
            let max_byte_length = (llen - 2) / 5 * 4;
            let byte_length = match line[0] {
                c @ b'A'..=b'Z' => usize::from(c - b'A') + 1,
                c @ b'a'..=b'z' => usize::from(c - b'a') + 27,
                _ => return corrupt(self.linenr, line),
            };
            // if the input length was not multiple of 4, we would
            // have filler at the end but the filler should never
            // exceed 3 bytes
            if max_byte_length < byte_length || byte_length <= max_byte_length - 4 {
                return corrupt(self.linenr, line);
            }
            let hunk_size = data.len();
            data.resize(hunk_size + byte_length, 0);
            if decode_85(&mut data[hunk_size..], &line[1..]) != 0 {
                return corrupt(self.linenr, line);
            }
            used += llen;
        }

        match inflate_it(&data, origlen as usize) {
            Some(data) => {
                Ok(Some((Fragment { patch: Cow::Owned(data), method: Some(method), ..Fragment::default() }, used)))
            }
            None => corrupt(self.linenr, b""),
        }
    }

    /// Returns the length of the parsed binary patch.
    fn parse_binary<'a>(&mut self, buffer: &[u8], patch: &mut Patch<'a>) -> Result<usize, i32> {
        // We have read "GIT binary patch\n"; what follows is a line
        // that says the patch method (currently, either "literal" or
        // "delta") and the length of data before deflating; a
        // sequence of 'length-byte' followed by base-85 encoded data
        // follows.
        //
        // When a binary patch is reversible, there is another binary
        // hunk in the same format, starting with patch method (either
        // "literal" or "delta") with the length of data, and a sequence
        // of length-byte + base-85 encoded data, terminated with another
        // empty line.  This data, when applied to the postimage, produces
        // the preimage.
        let Some((forward, mut used)) = self.parse_binary_hunk(buffer)? else {
            // there has to be one hunk (forward hunk)
            let linenr = self.linenr - 1;
            return Err(error!("unrecognized binary patch at {}:{linenr}", b(&self.patch_input_file)));
        };
        patch.fragments = vec![forward];

        // Not having reverse hunk is not an error, but having
        // a corrupt reverse hunk is.
        if let Some((reverse, used_1)) = self.parse_binary_hunk(&buffer[used..])? {
            used += used_1;
            patch.fragments.push(reverse);
        }
        patch.is_binary = true;
        Ok(used)
    }

    fn prefix_patch(&self, p: &mut Patch<'_>) {
        if self.prefix.is_none() || p.is_toplevel_relative {
            return;
        }
        for name in [&mut p.new_name, &mut p.old_name].into_iter().flatten() {
            *name = prefix_filename(self.prefix, name);
        }
    }

    pub(super) fn use_patch(&self, p: &Patch<'_>) -> bool {
        let pathname = p.name();

        // Paths outside are not touched regardless of "--include"
        if let Some(prefix) = self.prefix.filter(|prefix| !prefix.is_empty()) {
            if !pathname.starts_with(prefix) || pathname.len() == prefix.len() {
                return false;
            }
        }

        // See if it matches any of exclude/include rule
        if let Some((_, include)) = self.limit_by_name.iter().find(|(pattern, _)| wildmatch(pattern, pathname, 0)) {
            return *include;
        }

        // If we had any include, a path that does not match any rule is
        // not used.  Otherwise, we saw bunch of exclude rules (or none)
        // and such a path is used.
        !self.has_include
    }

    /// Read the patch text in `buffer`; stop
    /// reading after seeing a single patch (i.e. changes to a single file).
    /// Create fragments (i.e. patch hunks) and hang them to the given patch.
    ///
    /// Returns -1 if no header was found or parse_binary() failed,
    /// -128 on another error,
    /// the number of bytes consumed otherwise,
    /// so that the caller can call us again for the next patch.
    pub(super) fn parse_chunk<'a>(&mut self, buffer: &'a [u8], patch: &mut Patch<'a>) -> Result<usize, i32> {
        let (offset, hdrsize) = self.find_header(buffer, patch)?;

        self.prefix_patch(patch);

        patch.ws_rule = if self.use_patch(patch) { whitespace_rule(Some(&self.repo.index()), patch.name()) } else { 0 };

        let hd = offset + hdrsize;
        let mut patchsize = self.parse_single_patch(&buffer[hd..], patch).ok_or(-128)?;
        if patchsize == 0 {
            let line = &buffer[hd..][..linelen(&buffer[hd..])];
            if line == b"GIT binary patch\n" {
                self.linenr += 1;
                let used = self.parse_binary(&buffer[hd + line.len()..], patch).map_err(|_| -1)?;
                patchsize = used + line.len();
            } else if buffer[..hd + line.len()].ends_with(b" differ\n")
                && (line.starts_with(b"Binary files ") || line.starts_with(b"Files "))
            {
                self.linenr += 1;
                patch.is_binary = true;
                patchsize = line.len();
            }

            // Empty patch cannot be applied if it is a text patch
            // without metadata change.  A binary patch appears
            // empty to us here.
            if (self.apply || self.check) && !patch.is_binary && !metadata_changes(patch) {
                error!("patch with only garbage at {}:{}", b(&self.patch_input_file), self.linenr);
                return Err(-128);
            }
        }
        Ok(hd + patchsize)
    }
}

pub(super) fn reverse_patch(p: &mut Patch<'_>) {
    std::mem::swap(&mut p.new_name, &mut p.old_name);
    if p.new_mode != 0 || p.is_delete != 0 {
        std::mem::swap(&mut p.new_mode, &mut p.old_mode);
    }
    std::mem::swap(&mut p.is_new, &mut p.is_delete);
    std::mem::swap(&mut p.lines_added, &mut p.lines_deleted);
    std::mem::swap(&mut p.old_oid_prefix, &mut p.new_oid_prefix);
    for frag in &mut p.fragments {
        std::mem::swap(&mut frag.newpos, &mut frag.oldpos);
        std::mem::swap(&mut frag.newlines, &mut frag.oldlines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_lines() {
        assert_eq!(adjust_incomplete(b"+a\n\\ No newline at end of file\n", 3), 28);
        assert_eq!(adjust_incomplete(b"+a\n\\ No\n", 3), 0);
        assert_eq!(adjust_incomplete(b"@@\n\\ No newline at end of file\n", 3), 0);
    }

    #[test]
    fn recount() {
        let count = |s: &str| {
            let mut f = Fragment { oldlines: 9, newlines: 9, ..Fragment::default() };
            recount_diff(s.as_bytes(), &mut f);
            (f.oldlines, f.newlines)
        };
        assert_eq!(count(" @@\n a\n-b\n+c\n+d\n\n\\ No\n"), (3, 4));
        assert_eq!(count("\n a\n@@ -1 +1 @@\n"), (1, 1));
        assert_eq!(count("\n a\ndiff --git"), (1, 1));
        assert_eq!(count("\n a\n@@@\n"), (9, 9));
        assert_eq!(count(""), (9, 9));
    }
}
