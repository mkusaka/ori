//! The headers of patches: "diff --git" with its extended lines, and the names
//! in the "---" and "+++" lines of traditional patches.

use super::{ApplyState, Patch};
use crate::cstdlib::{at, c_str, strtoumax};
use crate::ctype::{isdigit, isspace};
use crate::date::tz_to_minutes;
use crate::dir::count_slashes;
use crate::object::canon_mode;
use crate::quote::unquote_c_style;
use crate::repository::the_repository;
use crate::usage::b;

const TERM_SPACE: u32 = 1;
const TERM_TAB: u32 = 2;

struct GitdiffData<'a> {
    root: &'a [u8],
    patch_input_file: Option<&'a [u8]>,
    linenr: i32,
    p_value: i32,
}

/// The length of the first line of `buffer`, with its newline.
pub(super) fn linelen(buffer: &[u8]) -> usize {
    buffer.iter().position(|&c| c == b'\n').map_or(buffer.len(), |i| i + 1)
}

pub(super) fn is_dev_null(s: &[u8]) -> bool {
    s.strip_prefix(b"/dev/null").is_some_and(|rest| isspace(at(rest, 0)))
}

fn name_terminate(c: u8, terminate: u32) -> bool {
    match c {
        b' ' => terminate & TERM_SPACE != 0,
        b'\t' => terminate & TERM_TAB != 0,
        _ => true,
    }
}

/// Removes double slashes to make `--index` work with such filenames.
fn squash_slash(mut name: Vec<u8>) -> Vec<u8> {
    name.truncate(c_str(&name).len());
    name.dedup_by(|a, b| *a == b'/' && *b == b'/');
    name
}

fn find_name_gnu(root: &[u8], line: &[u8], p_value: i32) -> Option<Vec<u8>> {
    // Proposed "new-style" GNU patch/diff format; see
    // https://lore.kernel.org/git/7vll0wvb2a.fsf@assigned-by-dhcp.cox.net/
    let (name, _) = unquote_c_style(line)?;
    let mut rest = c_str(&name);
    for _ in 0..p_value {
        rest = &rest[rest.iter().position(|&c| c == b'/')? + 1..];
    }
    Some(squash_slash([root, rest].concat()))
}

/// The length of the end of `line` if it looks like `pattern`, in which `d`
/// stands for a digit and `+` for a sign; otherwise 0.
fn suffix_len(line: &[u8], pattern: &[u8]) -> usize {
    let Some(start) = line.len().checked_sub(pattern.len()) else { return 0 };
    let matches = line[start..].iter().zip(pattern).all(|(&c, &p)| match p {
        b'd' => isdigit(c),
        b'+' => c == b'+' || c == b'-',
        _ => c == p,
    });
    if matches { pattern.len() } else { 0 }
}

fn date_len(line: &[u8]) -> usize {
    match suffix_len(line, b"dd-dd-dd") {
        0 => 0,                                              // Not a date.
        n => n + suffix_len(&line[..line.len() - n], b"dd"), // 4-digit year
    }
}

fn short_time_len(line: &[u8]) -> usize {
    suffix_len(line, b" dd:dd:dd")
}

/// Expected format: 19:41:17.620000023
fn fractional_time_len(line: &[u8]) -> usize {
    // Fractional seconds.
    let digits = line.iter().rev().take_while(|c| isdigit(**c)).count();
    let Some(dot) = line.len().checked_sub(digits + 1) else { return 0 };
    if digits == 0 || line[dot] != b'.' {
        return 0;
    }
    // Hours, minutes, and whole seconds.
    match short_time_len(&line[..dot]) {
        0 => 0,
        n => n + digits + 1,
    }
}

/// Posix: 2010-07-05 19:41:17
/// GNU: 2010-07-05 19:41:17.620000023 -0500
fn diff_timestamp_len(line: &[u8]) -> usize {
    if !line.last().is_some_and(|&c| isdigit(c)) {
        return 0;
    }
    let mut rest = line;
    let mut chop = |lens: &[fn(&[u8]) -> usize]| {
        let n = lens.iter().map(|len| len(rest)).find(|&n| n != 0).unwrap_or(0);
        rest = &rest[..rest.len() - n];
        n
    };
    chop(&[|l| suffix_len(l, b" +dddd"), |l| suffix_len(l, b" +dd:dd")]);
    chop(&[short_time_len, fractional_time_len]);
    if chop(&[date_len]) == 0 {
        return 0; // No date.  Too bad.
    }
    match rest.last() {
        Some(b'\t') => line.len() - rest.len() + 1, // Success!
        // Whitespace damage.
        Some(b' ') => line.len() - rest.len() + rest.iter().rev().take_while(|c| **c == b' ').count(),
        _ => 0, // No space before date.
    }
}

