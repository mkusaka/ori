//! Files as arrays of lines, and the search for the place of a hunk in them.

use super::header::linelen;
use super::{ApplyState, Fragment, VERBOSITY_NORMAL, VERBOSITY_SILENT, WsErrorAction, WsIgnore};
use crate::ctype::isspace;
use crate::usage::b;
use crate::ws::{WS_BLANK_AT_EOF, ws_blank_line, ws_fix_copy};

/// A line in a file, `len` bytes long (includes the terminating LF,
/// except for an incomplete line at the end if the file ends with
/// one), and its contents hashes to `hash`.
#[derive(Clone, Copy)]
struct Line {
    len: usize,
    hash: u32,
    common: bool,
    patched: bool,
}

/// This represents a "file", which is an array of "lines".
#[derive(Default)]
pub(super) struct Image {
    pub buf: Vec<u8>,
    lines: Vec<Line>,
}

fn hash_line(line: &[u8]) -> u32 {
    line.iter().filter(|c| !isspace(**c)).fold(0, |h: u32, &c| h.wrapping_mul(3).wrapping_add(c.into()))
}

fn sum_len(lines: &[Line]) -> usize {
    lines.iter().map(|line| line.len).sum()
}

impl Image {
    /// `image_prepare()`: takes the file contents to be patched, and adds a
    /// line-based index if asked to.
    pub fn new(buf: Vec<u8>, prepare_linetable: bool) -> Image {
        let mut image = Image { buf, lines: Vec::new() };
        if prepare_linetable {
            image.lines = image.buf.split_inclusive(|&c| c == b'\n').map(|line| Line::new(line, false)).collect();
        }
        image
    }

    /// Appends to the contents and the index.
    fn push(&mut self, line: &[u8], common: bool) {
        self.buf.extend_from_slice(line);
        self.lines.push(Line::new(line, common));
    }

    fn remove_first_line(&mut self) {
        let line = self.lines.remove(0);
        self.buf.drain(..line.len);
    }

    fn remove_last_line(&mut self) {
        if let Some(line) = self.lines.pop() {
            self.buf.truncate(self.buf.len() - line.len);
        }
    }

    /// Drops the newline at the end.
    fn chop(&mut self) {
        self.buf.pop();
        if let Some(line) = self.lines.last_mut() {
            line.len -= 1;
        }
    }
}

impl Line {
    fn new(line: &[u8], common: bool) -> Line {
        Line { len: line.len(), hash: hash_line(line), common, patched: false }
    }
}

/// Update the preimage, and the common lines in postimage,
/// from `buf`.
fn update_pre_post_images(preimage: &mut Image, postimage: &mut Image, buf: Vec<u8>) {
    // Update the preimage with whitespace fixes.
    let mut fixed = Image::new(buf, true);
    for (line, old) in fixed.lines.iter_mut().zip(&preimage.lines) {
        line.common = old.common;
    }
    *preimage = fixed;

    // Adjust the common context lines in postimage.
    let (mut insert_pos, mut fixed_pos, mut ctx, mut reduced) = (0, 0, 0, 0);
    for line in &mut postimage.lines {
        if !line.common {
            // an added line -- no counterparts in preimage
            insert_pos += line.len;
            continue;
        }

        // and find the corresponding one in the fixed preimage
        while preimage.lines.get(ctx).is_some_and(|line| !line.common) {
            fixed_pos += preimage.lines[ctx].len;
            ctx += 1;
        }

        // preimage is expected to run out, if the caller
        // fixed addition of trailing blank lines.
        let Some(pre) = preimage.lines.get(ctx) else {
            reduced += 1;
            continue;
        };

        // and copy it in, while fixing the line length
        let text = &preimage.buf[fixed_pos..fixed_pos + pre.len];
        postimage.buf.splice(insert_pos..insert_pos + line.len, text.iter().copied());
        insert_pos += pre.len;
        fixed_pos += pre.len;
        line.len = pre.len;
        ctx += 1;
    }

    // Fix the length of the whole thing
    postimage.lines.truncate(postimage.lines.len() - reduced);
}