fn find_name_common(
    root: &[u8],
    line: &[u8],
    def: Option<&[u8]>,
    mut p_value: i32,
    end: Option<usize>,
    terminate: u32,
) -> Option<Vec<u8>> {
    let mut start = (p_value == 0).then_some(0);
    let mut pos = 0;
    while end != Some(pos) {
        let Some(&c) = line.get(pos) else { break };
        if end.is_none() && isspace(c) && name_terminate(c, terminate) {
            break;
        }
        pos += 1;
        if c == b'/' {
            p_value -= 1;
            if p_value == 0 {
                start = Some(pos);
            }
        }
    }
    let name = start.map_or(&b""[..], |start| &line[start..pos]);

    // Generally we prefer the shorter name, especially
    // if the other one is just a variation of that with
    // something else tacked on to the end (ie "file.orig"
    // or "file~").
    match def {
        def if name.is_empty() => def.map(|def| squash_slash(def.to_vec())),
        Some(def) if def.len() < name.len() && name.starts_with(def) => Some(squash_slash(def.to_vec())),
        _ => Some(squash_slash([root, name].concat())),
    }
}

fn find_name(root: &[u8], line: &[u8], p_value: i32, terminate: u32) -> Option<Vec<u8>> {
    let quoted = if at(line, 0) == b'"' { find_name_gnu(root, line, p_value) } else { None };
    quoted.or_else(|| find_name_common(root, line, None, p_value, None, terminate))
}

fn find_name_traditional(root: &[u8], line: &[u8], def: Option<&[u8]>, p_value: i32) -> Option<Vec<u8>> {
    if at(line, 0) == b'"' {
        if let name @ Some(_) = find_name_gnu(root, line, p_value) {
            return name;
        }
    }
    let len = line.iter().position(|&c| c == b'\n' || c == 0).unwrap_or(line.len());
    match diff_timestamp_len(&line[..len]) {
        0 => find_name_common(root, line, def, p_value, None, TERM_TAB),
        date_len => find_name_common(root, line, def, p_value, Some(len - date_len), 0),
    }
}

/// Does the ---/+++ line have the POSIX timestamp after the last HT?
/// GNU diff puts epoch there to signal a creation/deletion event.  Is
/// this such a timestamp?
fn has_epoch_timestamp(nameline: &[u8]) -> bool {
    // YYYY-MM-DD hh:mm:ss must be from either 1969-12-31
    // (west of GMT) or 1970-01-01 (east of GMT)
    let line = &nameline[..linelen(nameline)];
    let Some(tab) = line.iter().rposition(|&c| c == b'\t') else { return false };
    let timestamp = &line[tab + 1..];
    let (epoch_hour, time) = if let Some(time) = timestamp.strip_prefix(b"1969-12-31 ") {
        (24, time)
    } else if let Some(time) = timestamp.strip_prefix(b"1970-01-01 ") {
        (0, time)
    } else {
        return false;
    };

    // We are only interested in epoch timestamp; any non-zero
    // fraction cannot be one. For the same reason, the seconds part must
    // be "00":
    // "^[0-2][0-9]:([0-5][0-9]):00(\.0+)? ([-+][0-2][0-9]:?[0-5][0-9])\n"
    let two = |s: &[u8], max: u8| {
        ((b'0'..=max).contains(&at(s, 0)) && isdigit(at(s, 1))).then(|| i32::from((s[0] - b'0') * 10 + s[1] - b'0'))
    };
    let parse = || {
        let hour = two(time, b'2')?;
        let time = time[2..].strip_prefix(b":")?;
        let minute = two(time, b'5')?;
        let mut time = time[2..].strip_prefix(b":00")?;
        if let Some(fraction) = time.strip_prefix(b".0") {
            time = &fraction[fraction.iter().take_while(|c| **c == b'0').count()..];
        }
        let zone = time.strip_prefix(b" ")?;
        let sign = match at(zone, 0) {
            b'-' => -1,
            b'+' => 1,
            _ => return None,
        };
        let zone = &zone[1..];
        let hours = two(zone, b'2')?;
        let zone = &zone[2..];
        let zone = zone.strip_prefix(b":").unwrap_or(zone);
        let minutes = two(zone, b'5')?;
        (at(zone, 2) == b'\n').then_some(hour * 60 + minute - sign * tz_to_minutes(hours * 100 + minutes))
    };
    parse() == Some(epoch_hour * 60)
}

impl ApplyState {
    /// Given the string after "--- " or "+++ ", guess the appropriate
    /// p_value for the given patch.
    fn guess_p_value(&self, nameline: &[u8]) -> Option<i32> {
        if is_dev_null(nameline) {
            return None;
        }
        let name = find_name_traditional(&self.root, nameline, None, 0)?;
        let Some(slash) = name.iter().position(|&c| c == b'/') else { return Some(0) };
        // Does it begin with "a/$our-prefix" and such?  Then this is
        // very likely to apply to our directory.
        let prefix = self.prefix?;
        if name.starts_with(prefix) {
            Some(count_slashes(prefix) as i32)
        } else if name[slash + 1..].starts_with(prefix) {
            Some(count_slashes(prefix) as i32 + 1)
        } else {
            None
        }
    }

    /// Get the name etc info from the ---/+++ lines of a traditional patch header
    ///
    /// FIXME! The end-of-filename heuristics are kind of screwy. For existing
    /// files, we can happily check the index for a match, but for creating a
    /// new file we should try to match whatever "patch" does. I have no idea.
    pub(super) fn parse_traditional_patch(&mut self, first: &[u8], second: &[u8], patch: &mut Patch<'_>) -> bool {
        let first = &first[4..]; // skip "--- "
        let second = &second[4..]; // skip "+++ "
        if !self.p_value_known {
            let q = self.guess_p_value(second);
            if let Some(p) = self.guess_p_value(first).or(q).filter(|p| Some(*p) == q) {
                self.p_value = p;
                self.p_value_known = true;
            }
        }
        let find = |line, def| find_name_traditional(&self.root, line, def, self.p_value);
        let name;
        if is_dev_null(first) {
            (patch.is_new, patch.is_delete) = (1, 0);
            name = find(second, None);
            patch.new_name.clone_from(&name);
        } else if is_dev_null(second) {
            (patch.is_new, patch.is_delete) = (0, 1);
            name = find(first, None);
            patch.old_name.clone_from(&name);
        } else {
            let first_name = find(first, None);
            name = find(second, first_name.as_deref());
            if has_epoch_timestamp(first) {
                (patch.is_new, patch.is_delete) = (1, 0);
                patch.new_name.clone_from(&name);
            } else if has_epoch_timestamp(second) {
                (patch.is_new, patch.is_delete) = (0, 1);
                patch.old_name.clone_from(&name);
            } else {
                patch.old_name.clone_from(&name);
                patch.new_name.clone_from(&name);
            }
        }
        if name.is_none() {
            error!("unable to find filename in patch at {}:{}", b(&self.patch_input_file), self.linenr);
        }
        name.is_some()
    }
}

/// We're anal about diff header consistency, to make
/// sure that we don't end up having strange ambiguous
/// patches floating around.
///
/// As a result, gitdiff_{old|new}name() will check
/// their names against any previous information, just
/// to make sure..
enum Side {
    Old,
    New,
}

fn gitdiff_verify_name(
    state: &GitdiffData<'_>,
    line: &[u8],
    isnull: bool,
    name: &mut Option<Vec<u8>>,
    side: Side,
) -> i32 {
    let find = || find_name(state.root, line, state.p_value, TERM_TAB);
    let (file, linenr) = (state.patch_input_file, state.linenr);
    match name {
        None if !isnull => *name = find(),
        Some(name) if isnull => {
            return match file {
                Some(file) => {
                    error!("git apply: bad git-diff - expected /dev/null, got {} at {}:{linenr}", b(name), b(file))
                }
                None => error!("git apply: bad git-diff - expected /dev/null, got {} on line {linenr}", b(name)),
            };
        }
        Some(_) if find() != *name => {
            return match (side, file) {
                (Side::New, Some(file)) => {
                    error!("git apply: bad git-diff - inconsistent new filename at {}:{linenr}", b(file))
                }
                (Side::Old, Some(file)) => {
                    error!("git apply: bad git-diff - inconsistent old filename at {}:{linenr}", b(file))
                }
                (Side::New, None) => error!("git apply: bad git-diff - inconsistent new filename on line {linenr}"),
                (Side::Old, None) => error!("git apply: bad git-diff - inconsistent old filename on line {linenr}"),
            };
        }
        None if !is_dev_null(line) => {
            return match file {
                Some(file) => error!("git apply: bad git-diff - expected /dev/null at {}:{linenr}", b(file)),
                None => error!("git apply: bad git-diff - expected /dev/null on line {linenr}"),
            };
        }
        _ => {}
    }
    0
}