/// Compare lines, ignoring whitespace difference.
fn fuzzy_matchlines(s1: &[u8], s2: &[u8]) -> bool {
    // ignore line endings
    let chomp = |s: &[u8]| s.iter().rposition(|c| !matches!(c, b'\r' | b'\n')).map_or(0, |i| i + 1);
    let (mut s1, mut s2) = (&s1[..chomp(s1)], &s2[..chomp(s2)]);
    let skip = |s: &[u8]| s.iter().take_while(|c| isspace(**c)).count();

    while let (Some(&c1), Some(&c2)) = (s1.first(), s2.first()) {
        if isspace(c1) {
            // Skip whitespace. We check on both buffers
            // because we don't want "a b" to match "ab".
            if !isspace(c2) {
                return false;
            }
            s1 = &s1[skip(s1)..];
            s2 = &s2[skip(s2)..];
        } else if c1 != c2 {
            return false;
        } else {
            s1 = &s1[1..];
            s2 = &s2[1..];
        }
    }

    // If we reached the end on one side only, lines don't match.
    s1.is_empty() && s2.is_empty()
}

fn line_by_line_fuzzy_match(
    img: &Image,
    preimage: &mut Image,
    postimage: &mut Image,
    current: usize,
    current_lno: usize,
    preimage_limit: usize,
) -> bool {
    let (mut imgoff, mut preoff) = (current, 0);
    for (pre, line) in preimage.lines[..preimage_limit].iter().zip(&img.lines[current_lno..]) {
        if !fuzzy_matchlines(&img.buf[imgoff..imgoff + line.len], &preimage.buf[preoff..preoff + pre.len]) {
            return false;
        }
        imgoff += line.len;
        preoff += pre.len;
    }

    // Ok, the preimage matches with whitespace fuzz.
    //
    // imgoff now holds the true end of the target that
    // matches the preimage before the end of the file.
    //
    // Make sure that all characters in the preimage that fall
    // beyond the end of the file
    // are whitespace characters. (This can only happen if
    // we are removing blank lines at the end of the file.)
    let extra = &preimage.buf[preoff..preoff + sum_len(&preimage.lines[preimage_limit..])];
    if !extra.iter().all(|&c| isspace(c)) {
        return false;
    }

    // Update the preimage and the common postimage context
    // lines to use the same whitespace as the target.
    // If whitespace is missing in the target (i.e.
    // if the preimage extends beyond the end of the file),
    // use the whitespace from the preimage.
    let fixed = [&img.buf[current..imgoff], extra].concat();
    update_pre_post_images(preimage, postimage, fixed);
    true
}