fn gitdiff_oldname(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    gitdiff_verify_name(state, line, patch.is_new != 0, &mut patch.old_name, Side::Old)
}

fn gitdiff_newname(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    gitdiff_verify_name(state, line, patch.is_delete != 0, &mut patch.new_name, Side::New)
}

/// `strtoul(s, &end, 8)`
fn strtoul_octal(s: &[u8]) -> (u64, usize) {
    let mut pos = s.iter().take_while(|c| matches!(**c, b' ' | b'\t'..=b'\r')).count();
    let negative = at(s, pos) == b'-';
    pos += usize::from(negative || at(s, pos) == b'+');
    let digits = s[pos..].iter().take_while(|c| (b'0'..=b'7').contains(*c));
    let (value, len) =
        digits.fold((0u64, 0), |(v, n), c| (v.saturating_mul(8).saturating_add(u64::from(c - b'0')), n + 1));
    if len == 0 {
        return (0, 0);
    }
    (if negative { value.wrapping_neg() } else { value }, pos + len)
}

fn parse_mode_line(state: &GitdiffData<'_>, line: &[u8], mode: &mut u32) -> i32 {
    let (value, end) = strtoul_octal(line);
    *mode = value as u32;
    if end == 0 || !isspace(at(line, end)) {
        return match state.patch_input_file {
            Some(file) => error!("invalid mode at {}:{}: {}", b(file), state.linenr, b(line)),
            None => error!("invalid mode on line {}: {}", state.linenr, b(line)),
        };
    }
    *mode = canon_mode(*mode);
    0
}

fn gitdiff_oldmode(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    parse_mode_line(state, line, &mut patch.old_mode)
}

fn gitdiff_newmode(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    parse_mode_line(state, line, &mut patch.new_mode)
}

fn gitdiff_delete(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_delete = 1;
    patch.old_name.clone_from(&patch.def_name);
    gitdiff_oldmode(state, line, patch)
}

fn gitdiff_newfile(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_new = 1;
    patch.new_name.clone_from(&patch.def_name);
    gitdiff_newmode(state, line, patch)
}

/// The names of copies and renames have no "a/" or "b/".
fn find_name_without_prefix(state: &GitdiffData<'_>, line: &[u8]) -> Option<Vec<u8>> {
    find_name(state.root, line, (state.p_value - 1).max(0), 0)
}

fn gitdiff_copysrc(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_copy = true;
    patch.old_name = find_name_without_prefix(state, line);
    0
}

fn gitdiff_copydst(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_copy = true;
    patch.new_name = find_name_without_prefix(state, line);
    0
}

fn gitdiff_renamesrc(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_rename = true;
    patch.old_name = find_name_without_prefix(state, line);
    0
}

fn gitdiff_renamedst(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    patch.is_rename = true;
    patch.new_name = find_name_without_prefix(state, line);
    0
}

fn gitdiff_similarity(_: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    let (val, _) = strtoumax(line);
    if val <= 100 {
        patch.score = val as i32;
    }
    0
}

/// index line is N hexadecimal, "..", N hexadecimal,
/// and optional space with octal mode.
fn gitdiff_index(state: &GitdiffData<'_>, line: &[u8], patch: &mut Patch<'_>) -> i32 {
    let hexsz = the_repository().hash_algo().hexsz();
    let Some(dot) = line.iter().position(|&c| c == b'.') else { return 0 };
    if at(line, dot + 1) != b'.' || hexsz < dot {
        return 0;
    }
    patch.old_oid_prefix = c_str(&line[..dot]).to_vec();

    let line = &line[dot + 2..];
    let len = line.iter().position(|&c| c == b' ' || c == b'\n').unwrap_or(line.len());
    if hexsz < len {
        return 0;
    }
    patch.new_oid_prefix = c_str(&line[..len]).to_vec();
    if at(line, len) == b' ' { gitdiff_oldmode(state, &line[len + 1..], patch) } else { 0 }
}

/// This is normal for a diff that doesn't change anything: we'll fall through
/// into the next diff. Tell the parser to break out.
fn gitdiff_stop(_: &GitdiffData<'_>, _: &[u8], _: &mut Patch<'_>) -> i32 {
    1
}

type HeaderFn = fn(&GitdiffData<'_>, &[u8], &mut Patch<'_>) -> i32;

const OPTABLE: &[(&[u8], HeaderFn)] = &[
    (b"@@ -", gitdiff_stop),
    (b"--- ", gitdiff_oldname),
    (b"+++ ", gitdiff_newname),
    (b"old mode ", gitdiff_oldmode),
    (b"new mode ", gitdiff_newmode),
    (b"deleted file mode ", gitdiff_delete),
    (b"new file mode ", gitdiff_newfile),
    (b"copy from ", gitdiff_copysrc),
    (b"copy to ", gitdiff_copydst),
    (b"rename old ", gitdiff_renamesrc),
    (b"rename new ", gitdiff_renamedst),
    (b"rename from ", gitdiff_renamesrc),
    (b"rename to ", gitdiff_renamedst),
    (b"similarity index ", gitdiff_similarity),
    (b"dissimilarity index ", gitdiff_similarity),
    (b"index ", gitdiff_index),
    (b"", gitdiff_stop),
];

/// Skip p_value leading components from "line"; as we do not accept
/// absolute paths, return `None` in that case.
fn skip_tree_prefix(p_value: i32, line: &[u8]) -> Option<usize> {
    if p_value == 0 {
        return (at(line, 0) != b'/').then_some(0);
    }
    let slash = line.iter().enumerate().filter(|(_, c)| **c == b'/').nth(p_value as usize - 1)?.0;
    (slash != 0).then_some(slash + 1)
}

/// This is to extract the same name that appears on "diff --git"
/// line.  We do not find and return anything if it is a rename
/// patch, and it is OK because we will find the name elsewhere.
/// We need to reliably find name only when it is mode-change only,
/// creation or deletion of an empty file.  In any of these cases,
/// both sides are the same name under a/ and b/ respectively.
///
/// `line` has `llen` bytes; the buffer continues after them.
fn git_header_name(p_value: i32, line: &[u8], llen: usize) -> Option<Vec<u8>> {
    let skip = b"diff --git ".len();
    let line = &line[skip..];
    let llen = llen - skip;

    if at(line, 0) == b'"' {
        let (first, rest) = unquote_c_style(line)?;
        // strip the a/b prefix including trailing slash
        let first = &first[skip_tree_prefix(p_value, &first)?..];

        // find the second name.
        let mut second = line.len() - rest.len();
        while second < llen && isspace(line[second]) {
            second += 1;
        }
        if llen <= second {
            return None;
        }
        if line[second] == b'"' {
            let (sp, _) = unquote_c_style(&line[second..])?;
            let cp = &sp[skip_tree_prefix(p_value, &sp)?..];
            // They must match, otherwise ignore
            return (c_str(cp) == c_str(first)).then(|| c_str(first).to_vec());
        }

        // unquoted second
        let second = &line[second..llen];
        return (&second[skip_tree_prefix(p_value, second)?..] == first).then(|| c_str(first).to_vec());
    }

    // unquoted first name
    let start = skip_tree_prefix(p_value, &line[..llen])?;
    let name = &line[start..];
    let llen = llen - start;

    // since the first name is unquoted, a dq if exists must be
    // the beginning of the second name.
    if let Some(second) = name[..llen].iter().position(|&c| c == b'"') {
        let (sp, _) = unquote_c_style(&name[second..])?;
        let np = &sp[skip_tree_prefix(p_value, &sp)?..];
        let len = c_str(np).len();
        let same = name.starts_with(&np[..len]) && (len == np.len() || name[len] == 0);
        let good = np.len() < second && same && isspace(name[np.len()]);
        return good.then(|| c_str(np).to_vec());
    }

    // Accept a name only if it shows up twice, exactly the same
    // form.
    let line_len = name.iter().position(|&c| c == b'\n')?;
    for (len, _) in name[..line_len].iter().enumerate().filter(|(_, c)| matches!(c, b'\t' | b' ')) {
        // Is this the separator between the preimage
        // and the postimage pathname?  Again, we are
        // only interested in the case where there is
        // no rename, as this is only to set def_name
        // and a rename patch has the names elsewhere
        // in an unambiguous form.
        if at(name, len + 1) == 0 {
            return None; // no postimage name
        }
        // If we are at the SP at the end of a directory,
        // skip_tree_prefix() may return NULL as that makes
        // it appears as if we have an absolute path.
        // Keep going to find another SP.
        let Some(second) = skip_tree_prefix(p_value, &name[len + 1..line_len]) else { continue };

        // Does len bytes starting at "name" and "second"
        // (that are separated by one HT or SP we just
        // found) exactly match?
        let second = &name[len + 1 + second..];
        if at(second, len) == b'\n' && second[..len] == name[..len] {
            return Some(c_str(&name[..len]).to_vec());
        }
    }
    None
}