impl ApplyState {
    #[allow(clippy::too_many_arguments)]
    fn match_fragment(
        &self,
        img: &Image,
        preimage: &mut Image,
        postimage: &mut Image,
        current: usize,
        current_lno: usize,
        ws_rule: u32,
        match_beginning: bool,
        match_end: bool,
    ) -> bool {
        let preimage_limit = if preimage.lines.len() + current_lno <= img.lines.len() {
            // The hunk falls within the boundaries of img.
            if match_end && preimage.lines.len() + current_lno != img.lines.len() {
                return false;
            }
            preimage.lines.len()
        } else if self.ws_error_action == WsErrorAction::Correct && ws_rule & WS_BLANK_AT_EOF != 0 {
            // This hunk extends beyond the end of img, and we are
            // removing blank lines at the end of the file.  This
            // many lines from the beginning of the preimage must
            // match with img, and the remainder of the preimage
            // must be blank.
            img.lines.len() - current_lno
        } else {
            // The hunk extends beyond the end of the img and
            // we are not removing blanks at the end, so we
            // should reject the hunk at this position.
            return false;
        };

        if match_beginning && current_lno != 0 {
            return false;
        }

        // Quick hash check
        let mut pairs = preimage.lines[..preimage_limit].iter().zip(&img.lines[current_lno..]);
        if pairs.any(|(pre, line)| line.patched || pre.hash != line.hash) {
            return false;
        }

        if preimage_limit == preimage.lines.len() {
            // Do we have an exact match?  If we were told to match
            // at the end, size must be exactly at current+fragsize,
            // otherwise current+fragsize must be still within the preimage,
            // and either case, the old piece should match the preimage
            // exactly.
            let rest = &img.buf[current..];
            if rest.starts_with(&preimage.buf) && (!match_end || rest.len() == preimage.buf.len()) {
                return true;
            }
        } else {
            // The preimage extends beyond the end of img, so
            // there cannot be an exact match.
            //
            // There must be one non-blank context line that match
            // a line before the end of img.
            let within = &preimage.buf[..sum_len(&preimage.lines[..preimage_limit])];
            if within.iter().all(|&c| isspace(c)) {
                return false;
            }
        }

        // No exact match. If we are ignoring whitespace, run a line-by-line
        // fuzzy matching. We collect all the line length information because
        // we need it to adjust whitespace if we match.
        if self.ws_ignore_action == WsIgnore::Change {
            return line_by_line_fuzzy_match(img, preimage, postimage, current, current_lno, preimage_limit);
        }

        if self.ws_error_action != WsErrorAction::Correct {
            return false;
        }

        // The hunk does not apply byte-by-byte, but the hash says
        // it might with whitespace fuzz. We weren't asked to
        // ignore whitespace, we were asked to correct whitespace
        // errors, so let's try matching after whitespace correction.
        //
        // The preimage may extend beyond the end of the file,
        // but in this loop we will only handle the part of the
        // preimage that falls within the file.
        let mut fixed = Vec::with_capacity(preimage.buf.len() + 1);
        let (mut orig, mut target) = (&preimage.buf[..], &img.buf[current..]);
        for (pre, line) in preimage.lines[..preimage_limit].iter().zip(&img.lines[current_lno..]) {
            // Try fixing the line in the preimage
            let fixstart = fixed.len();
            ws_fix_copy(&mut fixed, &orig[..pre.len], ws_rule, None);

            // Try fixing the line in the target
            let mut tgtfix = Vec::with_capacity(line.len);
            ws_fix_copy(&mut tgtfix, &target[..line.len], ws_rule, None);

            // If they match, either the preimage was based on
            // a version before our tree fixed whitespace breakage,
            // or we are lacking a whitespace-fix patch the tree
            // the preimage was based on already had (i.e. target
            // has whitespace breakage, the preimage doesn't).
            // In either case, we are fixing the whitespace breakages
            // so we might as well take the fix together with their
            // real change.
            if tgtfix != fixed[fixstart..] {
                return false;
            }
            orig = &orig[pre.len..];
            target = &target[line.len..];
        }

        // Now handle the lines in the preimage that falls beyond the
        // end of the file (if any). They will only match if they are
        // empty or only contain whitespace (if WS_BLANK_AT_EOL is
        // false).
        for pre in &preimage.lines[preimage_limit..] {
            let fixstart = fixed.len(); // start of the fixed preimage
            ws_fix_copy(&mut fixed, &orig[..pre.len], ws_rule, None);
            if !fixed[fixstart..].iter().all(|&c| isspace(c)) {
                return false;
            }
            orig = &orig[pre.len..];
        }

        // Yes, the preimage is based on an older version that still
        // has whitespace breakages unfixed, and fixing them makes the
        // hunk match.  Update the context lines in the postimage.
        update_pre_post_images(preimage, postimage, fixed);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn find_pos(
        &self,
        img: &Image,
        preimage: &mut Image,
        postimage: &mut Image,
        line: i32,
        ws_rule: u32,
        mut match_beginning: bool,
        match_end: bool,
    ) -> Option<usize> {
        let nr = img.lines.len();
        // When running with --allow-overlap, it is possible that a hunk is
        // seen that pretends to start at the beginning (but no longer does),
        // and that *still* needs to match the end. So trust `match_end` more
        // than `match_beginning`.
        if self.allow_overlap && match_beginning && match_end && nr != preimage.lines.len() {
            match_beginning = false;
        }

        // If match_beginning or match_end is specified, there is no
        // point starting from a wrong line that will never match and
        // wander around and wait for a match at the specified end.
        let line = if match_beginning {
            Some(0)
        } else if match_end {
            nr.checked_sub(preimage.lines.len())
        } else {
            usize::try_from(line).ok()
        };
        // This also takes care of a negative line number that can
        // result when match_end and preimage is larger than the target.
        let line = line.unwrap_or(nr).min(nr);

        // There's probably some smart way to do this, but I'll leave
        // that to the smart and beautiful people. I'm simple and stupid.
        let mut current = sum_len(&img.lines[..line]);
        let (mut backwards, mut forwards) = (current, current);
        let (mut backwards_lno, mut forwards_lno, mut current_lno) = (line, line, line);
        let mut go_back = false;
        loop {
            if self.match_fragment(img, preimage, postimage, current, current_lno, ws_rule, match_beginning, match_end)
            {
                return Some(current_lno);
            }
            if backwards_lno == 0 && forwards_lno == nr {
                return None;
            }
            // Take turns, as long as there are lines on both sides.
            let backward = if go_back { backwards_lno != 0 } else { forwards_lno == nr };
            go_back = !backward;
            if backward {
                backwards_lno -= 1;
                backwards -= img.lines[backwards_lno].len;
                (current, current_lno) = (backwards, backwards_lno);
            } else {
                forwards += img.lines[forwards_lno].len;
                forwards_lno += 1;
                (current, current_lno) = (forwards, forwards_lno);
            }
        }
    }

    /// The change from `preimage` and `postimage` has been found to
    /// apply at `applied_pos` (counts in line numbers) in `img`.
    /// Update `img` to remove `preimage` and replace it with `postimage`.
    fn update_image(&self, img: &mut Image, applied_pos: usize, preimage: &Image, postimage: &Image) {
        // If we are removing blank lines at the end of img,
        // the preimage may extend beyond the end.
        // If that is the case, we must be careful only to
        // remove the part of the preimage that falls within
        // the boundaries of img.
        let removed = applied_pos..img.lines.len().min(applied_pos + preimage.lines.len());
        let applied_at = sum_len(&img.lines[..applied_pos]);
        let remove_count = sum_len(&img.lines[removed.clone()]);
        img.buf.splice(applied_at..applied_at + remove_count, postimage.buf.iter().copied());
        let patched = !self.allow_overlap;
        img.lines
            .splice(removed, postimage.lines.iter().map(|line| Line { patched: patched || line.patched, ..*line }));
    }

    /// Use the patch-hunk text in `frag` to prepare two images (preimage and
    /// postimage) for the hunk.  Find lines that match "preimage" in `img` and
    /// replace the part of `img` with "postimage" text.
    pub(super) fn apply_one_fragment(
        &mut self,
        img: &mut Image,
        frag: &Fragment<'_>,
        inaccurate_eof: bool,
        ws_rule: u32,
        nth_fragment: i32,
    ) -> bool {
        let mut patch = &frag.patch[..];
        let (mut new_blank_lines_at_end, mut found_new_blank_lines_at_end) = (0, 0);
        let mut hunk_linenr = frag.linenr;
        let (mut preimage, mut postimage) = (Image::default(), Image::default());

        while !patch.is_empty() {
            let len = linelen(patch);
            // How much of the line we should use for
            // the actual patch data. Normally we just remove the
            // first character on the line, but if the line is
            // followed by "\ No newline", then we also remove the
            // last one (which is the newline, of course).
            let incomplete = patch.get(len) == Some(&b'\\');
            let end = if incomplete { len - 1 } else { len };
            let text = patch.get(1..end).unwrap_or_default();
            let first = match patch[0] {
                b'-' if self.apply_in_reverse => b'+',
                b'+' if self.apply_in_reverse => b'-',
                c => c,
            };
            let (mut added_blank_line, mut is_blank_context) = (false, false);

            match first {
                // Newer GNU diff, empty context line
                b'\n' if incomplete => {} // ... followed by '\No newline'; nothing
                b'\n' => {
                    preimage.push(b"\n", true);
                    postimage.push(b"\n", true);
                    is_blank_context = true;
                }
                b' ' => {
                    is_blank_context = !text.is_empty() && ws_rule & WS_BLANK_AT_EOF != 0 && ws_blank_line(text);
                    preimage.push(text, true);
                    postimage.push(text, true);
                }
                b'-' => preimage.push(text, false),
                b'+' if self.no_add => {} // --no-add does not add new lines
                b'+' => {
                    if self.whitespace_error == 0 || self.ws_error_action != WsErrorAction::Correct {
                        postimage.push(text, false);
                    } else {
                        let mut fixed = Vec::with_capacity(text.len());
                        ws_fix_copy(&mut fixed, text, ws_rule, Some(&mut self.applied_after_fixing_ws));
                        postimage.push(&fixed, false);
                    }
                    added_blank_line = ws_rule & WS_BLANK_AT_EOF != 0 && ws_blank_line(text);
                }
                b'@' | b'\\' => {} // Ignore it, we already handled it
                _ => {
                    if self.apply_verbosity > VERBOSITY_NORMAL {
                        error!("invalid start of line: '{}'", b(&[first]));
                    }
                    return false;
                }
            }
            if added_blank_line {
                if new_blank_lines_at_end == 0 {
                    found_new_blank_lines_at_end = hunk_linenr;
                }
                new_blank_lines_at_end += 1;
            } else if !is_blank_context {
                new_blank_lines_at_end = 0;
            }
            patch = &patch[len..];
            hunk_linenr += 1;
        }
        if inaccurate_eof && preimage.buf.ends_with(b"\n") && postimage.buf.ends_with(b"\n") {
            preimage.chop();
            postimage.chop();
        }
        let oldlines = if self.apply_verbosity > VERBOSITY_NORMAL { preimage.buf.clone() } else { Vec::new() };

        let (mut leading, mut trailing) = (frag.leading, frag.trailing);

        // A hunk to change lines at the beginning would begin with
        // @@ -1,L +N,M @@
        // but we need to be careful.  -U0 that inserts before the second
        // line also has this pattern.
        //
        // And a hunk to add to an empty file would begin with
        // @@ -0,0 +N,M @@
        //
        // In other words, a hunk that is (frag->oldpos <= 1) with or
        // without leading context must match at the beginning.
        let mut match_beginning = frag.oldpos == 0 || frag.oldpos == 1 && !self.unidiff_zero;

        // A hunk without trailing lines must match at the end.
        // However, we simply cannot tell if a hunk must match end
        // from the lack of trailing lines if the patch was generated
        // with unidiff without any context.
        let mut match_end = !self.unidiff_zero && trailing == 0;

        let mut pos = if frag.newpos != 0 { (frag.newpos - 1) as i32 } else { 0 };
        let applied_pos = loop {
            let found = self.find_pos(img, &mut preimage, &mut postimage, pos, ws_rule, match_beginning, match_end);
            if found.is_some() {
                break found;
            }

            // Am I at my context limits?
            if leading <= self.p_context.into() && trailing <= self.p_context.into() {
                break None;
            }
            if match_beginning || match_end {
                (match_beginning, match_end) = (false, false);
                continue;
            }

            // Reduce the number of context lines; reduce both
            // leading and trailing if they are equal otherwise
            // just reduce the larger context.
            if leading >= trailing {
                preimage.remove_first_line();
                postimage.remove_first_line();
                pos = pos.wrapping_sub(1);
                leading -= 1;
            }
            if trailing > leading {
                preimage.remove_last_line();
                postimage.remove_last_line();
                trailing -= 1;
            }
        };

        let Some(applied_pos) = applied_pos else {
            if self.apply_verbosity > VERBOSITY_NORMAL {
                error!("while searching for:\n{}", b(&oldlines));
            }
            return false;
        };

        if new_blank_lines_at_end != 0
            && preimage.lines.len() + applied_pos >= img.lines.len()
            && ws_rule & WS_BLANK_AT_EOF != 0
            && self.ws_error_action != WsErrorAction::Nowarn
        {
            self.record_ws_error(WS_BLANK_AT_EOF, b"+", 1, found_new_blank_lines_at_end);
            if self.ws_error_action == WsErrorAction::Correct {
                for _ in 0..new_blank_lines_at_end {
                    postimage.remove_last_line();
                }
            }
            // We would want to prevent write_out_results()
            // from taking place in apply_patch() that follows
            // the callchain led us here, which is:
            // apply_patch->check_patch_list->check_patch->
            // apply_data->apply_fragments->apply_one_fragment
            if self.ws_error_action == WsErrorAction::Die {
                self.apply = false;
            }
        }

        let offset = (applied_pos as i32).wrapping_sub(pos);
        if self.apply_verbosity > VERBOSITY_NORMAL && offset != 0 {
            let offset = if self.apply_in_reverse { -offset } else { offset };
            let line = trn!(
                offset as u64,
                "Hunk #{} succeeded at {} (offset {} line).",
                "Hunk #{} succeeded at {} (offset {} lines).",
                nth_fragment,
                applied_pos + 1,
                offset
            );
            eprintf!("{}\n", line);
        }

        // Warn if it was necessary to reduce the number
        // of context lines.
        if (leading, trailing) != (frag.leading, frag.trailing) && self.apply_verbosity > VERBOSITY_SILENT {
            eprintf!("{}\n", tr!("Context reduced to ({leading}/{trailing}) to apply fragment at {}", applied_pos + 1));
        }
        self.update_image(img, applied_pos, &preimage, &postimage);
        true
    }
}