fn check_header_line(linenr: i32, patch: &mut Patch<'_>) -> bool {
    let extensions = i32::from(patch.is_delete == 1)
        + i32::from(patch.is_new == 1)
        + i32::from(patch.is_rename)
        + i32::from(patch.is_copy);
    if extensions > 1 {
        error!("inconsistent header lines {} and {linenr}", patch.extension_linenr);
        return false;
    }
    if extensions != 0 && patch.extension_linenr == 0 {
        patch.extension_linenr = linenr;
    }
    true
}

/// Parse a git diff header, starting at `line`, which has `len` bytes.  Fills
/// the relevant metadata information in `patch`.
///
/// Returns the length of the parsed header, or -1 or -128 on failure.
pub fn parse_git_diff_header(
    root: &[u8],
    patch_input_file: Option<&[u8]>,
    linenr: &mut i32,
    p_value: i32,
    line: &[u8],
    len: usize,
    patch: &mut Patch<'_>,
) -> Result<usize, i32> {
    // A git diff has explicit new/delete information, so we don't guess
    patch.is_new = 0;
    patch.is_delete = 0;

    // Some things may not have the old name in the
    // rest of the headers anywhere (pure mode changes,
    // or removing or adding empty files), so we get
    // the default name from the header.
    patch.def_name = git_header_name(p_value, line, len).map(|name| [root, &name].concat());

    *linenr += 1;
    let mut state = GitdiffData { root, patch_input_file, linenr: *linenr, p_value };
    let mut offset = len;
    while offset < line.len() {
        let rest = &line[offset..];
        let len = linelen(rest);
        if rest[len - 1] != b'\n' {
            break;
        }
        if let Some((rest, func)) = OPTABLE.iter().find_map(|(s, func)| Some((rest.strip_prefix(*s)?, func))) {
            state.linenr = *linenr;
            let res = func(&state, rest, patch);
            if res < 0 || !check_header_line(*linenr, patch) {
                return Err(-1);
            }
            if res > 0 {
                break;
            }
        }
        offset += len;
        *linenr += 1;
    }

    let file = patch_input_file.map(|file| b(file));
    if patch.old_name.is_none() && patch.new_name.is_none() {
        if patch.def_name.is_none() {
            let msg = match file {
                Some(file) => report!(
                    Q_(
                        p_value as u64,
                        "git diff header lacks filename information when removing {} leading pathname component at {}:{}",
                        "git diff header lacks filename information when removing {} leading pathname components at {}:{}"
                    ),
                    p_value,
                    file,
                    linenr
                ),
                None => report!(
                    Q_(
                        p_value as u64,
                        "git diff header lacks filename information when removing {} leading pathname component (line {})",
                        "git diff header lacks filename information when removing {} leading pathname components (line {})"
                    ),
                    p_value,
                    linenr
                ),
            };
            msg.error();
            return Err(-128);
        }
        patch.old_name.clone_from(&patch.def_name);
        patch.new_name.clone_from(&patch.def_name);
    }
    if patch.new_name.is_none() && patch.is_delete == 0 || patch.old_name.is_none() && patch.is_new == 0 {
        match file {
            Some(file) => error!("git diff header lacks filename information at {file}:{linenr}"),
            None => error!("git diff header lacks filename information (line {linenr})"),
        };
        return Err(-128);
    }
    let linenr = patch.extension_linenr;
    if patch.is_new > 0 && patch.old_name.is_some() {
        match file {
            Some(file) => error!("git diff header has \"---\" before \"new file mode\" at {file}:{linenr}"),
            None => error!("git diff header has \"---\" before \"new file mode\" (line {linenr})"),
        };
        return Err(-128);
    }
    if patch.is_delete > 0 && patch.new_name.is_some() {
        match file {
            Some(file) => error!("git diff header has \"+++\" before \"deleted file mode\" at {file}:{linenr}"),
            None => error!("git diff header has \"+++\" before \"deleted file mode\" (line {linenr})"),
        };
        return Err(-128);
    }
    patch.is_toplevel_relative = true;
    Ok(offset)
}

/// Digits at the start of `line`.
fn parse_num(line: &[u8]) -> Option<(u64, usize)> {
    let len = line.iter().take_while(|c| isdigit(**c)).count();
    Some((std::str::from_utf8(&line[..len]).ok()?.parse().ok()?, len))
}

fn parse_range(line: &[u8], mut offset: usize, expect: &[u8]) -> Option<(usize, u64, u64)> {
    let (p1, digits) = parse_num(line.get(offset..)?)?;
    offset += digits;
    let mut p2 = 1;
    if at(line, offset) == b',' {
        let digits;
        (p2, digits) = parse_num(&line[offset + 1..])?;
        offset += digits + 1;
    }
    line[offset..].starts_with(expect).then_some((offset + expect.len(), p1, p2))
}

/// The numbers of a unified diff fragment header.
#[derive(Default)]
pub(super) struct Range {
    pub oldpos: u64,
    pub oldlines: u64,
    pub newpos: u64,
    pub newlines: u64,
}

/// Parse a unified diff fragment header of the
/// form "@@ -a,b +c,d @@"
pub(super) fn parse_fragment_header(line: &[u8]) -> Option<(usize, Range)> {
    if line.last() != Some(&b'\n') {
        return None;
    }
    // Figure out the number of lines in a fragment
    let (offset, oldpos, oldlines) = parse_range(line, 4, b" +")?;
    let (offset, newpos, newlines) = parse_range(line, offset, b" @@")?;
    Some((offset, Range { oldpos, oldlines, newpos, newlines }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        let len = |s: &str| diff_timestamp_len(s.as_bytes());
        assert_eq!(len("a\t2010-07-05 19:41:17"), 20);
        assert_eq!(len("a\t2010-07-05 19:41:17.620000023 -0500"), 36);
        assert_eq!(len("a\t10-07-05 19:41:17 +05:30"), 25);
        assert_eq!(len("a   2010-07-05"), 13);
        assert_eq!(len("a2010-07-05"), 0);
        assert_eq!(len("2010-07-05"), 0);
        assert_eq!(len("a\t19:41:17"), 0);
        assert_eq!(len(""), 0);
    }

    #[test]
    fn epochs() {
        let epoch = |s: &str| has_epoch_timestamp(s.as_bytes());
        assert!(epoch("a\t1970-01-01 00:00:00 +0000\n"));
        assert!(epoch("a\t1970-01-01 05:30:00.000 +05:30\n"));
        assert!(epoch("a\t1969-12-31 19:00:00.0 -0500\n"));
        assert!(!epoch("a\t1969-12-31 19:00:00 -0400\n"));
        assert!(!epoch("a\t1970-01-01 00:00:01 +0000\n"));
        assert!(!epoch("a\t1970-01-01 00:00:00. +0000\n"));
        assert!(!epoch("a\t1970-01-01 00:00:00 +0000 \n"));
        assert!(!epoch("a 1970-01-01 00:00:00 +0000\n"));
    }

    #[test]
    fn header_names() {
        let name = |p, s: &str| {
            let line = format!("diff --git {s}\nindex");
            git_header_name(p, line.as_bytes(), line.len() - 5).map(|n| String::from_utf8(n).unwrap())
        };
        assert_eq!(name(1, "a/x y b/x y").as_deref(), Some("x y"));
        assert_eq!(name(1, "a/x b/y"), None);
        assert_eq!(name(0, "x x").as_deref(), Some("x"));
        assert_eq!(name(2, "a/b/x a/b/x").as_deref(), Some("x"));
        assert_eq!(name(1, "/x /x"), None);
        assert_eq!(name(1, "\"a/q\" \"b/q\"").as_deref(), Some("q"));
        // The length of the unquoted name includes the newline.
        assert_eq!(name(1, "\"a/q\" b/q"), None);
        assert_eq!(name(1, "a/q \"b/q\"").as_deref(), Some("q"));
    }
}
