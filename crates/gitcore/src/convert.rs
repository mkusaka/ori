//! Converting a file when checking it out and checking it in. Ported from
//! convert.c.
//!
//! This uses the pathname to decide on whether it wants to do some more
//! interesting conversions (external filters, encodings), but by default it
//! just does automatic CRLF<->LF translation when the "text" attribute or
//! "auto_crlf" option is set.
//!
//! Functions that convert return `None` if they leave the data as it is.

use crate::attr::{AttrCheck, AttrValue, git_check_attr};
use crate::config::{git_config_bool, git_config_string, parse_config_key, repo_config};
use crate::copy::{CopyError, copy_fd};
use crate::cstdlib::at;
use crate::ctype::isspace;
use crate::environment::{
    AUTO_CRLF, AUTO_CRLF_FALSE, AUTO_CRLF_INPUT, AUTO_CRLF_TRUE, CHECK_ROUNDTRIP_ENCODING, CONV_EOL_RNDTRP_DIE,
    CONV_EOL_RNDTRP_WARN, CORE_EOL, EOL_CRLF, EOL_LF, EOL_NATIVE, EOL_UNSET,
};
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_file::hash_object_file;
use crate::odb::streaming::StreamFilter;
use crate::pkt_line::{
    LARGE_PACKET_DATA_MAX, PACKET_READ_GENTLE_ON_EOF, packet_flush_gently, packet_read_line, packet_write_fmt_gently,
    read_packetized_to_strbuf, write_packetized_from_buf_no_flush, write_packetized_from_fd_no_flush,
};
use crate::quote::sq_quote_buf;
use crate::read_cache::IndexState;
use crate::repository::the_repository;
use crate::run_command::{Async, ChildProcess, finish_async, finish_command, start_async, start_command};
use crate::strbuf;
use crate::string_list::StringList;
use crate::sub_process::{
    SubprocessMap, subprocess_handshake, subprocess_read_status, subprocess_start, subprocess_stop,
};
use crate::trace::TraceKey;
use crate::usage::{b, errno};
use crate::utf8::{has_prohibited_utf_bom, is_missing_required_utf_bom, reencode_string, same_encoding};
use crate::wrapper::{close, write_in_full};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Convert CRLF to LF whatever the index contains.
pub const CONV_EOL_RENORMALIZE: u32 = 1 << 2;
/// Keep CRLF line endings as is.
pub const CONV_EOL_KEEP_CRLF: u32 = 1 << 3;
/// Content is written to the index.
pub const CONV_WRITE_OBJECT: u32 = 1 << 4;

// Stat bits: When BIN is set, the txt bits are unset.
const CONVERT_STAT_BITS_TXT_LF: u32 = 0x1;
const CONVERT_STAT_BITS_TXT_CRLF: u32 = 0x2;
const CONVERT_STAT_BITS_BIN: u32 = 0x4;

#[derive(Clone, Copy, Default)]
struct TextStat {
    nul: usize,
    lonecr: usize,
    lonelf: usize,
    crlf: usize,
    // These are just approximations!
    printable: usize,
    nonprintable: usize,
}

impl TextStat {
    fn gather(buf: &[u8]) -> TextStat {
        let mut stats = TextStat::default();
        let mut i = 0;
        while i < buf.len() {
            match buf[i] {
                b'\r' if at(buf, i + 1) == b'\n' => {
                    stats.crlf += 1;
                    i += 1;
                }
                b'\r' => stats.lonecr += 1,
                b'\n' => stats.lonelf += 1,
                // BS, HT, ESC and FF
                b'\x08' | b'\t' | b'\x1b' | b'\x0c' => stats.printable += 1,
                0 => {
                    stats.nul += 1;
                    stats.nonprintable += 1;
                }
                1..32 | 127 => stats.nonprintable += 1,
                _ => stats.printable += 1,
            }
            i += 1;
        }
        // If file ends with EOF then don't count this EOF as non-printable.
        if buf.last() == Some(&b'\x1a') {
            stats.nonprintable -= 1;
        }
        stats
    }

    /// The same heuristics as for diffs. We treat files with bare CR as binary.
    fn is_binary(&self) -> bool {
        self.lonecr != 0 || self.nul != 0 || (self.printable >> 7) < self.nonprintable
    }
}

fn gather_convert_stats(data: &[u8]) -> u32 {
    let stats = TextStat::gather(data);
    let mut ret = 0;
    if data.is_empty() {
        return ret;
    }
    if stats.is_binary() {
        ret |= CONVERT_STAT_BITS_BIN;
    }
    if stats.crlf != 0 {
        ret |= CONVERT_STAT_BITS_TXT_CRLF;
    }
    if stats.lonelf != 0 {
        ret |= CONVERT_STAT_BITS_TXT_LF;
    }
    ret
}

fn gather_convert_stats_ascii(data: &[u8]) -> &'static str {
    const MIXED: u32 = CONVERT_STAT_BITS_TXT_LF | CONVERT_STAT_BITS_TXT_CRLF;
    match gather_convert_stats(data) {
        s if s & CONVERT_STAT_BITS_BIN != 0 => "-text",
        CONVERT_STAT_BITS_TXT_LF => "lf",
        CONVERT_STAT_BITS_TXT_CRLF => "crlf",
        MIXED => "mixed",
        _ => "none",
    }
}

pub fn get_cached_convert_stats_ascii(istate: &IndexState, path: &[u8]) -> &'static str {
    gather_convert_stats_ascii(&istate.read_blob_data(path).unwrap_or_default())
}

pub fn get_wt_convert_stats_ascii(path: &[u8]) -> &'static str {
    let mut sb = Vec::new();
    if strbuf::read_file(&mut sb, path) >= 0 { gather_convert_stats_ascii(&sb) } else { "" }
}

fn text_eol_is_crlf() -> bool {
    match AUTO_CRLF.get() {
        AUTO_CRLF_TRUE => true,
        AUTO_CRLF_INPUT => false,
        _ => CORE_EOL.get() == EOL_CRLF || (CORE_EOL.get() == EOL_UNSET && EOL_NATIVE == EOL_CRLF),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CrlfAction {
    Undefined,
    Binary,
    Text,
    TextInput,
    TextCrlf,
    Auto,
    AutoInput,
    AutoCrlf,
}

impl CrlfAction {
    fn is_auto(self) -> bool {
        matches!(self, CrlfAction::Auto | CrlfAction::AutoInput | CrlfAction::AutoCrlf)
    }

    /// `output_eol()`
    fn output_eol(self) -> i32 {
        match self {
            CrlfAction::Binary => EOL_UNSET,
            CrlfAction::TextCrlf | CrlfAction::Undefined | CrlfAction::AutoCrlf => EOL_CRLF,
            CrlfAction::TextInput | CrlfAction::AutoInput => EOL_LF,
            CrlfAction::Text | CrlfAction::Auto if text_eol_is_crlf() => EOL_CRLF,
            CrlfAction::Text | CrlfAction::Auto => EOL_LF,
        }
    }
}

fn check_global_conv_flags_eol(path: &[u8], old_stats: &TextStat, new_stats: &TextStat, conv_flags: u32) {
    let (die, warn) = (conv_flags & CONV_EOL_RNDTRP_DIE != 0, conv_flags & CONV_EOL_RNDTRP_WARN != 0);
    if old_stats.crlf != 0 && new_stats.crlf == 0 {
        // CRLFs would not be restored by checkout
        if die {
            die!("CRLF would be replaced by LF in {}", b(path));
        } else if warn {
            warning!("in the working copy of '{}', CRLF will be replaced by LF the next time Git touches it", b(path));
        }
    } else if old_stats.lonelf != 0 && new_stats.lonelf == 0 {
        // CRLFs would be added by checkout
        if die {
            die!("LF would be replaced by CRLF in {}", b(path));
        } else if warn {
            warning!("in the working copy of '{}', LF will be replaced by CRLF the next time Git touches it", b(path));
        }
    }
}

fn has_crlf_in_index(istate: Option<&IndexState>, path: &[u8]) -> bool {
    let Some(data) = istate.and_then(|i| i.read_blob_data(path)) else { return false };
    data.contains(&b'\r')
        && gather_convert_stats(&data) & (CONVERT_STAT_BITS_BIN | CONVERT_STAT_BITS_TXT_CRLF)
            == CONVERT_STAT_BITS_TXT_CRLF
}

fn will_convert_lf_to_crlf(stats: &TextStat, crlf_action: CrlfAction) -> bool {
    // No "naked" LF? Nothing to convert, regardless.
    if crlf_action.output_eol() != EOL_CRLF || stats.lonelf == 0 {
        return false;
    }
    // If we have any CR or CRLF line endings, we do not touch it. This is the
    // new safer autocrlf-handling.
    !crlf_action.is_auto() || !(stats.lonecr != 0 || stats.crlf != 0 || stats.is_binary())
}

/// Returns whether the encoding can be used.
fn validate_encoding(path: &[u8], enc: &[u8], data: &[u8], die_on_error: bool) -> bool {
    // We only check for UTF here as UTF?? can be an alias for UTF-??.
    if !strbuf::istarts_with(enc, b"UTF") {
        return true;
    }
    let stripped = enc[3..].strip_prefix(b"-").unwrap_or(&enc[3..]);
    let msg = if has_prohibited_utf_bom(enc, data) {
        // This advice is shown for UTF-??BE and UTF-??LE encodings. We cut off
        // the last two characters of the encoding name to generate the encoding
        // name suitable for BOMs.
        advise!(
            "The file '{}' contains a byte order mark (BOM). Please use UTF-{} as working-tree-encoding.",
            b(path),
            b(&stripped[..stripped.len() - 2])
        );
        tr!("BOM is prohibited in '{}' if encoded as {}", b(path), b(enc))
    } else if is_missing_required_utf_bom(enc, data) {
        advise!(
            "The file '{}' is missing a byte order mark (BOM). Please use UTF-{}BE or UTF-{}LE (depending on the byte order) as working-tree-encoding.",
            b(path),
            b(stripped),
            b(stripped)
        );
        tr!("BOM is required in '{}' if encoded as {}", b(path), b(enc))
    } else {
        return true;
    };
    if die_on_error {
        die!("{}", msg);
    }
    error!("{}", msg);
    false
}

fn trace_encoding(context: &str, path: &[u8], encoding: &[u8], buf: &[u8]) {
    static COE: TraceKey = TraceKey::new("GIT_TRACE_WORKING_TREE_ENCODING");
    if !COE.want() {
        return;
    }
    let mut trace = xstrfmt!("{} ({}, considered {}):\n", context, b(path), b(encoding));
    for (i, &c) in buf.iter().enumerate() {
        let shown = if c > 32 && c < 127 { c as char } else { ' ' };
        let end = if (i + 1) % 8 != 0 && i + 1 < buf.len() { ' ' } else { '\n' };
        addf!(trace, "| \x1b[2m{:2}:\x1b[0m {:2x} \x1b[2m{}\x1b[0m{}", i, c, shown, end);
    }
    trace.push(b'\n');
    trace_printf_key!(&COE, "{}", b(&trace));
}

/// Whether the round trip of this encoding is to be checked, according to a
/// list separated by commas and/or spaces (eg. "UTF-16, ASCII, CP1125").
fn check_roundtrip(enc_name: &[u8]) -> bool {
    let encoding = CHECK_ROUNDTRIP_ENCODING.get().unwrap_or_else(|| b"SHIFT-JIS".to_vec());
    let found = encoding.windows(enc_name.len()).position(|w| w.eq_ignore_ascii_case(enc_name));
    let is_separator = |c: u8| isspace(c) || c == b',';
    // Only the first occurrence counts.
    found.is_some_and(|start| {
        (start == 0 || is_separator(encoding[start - 1]))
            && encoding.get(start + enc_name.len()).is_none_or(|&c| is_separator(c))
    })
}

const DEFAULT_ENCODING: &[u8] = b"UTF-8";

fn encode_to_git(path: &[u8], src: &[u8], enc: Option<&[u8]>, conv_flags: u32) -> Option<Vec<u8>> {
    let enc = enc.filter(|_| !src.is_empty())?;
    let die_on_error = conv_flags & CONV_WRITE_OBJECT != 0;
    if !validate_encoding(path, enc, src, die_on_error) {
        return None;
    }

    trace_encoding("source", path, enc, src);
    let Some(dst) = reencode_string(src, DEFAULT_ENCODING, Some(enc)) else {
        // We could add the blob "as-is" to Git. However, on checkout we would
        // try to re-encode to the original encoding. This would fail and we
        // would leave the user with a messed-up working tree. Let's try to
        // avoid this by screaming loud.
        if die_on_error {
            die!("failed to encode '{}' from {} to {}", b(path), b(enc), b(DEFAULT_ENCODING));
        }
        error!("failed to encode '{}' from {} to {}", b(path), b(enc), b(DEFAULT_ENCODING));
        return None;
    };
    trace_encoding("destination", path, DEFAULT_ENCODING, &dst);

    // UTF supports lossless conversion round tripping [1] and conversions
    // between UTF and other encodings are mostly round trip safe as Unicode aims
    // to be a superset of all other character encodings. However, certain
    // encodings (e.g. SHIFT-JIS) are known to have round trip issues [2]. Check
    // the round trip conversion for all encodings listed in
    // core.checkRoundtripEncoding.
    //
    // The round trip check is only performed if content is written to Git. This
    // ensures that no information is lost during conversion to/from the internal
    // UTF-8 representation.
    //
    // [1] http://unicode.org/faq/utf_bom.html#gen2
    // [2] https://support.microsoft.com/en-us/help/170559/prb-conversion-problem-between-shift-jis-and-unicode
    if die_on_error && check_roundtrip(enc) {
        let re_src = reencode_string(&dst, enc, Some(DEFAULT_ENCODING));
        trace_printf!("Checking roundtrip encoding for {}...\n", b(enc));
        trace_encoding("reencoded source", path, enc, re_src.as_deref().unwrap_or_default());
        if re_src.as_deref() != Some(src) {
            die!("encoding '{}' from {} to {} and back is not the same", b(path), b(enc), b(DEFAULT_ENCODING));
        }
    }
    Some(dst)
}

fn encode_to_worktree(path: &[u8], src: &[u8], enc: Option<&[u8]>) -> Option<Vec<u8>> {
    let enc = enc.filter(|_| !src.is_empty())?;
    let dst = reencode_string(src, enc, Some(DEFAULT_ENCODING));
    if dst.is_none() {
        error!("failed to encode '{}' from {} to {}", b(path), b(DEFAULT_ENCODING), b(enc));
    }
    dst
}

fn crlf_to_git(
    istate: Option<&IndexState>,
    path: &[u8],
    src: &[u8],
    crlf_action: CrlfAction,
    conv_flags: u32,
) -> Option<Vec<u8>> {
    if crlf_action == CrlfAction::Binary || src.is_empty() {
        return None;
    }
    let stats = TextStat::gather(src);
    // Optimization: No CRLF? Nothing to convert, regardless.
    let mut convert_crlf_into_lf = stats.crlf != 0;

    if crlf_action.is_auto() {
        if stats.is_binary() {
            return None;
        }
        // If the file in the index has any CR in it, do not convert. This is the
        // new safer autocrlf handling, unless we want to renormalize in a merge
        // or cherry-pick.
        if conv_flags & CONV_EOL_RENORMALIZE == 0 && has_crlf_in_index(istate, path) {
            convert_crlf_into_lf = false;
        }
    }
    if conv_flags & (CONV_EOL_RNDTRP_WARN | CONV_EOL_RNDTRP_DIE) != 0 {
        let mut new_stats = stats;
        // simulate "git add"
        if convert_crlf_into_lf {
            new_stats.lonelf += new_stats.crlf;
            new_stats.crlf = 0;
        }
        // simulate "git checkout"
        if will_convert_lf_to_crlf(&new_stats, crlf_action) {
            new_stats.crlf += new_stats.lonelf;
            new_stats.lonelf = 0;
        }
        check_global_conv_flags_eol(path, &stats, &new_stats, conv_flags);
    }
    if !convert_crlf_into_lf {
        return None;
    }
    // If we guessed, a file with a lone CR has been rejected.
    let mut dst = Vec::with_capacity(src.len() - stats.crlf);
    dst.extend(src.iter().enumerate().filter(|&(i, &c)| c != b'\r' || at(src, i + 1) != b'\n').map(|(_, &c)| c));
    Some(dst)
}

fn crlf_to_worktree(mut src: &[u8], crlf_action: CrlfAction) -> Option<Vec<u8>> {
    if src.is_empty() || crlf_action.output_eol() != EOL_CRLF {
        return None;
    }
    let stats = TextStat::gather(src);
    if !will_convert_lf_to_crlf(&stats, crlf_action) {
        return None;
    }
    let mut buf = Vec::with_capacity(src.len() + stats.lonelf);
    while let Some(nl) = src.iter().position(|&c| c == b'\n') {
        buf.extend_from_slice(&src[..nl]);
        if nl == 0 || src[nl - 1] != b'\r' {
            buf.push(b'\r');
        }
        buf.push(b'\n');
        src = &src[nl + 1..];
    }
    buf.extend_from_slice(src);
    Some(buf)
}

/// The input of a filter.
enum Source {
    Buffer(Vec<u8>),
    Fd(i32),
}

/// Spawns `cmd` and feeds the source through its stdin.
fn filter_buffer_or_fd(out: i32, src: &Source, cmd: &[u8], path: &[u8]) -> i32 {
    // Expand all %f with the quoted path; quote to preserve space, etc.
    let mut line = Vec::new();
    let mut format = cmd;
    while strbuf::expand_step(&mut line, &mut format) {
        if let Some(rest) = format.strip_prefix(b"f") {
            sq_quote_buf(&mut line, path);
            format = rest;
        } else {
            format = format.strip_prefix(b"%").unwrap_or(format);
            line.push(b'%');
        }
    }
    let mut child = ChildProcess { args: vec![line], use_shell: true, in_: -1, out, ..ChildProcess::default() };
    if start_command(&mut child) != 0 {
        return error!("cannot fork to run external filter '{}'", b(cmd));
    }

    crate::sigchain::push_ignore(libc::SIGPIPE);
    let mut write_err = match src {
        Source::Buffer(src) => !write_in_full(child.in_, src) && errno() != libc::EPIPE,
        Source::Fd(fd) => match copy_fd(*fd, child.in_) {
            Ok(()) => false,
            Err(CopyError::Write) => errno() != libc::EPIPE,
            Err(_) => true,
        },
    };
    if close(child.in_) != 0 {
        write_err = true;
    }
    if write_err {
        error!("cannot feed the input to external filter '{}'", b(cmd));
    }
    crate::sigchain::pop(libc::SIGPIPE);

    let status = finish_command(&mut child);
    if status != 0 {
        error!("external filter '{}' failed {}", b(cmd), status);
    }
    i32::from(write_err || status != 0)
}

fn apply_single_file_filter(path: &[u8], src: Source, cmd: &[u8]) -> Option<Vec<u8>> {
    // Create a pipeline to have the command filter the buffer's contents.
    //
    // (child --> cmd) --> us
    let mut a = Async::default();
    a.out = -1;
    let (thread_cmd, thread_path) = (cmd.to_vec(), path.to_vec());
    crate::stdio::flush_stdout();
    if start_async(&mut a, move |_, out| filter_buffer_or_fd(out, &src, &thread_cmd, &thread_path)) != 0 {
        return None; // The error was already reported.
    }
    let mut nbuf = Vec::new();
    let mut ok = true;
    if strbuf::read(&mut nbuf, a.out, 0) < 0 {
        error!("read from external filter '{}' failed", b(cmd));
        ok = false;
    }
    if close(a.out) != 0 {
        error!("read from external filter '{}' failed", b(cmd));
        ok = false;
    }
    if finish_async(&mut a) != 0 {
        error!("external filter '{}' failed", b(cmd));
        ok = false;
    }
    ok.then_some(nbuf)
}

const CAP_CLEAN: u32 = 1 << 0;
const CAP_SMUDGE: u32 = 1 << 1;
const CAP_DELAY: u32 = 1 << 2;

/// `enum ce_delay_state`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CeDelayState {
    #[default]
    NoDelay,
    CanDelay,
    Retry,
}

#[derive(Default)]
pub struct DelayedCheckout {
    /// State of the currently processed cache entry. If the state is CanDelay,
    /// then the filter can delay the current cache entry. If the state is Retry,
    /// then this signals the filter that the cache entry was requested before.
    pub state: CeDelayState,
    /// List of filter drivers that signaled delayed blobs.
    pub filters: StringList,
    /// List of delayed blobs identified by their path. The `util` member holds a
    /// counter which must be incremented when/if the associated blob gets
    /// checked out.
    pub paths: StringList<Rc<Cell<i32>>>,
}

/// Where the content for a filter comes from.
#[derive(Clone, Default)]
pub struct CheckoutMetadata {
    pub refname: Option<Vec<u8>>,
    pub treeish: Option<ObjectId>,
    pub blob: Option<ObjectId>,
}

impl CheckoutMetadata {
    /// `init_checkout_metadata()`
    pub fn new(refname: Option<&[u8]>, treeish: Option<&ObjectId>, blob: Option<&ObjectId>) -> CheckoutMetadata {
        CheckoutMetadata { refname: refname.map(<[u8]>::to_vec), treeish: treeish.copied(), blob: blob.copied() }
    }

    /// `clone_checkout_metadata()`: a copy for another blob.
    pub fn with_blob(&self, blob: &ObjectId) -> CheckoutMetadata {
        CheckoutMetadata { blob: Some(*blob), ..self.clone() }
    }
}

thread_local! {
    /// The running filter processes with their capabilities, by command. Taken
    /// out while in use.
    static SUBPROCESS_MAP: RefCell<SubprocessMap<u32>> = RefCell::default();
}

fn handle_filter_error(map: &mut SubprocessMap<u32>, filter_status: &[u8], cmd: &[u8], wanted_capability: u32) {
    if filter_status == b"error" {
        // The filter signaled a problem with the file.
    } else if filter_status == b"abort" && wanted_capability != 0 {
        // The filter signaled a permanent problem. Don't try to filter files
        // with the same command for the lifetime of the current Git process.
        if let Some(entry) = map.get_mut(cmd) {
            entry.data &= !wanted_capability;
        }
    } else {
        // Something went wrong with the protocol filter. Force shutdown and
        // restart if another blob requires filtering.
        error!("external filter '{}' failed", b(cmd));
        if let Some(entry) = map.remove(cmd) {
            subprocess_stop(entry);
        }
    }
}

/// `Some` if the result of a write was successful.
fn check(ret: i32) -> Option<()> {
    (ret == 0).then_some(())
}

/// The conversation with a filter process about one file. Returns `None` on
/// failure, with the last status received in `filter_status`.
#[allow(clippy::too_many_arguments)]
fn filter_file(
    (in_, out): (i32, i32),
    supported_capabilities: u32,
    filter_status: &mut Vec<u8>,
    path: &[u8],
    src: &Source,
    cmd: &[u8],
    wanted_capability: u32,
    meta: Option<&CheckoutMetadata>,
    dco: Option<&mut DelayedCheckout>,
) -> Option<Vec<u8>> {
    let filter_type = if wanted_capability & CAP_CLEAN != 0 { "clean" } else { "smudge" };
    check(packet_write_fmt_gently(in_, format_args!("command={filter_type}\n")))?;
    if path.len() > LARGE_PACKET_DATA_MAX - b"pathname=\n".len() {
        error!("path name too long for external filter");
        return None;
    }
    check(packet_write_fmt_gently(in_, format_args!("pathname={}\n", b(path))))?;
    if let Some(meta) = meta {
        if let Some(refname) = &meta.refname {
            check(packet_write_fmt_gently(in_, format_args!("ref={}\n", b(refname))))?;
        }
        if let Some(treeish) = meta.treeish.filter(|oid| !oid.is_null()) {
            check(packet_write_fmt_gently(in_, format_args!("treeish={treeish}\n")))?;
        }
        if let Some(blob) = meta.blob.filter(|oid| !oid.is_null()) {
            check(packet_write_fmt_gently(in_, format_args!("blob={blob}\n")))?;
        }
    }
    let dco = dco.filter(|dco| supported_capabilities & CAP_DELAY != 0 && dco.state == CeDelayState::CanDelay);
    if dco.is_some() {
        check(packet_write_fmt_gently(in_, format_args!("can-delay=1\n")))?;
    }
    check(packet_flush_gently(in_))?;

    match src {
        Source::Fd(fd) => write_packetized_from_fd_no_flush(*fd, in_).ok()?,
        Source::Buffer(src) => check(write_packetized_from_buf_no_flush(src, in_, None))?,
    }
    check(packet_flush_gently(in_))?;

    subprocess_read_status(out, filter_status).then_some(())?;
    if let Some(dco) = dco
        && filter_status == b"delayed"
    {
        dco.filters.insert(cmd);
        dco.paths.insert(path);
        return Some(Vec::new());
    }
    // The filter got the blob and wants to send us a response.
    if filter_status != b"success" {
        return None;
    }
    let mut nbuf = Vec::new();
    read_packetized_to_strbuf(out, &mut nbuf, PACKET_READ_GENTLE_ON_EOF)?;
    subprocess_read_status(out, filter_status).then_some(())?;
    (filter_status == b"success").then_some(nbuf)
}

fn apply_multi_file_filter(
    path: &[u8],
    src: &Source,
    cmd: &[u8],
    wanted_capability: u32,
    meta: Option<&CheckoutMetadata>,
    dco: Option<&mut DelayedCheckout>,
) -> Option<Vec<u8>> {
    crate::stdio::flush_stdout();
    let mut map = SUBPROCESS_MAP.take();
    if !map.contains_key(cmd) {
        subprocess_start(&mut map, cmd, 0, |entry| {
            let capabilities = [("clean", CAP_CLEAN), ("smudge", CAP_SMUDGE), ("delay", CAP_DELAY)];
            match subprocess_handshake(&entry.process, "git-filter", &[2], &capabilities) {
                Ok((_, supported)) => {
                    entry.data = supported;
                    0
                }
                Err(err) => err,
            }
        });
    }
    let mut ret = None;
    if let Some(entry) = map.get(cmd)
        && entry.data & wanted_capability != 0
    {
        let fds = (entry.process.in_, entry.process.out);
        let mut filter_status = Vec::new();
        crate::sigchain::push_ignore(libc::SIGPIPE);
        ret = filter_file(fds, entry.data, &mut filter_status, path, src, cmd, wanted_capability, meta, dco);
        crate::sigchain::pop(libc::SIGPIPE);
        if ret.is_none() {
            handle_filter_error(&mut map, &filter_status, cmd, wanted_capability);
        }
    }
    SUBPROCESS_MAP.set(map);
    ret
}

/// Asks a filter process for the delayed blobs that it has finished, and adds
/// their paths to the list.
pub fn async_query_available_blobs(cmd: &[u8], available_paths: &mut StringList) -> bool {
    let mut map = SUBPROCESS_MAP.take();
    let Some(entry) = map.get(cmd) else {
        error!("external filter '{}' is not available anymore although not all paths have been filtered", b(cmd));
        SUBPROCESS_MAP.set(map);
        return false;
    };
    let (in_, out) = (entry.process.in_, entry.process.out);
    let mut filter_status = Vec::new();
    crate::sigchain::push_ignore(libc::SIGPIPE);
    let mut query = || {
        check(packet_write_fmt_gently(in_, format_args!("command=list_available_blobs\n")))?;
        check(packet_flush_gently(in_))?;
        while let Some(line) = packet_read_line(out) {
            // Unknown keys are ignored.
            if let Some(path) = strbuf::until_nul(&line).strip_prefix(b"pathname=") {
                available_paths.insert(path);
            }
        }
        subprocess_read_status(out, &mut filter_status).then_some(())
    };
    let ok = query().is_some() && filter_status == b"success";
    crate::sigchain::pop(libc::SIGPIPE);
    if !ok {
        handle_filter_error(&mut map, &filter_status, cmd, 0);
    }
    SUBPROCESS_MAP.set(map);
    ok
}

/// `struct convert_driver`
#[derive(Clone, Default, Debug)]
pub struct ConvertDriver {
    pub name: Vec<u8>,
    pub smudge: Option<Vec<u8>>,
    pub clean: Option<Vec<u8>>,
    pub process: Option<Vec<u8>>,
    pub required: bool,
}

fn apply_filter(
    path: &[u8],
    src: impl FnOnce() -> Source,
    drv: Option<&ConvertDriver>,
    wanted_capability: u32,
    meta: Option<&CheckoutMetadata>,
    dco: Option<&mut DelayedCheckout>,
) -> Option<Vec<u8>> {
    let drv = drv?;
    if let Some(process) = &drv.process {
        if process.is_empty() {
            return None;
        }
        return apply_multi_file_filter(path, &src(), process, wanted_capability, meta, dco);
    }
    let cmd = if wanted_capability & CAP_CLEAN != 0 { &drv.clean } else { &drv.smudge };
    let cmd = cmd.as_ref().filter(|cmd| !cmd.is_empty())?;
    apply_single_file_filter(path, src(), cmd)
}

/// Reads "filter.<name>.variable".
fn read_convert_config(user_convert: &mut Vec<ConvertDriver>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some((Some(name), key)) = parse_config_key(var, b"filter") else { return 0 };
    let i = user_convert.iter().position(|drv| drv.name == name).unwrap_or_else(|| {
        user_convert.push(ConvertDriver { name: name.to_vec(), ..ConvertDriver::default() });
        user_convert.len() - 1
    });
    let drv = &mut user_convert[i];
    let command = match key {
        b"smudge" => &mut drv.smudge,
        b"clean" => &mut drv.clean,
        b"process" => &mut drv.process,
        b"required" => {
            drv.required = git_config_bool(var, value);
            return 0;
        }
        _ => return 0,
    };
    *command = None;
    git_config_string(command, var, value)
}

/// The number of "$Id: 0000000000000000000000000000000000000000 $" or "$Id$".
fn count_ident(mut cp: &[u8]) -> usize {
    let mut cnt = 0;
    while let Some(dollar) = cp.iter().position(|&c| c == b'$') {
        cp = &cp[dollar + 1..];
        if cp.len() < 3 {
            break;
        }
        if !cp.starts_with(b"Id") {
            continue;
        }
        let ch = cp[2];
        cp = &cp[3..];
        if ch == b'$' {
            cnt += 1; // $Id$
        } else if ch == b':' {
            // "$Id: ... "; scan up to the closing dollar sign and discard.
            let end = cp.iter().position(|&c| c == b'$' || c == b'\n').unwrap_or(cp.len());
            if at(cp, end) == b'$' {
                cnt += 1;
            }
            cp = cp.get(end + 1..).unwrap_or_default();
        }
    }
    cnt
}

fn ident_to_git(mut src: &[u8], ident: bool) -> Option<Vec<u8>> {
    if !ident || count_ident(src) == 0 {
        return None;
    }
    let mut dst = Vec::with_capacity(src.len());
    while let Some(dollar) = src.iter().position(|&c| c == b'$') {
        dst.extend_from_slice(&src[..=dollar]);
        src = &src[dollar + 1..];
        if src.len() > 3 && src.starts_with(b"Id:") {
            let Some(dollar) = src[3..].iter().position(|&c| c == b'$') else { break };
            if src[3..3 + dollar].contains(&b'\n') {
                continue; // Line break before the next dollar.
            }
            dst.extend_from_slice(b"Id$");
            src = &src[3 + dollar + 1..];
        }
    }
    dst.extend_from_slice(src);
    Some(dst)
}

fn ident_to_worktree(mut src: &[u8], ident: bool) -> Option<Vec<u8>> {
    if !ident {
        return None;
    }
    let cnt = count_ident(src);
    if cnt == 0 {
        return None;
    }
    let algo = the_repository().hash_algo();
    let oid = hash_object_file(algo, src, ObjectType::Blob);

    let mut buf = Vec::with_capacity(src.len() + cnt * (algo.hexsz() + 3));
    // step 1: run to the next '$'
    while let Some(dollar) = src.iter().position(|&c| c == b'$') {
        buf.extend_from_slice(&src[..=dollar]);
        src = &src[dollar + 1..];

        // step 2: does it looks like a bit like Id:xxx$ or Id$ ?
        if src.len() < 3 || !src.starts_with(b"Id") {
            continue;
        }

        // step 3: skip over Id$ or Id:xxxxx$
        if src[2] == b'$' {
            src = &src[3..];
        } else if src[2] == b':' {
            // It's possible that an expanded Id has crept its way into the
            // repository, we cope with that by stripping the expansion out. This
            // is probably not a good idea, since it will cause changes on
            // checkout, which won't go away by stash, but let's keep it for
            // git-style ids.
            let Some(len) = src[3..].iter().position(|&c| c == b'$') else {
                break; // Incomplete keyword, no more '$', so just quit the loop.
            };
            let text = &src[3..3 + len];
            if text.contains(&b'\n') {
                continue; // Line break before the next dollar.
            }
            // There are spaces in unexpected places. This is probably an id from
            // some other versioning system. Keep it for now.
            if text.iter().skip(1).position(|&c| c == b' ').is_some_and(|spc| spc + 2 < text.len()) {
                continue;
            }
            src = &src[3 + len + 1..];
        } else {
            continue; // It wasn't a "Id$" or "Id:xxxx$".
        }

        // step 4: substitute
        addf!(buf, "Id: {} $", oid);
    }
    buf.extend_from_slice(src);
    Some(buf)
}

fn git_path_check_encoding(value: &AttrValue) -> Option<Vec<u8>> {
    match value {
        AttrValue::True => die!("true/false are no valid working-tree-encodings"),
        // Don't encode to the default encoding.
        AttrValue::Value(v) if !v.is_empty() && !same_encoding(Some(v), Some(DEFAULT_ENCODING)) => Some(v.to_vec()),
        _ => None,
    }
}

fn git_path_check_crlf(value: &AttrValue) -> CrlfAction {
    match value {
        AttrValue::True => CrlfAction::Text,
        AttrValue::False => CrlfAction::Binary,
        AttrValue::Value(v) if **v == *b"input" => CrlfAction::TextInput,
        AttrValue::Value(v) if **v == *b"auto" => CrlfAction::Auto,
        _ => CrlfAction::Undefined,
    }
}

/// `struct conv_attrs`
#[derive(Clone, Debug)]
pub struct ConvAttrs {
    pub drv: Option<Rc<ConvertDriver>>,
    /// What attr says.
    pub attr_action: CrlfAction,
    /// When no attr is set, use core.autocrlf.
    pub crlf_action: CrlfAction,
    pub ident: bool,
    /// Supported encoding or default encoding if `None`.
    pub working_tree_encoding: Option<Vec<u8>>,
}

/// The attributes to query, and the configured drivers.
struct Setup {
    check: AttrCheck,
    user_convert: Vec<Rc<ConvertDriver>>,
}

thread_local! {
    /// Taken out while in use.
    static SETUP: RefCell<Option<Setup>> = const { RefCell::new(None) };
}

impl ConvAttrs {
    /// `convert_attrs()`
    pub fn new(istate: Option<&IndexState>, path: &[u8]) -> ConvAttrs {
        let mut setup = SETUP.take().unwrap_or_else(|| {
            let mut user_convert = Vec::new();
            repo_config(Some(the_repository()), &mut |var, value, _| {
                read_convert_config(&mut user_convert, var, value)
            });
            Setup {
                check: AttrCheck::initl(&["crlf", "ident", "filter", "eol", "text", "working-tree-encoding"]),
                user_convert: user_convert.into_iter().map(Rc::new).collect(),
            }
        });
        git_check_attr(istate, path, &mut setup.check);
        let value = |i: usize| &setup.check.items[i].value;

        let mut action = git_path_check_crlf(value(4));
        if action == CrlfAction::Undefined {
            action = git_path_check_crlf(value(0));
        }
        let drv = value(2).value().and_then(|name| setup.user_convert.iter().find(|drv| drv.name == name));
        if action != CrlfAction::Binary {
            action = match (action, value(3).value()) {
                (CrlfAction::Auto, Some(b"lf")) => CrlfAction::AutoInput,
                (CrlfAction::Auto, Some(b"crlf")) => CrlfAction::AutoCrlf,
                (_, Some(b"lf")) => CrlfAction::TextInput,
                (_, Some(b"crlf")) => CrlfAction::TextCrlf,
                _ => action,
            };
        }

        // Save attr and make a decision for action.
        let crlf_action = match action {
            CrlfAction::Text if text_eol_is_crlf() => CrlfAction::TextCrlf,
            CrlfAction::Text => CrlfAction::TextInput,
            CrlfAction::Undefined => match AUTO_CRLF.get() {
                AUTO_CRLF_FALSE => CrlfAction::Binary,
                AUTO_CRLF_TRUE => CrlfAction::AutoCrlf,
                _ => CrlfAction::AutoInput,
            },
            _ => action,
        };
        let ca = ConvAttrs {
            drv: drv.cloned(),
            attr_action: action,
            crlf_action,
            ident: *value(1) == AttrValue::True,
            working_tree_encoding: git_path_check_encoding(value(5)),
        };
        SETUP.set(Some(setup));
        ca
    }

    fn required_drv(&self) -> Option<&ConvertDriver> {
        self.drv.as_deref().filter(|drv| drv.required)
    }
}

/// Forgets what was read from the configuration and attribute files.
pub fn reset_parsed_attributes() {
    SETUP.set(None);
    crate::merge_ll::reset_merge_attributes();
}

/// Whether [`convert_to_git_filter_fd`] can be used: only if the filter is
/// required to succeed. We must die if the filter fails, because the original
/// data before filtering is not available.
pub fn would_convert_to_git_filter_fd(istate: Option<&IndexState>, path: &[u8]) -> bool {
    ConvAttrs::new(istate, path).required_drv().is_some()
}

pub fn get_convert_attr_ascii(istate: Option<&IndexState>, path: &[u8]) -> &'static str {
    match ConvAttrs::new(istate, path).attr_action {
        CrlfAction::Undefined => "",
        CrlfAction::Binary => "-text",
        CrlfAction::Text => "text",
        CrlfAction::TextInput => "text eol=lf",
        CrlfAction::TextCrlf => "text eol=crlf",
        CrlfAction::Auto => "text=auto",
        CrlfAction::AutoCrlf => "text=auto eol=crlf",
        CrlfAction::AutoInput => "text=auto eol=lf",
    }
}

/// Applies conversions in turn, each one to the result of the last.
struct Chain<'a> {
    src: &'a [u8],
    dst: Option<Vec<u8>>,
}

impl Chain<'_> {
    fn apply(&mut self, f: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> bool {
        let new = f(self.dst.as_deref().unwrap_or(self.src));
        let applied = new.is_some();
        self.dst = new.or(self.dst.take());
        applied
    }
}

pub fn convert_to_git(istate: Option<&IndexState>, path: &[u8], src: &[u8], conv_flags: u32) -> Option<Vec<u8>> {
    let ca = ConvAttrs::new(istate, path);
    let mut chain = Chain { src, dst: None };

    let filtered = chain
        .apply(|src| apply_filter(path, || Source::Buffer(src.to_vec()), ca.drv.as_deref(), CAP_CLEAN, None, None));
    if let (false, Some(drv)) = (filtered, ca.required_drv()) {
        die!("{}: clean filter '{}' failed", b(path), b(&drv.name));
    }
    chain.apply(|src| encode_to_git(path, src, ca.working_tree_encoding.as_deref(), conv_flags));
    if conv_flags & CONV_EOL_KEEP_CRLF == 0 {
        chain.apply(|src| crlf_to_git(istate, path, src, ca.crlf_action, conv_flags));
    }
    chain.apply(|src| ident_to_git(src, ca.ident));
    chain.dst
}

/// Whether [`convert_to_git`] could change the file.
pub fn would_convert_to_git(istate: Option<&IndexState>, path: &[u8]) -> bool {
    let ca = ConvAttrs::new(istate, path);
    ca.drv.is_some() || ca.working_tree_encoding.is_some() || ca.crlf_action != CrlfAction::Binary || ca.ident
}

/// Precondition: `would_convert_to_git_filter_fd(path)`
pub fn convert_to_git_filter_fd(istate: Option<&IndexState>, path: &[u8], fd: i32, conv_flags: u32) -> Vec<u8> {
    let ca = ConvAttrs::new(istate, path);
    let Some(drv) = ca.drv.as_deref() else { BUG!("no filter for '{}'", b(path)) };
    let Some(src) = apply_filter(path, || Source::Fd(fd), Some(drv), CAP_CLEAN, None, None) else {
        die!("{}: clean filter '{}' failed", b(path), b(&drv.name));
    };
    let mut chain = Chain { src: &[], dst: Some(src) };
    chain.apply(|src| encode_to_git(path, src, ca.working_tree_encoding.as_deref(), conv_flags));
    chain.apply(|src| crlf_to_git(istate, path, src, ca.crlf_action, conv_flags));
    chain.apply(|src| ident_to_git(src, ca.ident));
    chain.dst.unwrap_or_default()
}

fn convert_to_working_tree_ca_internal(
    ca: &ConvAttrs,
    path: &[u8],
    src: &[u8],
    normalizing: bool,
    meta: Option<&CheckoutMetadata>,
    dco: Option<&mut DelayedCheckout>,
) -> Option<Vec<u8>> {
    let mut chain = Chain { src, dst: None };
    let drv = ca.drv.as_deref();
    chain.apply(|src| ident_to_worktree(src, ca.ident));
    // CRLF conversion can be skipped if normalizing, unless there is a smudge or
    // process filter (even if the process filter doesn't support smudge). The
    // filters might expect CRLFs.
    if !normalizing || drv.is_some_and(|drv| drv.smudge.is_some() || drv.process.is_some()) {
        chain.apply(|src| crlf_to_worktree(src, ca.crlf_action));
    }
    chain.apply(|src| encode_to_worktree(path, src, ca.working_tree_encoding.as_deref()));
    let filtered = chain.apply(|src| apply_filter(path, || Source::Buffer(src.to_vec()), drv, CAP_SMUDGE, meta, dco));
    if let (false, Some(drv)) = (filtered, ca.required_drv()) {
        die!("{}: smudge filter {} failed", b(path), b(&drv.name));
    }
    chain.dst
}

/// With `dco`, a filter process can delay the conversion, in which case the path
/// is added there and the result is empty.
pub fn async_convert_to_working_tree_ca(
    ca: &ConvAttrs,
    path: &[u8],
    src: &[u8],
    meta: Option<&CheckoutMetadata>,
    dco: Option<&mut DelayedCheckout>,
) -> Option<Vec<u8>> {
    convert_to_working_tree_ca_internal(ca, path, src, false, meta, dco)
}

pub fn convert_to_working_tree_ca(
    ca: &ConvAttrs,
    path: &[u8],
    src: &[u8],
    meta: Option<&CheckoutMetadata>,
) -> Option<Vec<u8>> {
    convert_to_working_tree_ca_internal(ca, path, src, false, meta, None)
}

pub fn convert_to_working_tree(
    istate: Option<&IndexState>,
    path: &[u8],
    src: &[u8],
    meta: Option<&CheckoutMetadata>,
) -> Option<Vec<u8>> {
    convert_to_working_tree_ca(&ConvAttrs::new(istate, path), path, src, meta)
}

pub fn renormalize_buffer(istate: Option<&IndexState>, path: &[u8], src: &[u8]) -> Option<Vec<u8>> {
    let ca = ConvAttrs::new(istate, path);
    let mut chain = Chain { src, dst: None };
    chain.apply(|src| convert_to_working_tree_ca_internal(&ca, path, src, true, None, None));
    chain.apply(|src| convert_to_git(istate, path, src, CONV_EOL_RENORMALIZE));
    chain.dst
}

// Streaming conversion support

struct NullFilter;

impl StreamFilter for NullFilter {
    fn filter(&mut self, input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)> {
        let input = input.unwrap_or_default(); // We do not keep any states.
        let count = input.len().min(output.len());
        output[..count].copy_from_slice(&input[..count]);
        Some((count, count))
    }
}

/// LF-to-CRLF filter
#[derive(Default)]
struct LfToCrlfFilter {
    held: Option<u8>,
}

impl StreamFilter for LfToCrlfFilter {
    fn filter(&mut self, input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)> {
        let mut o = 0;
        // We may be holding onto the CR to see if it is followed by a LF, in
        // which case we would need to go to the main loop. Otherwise, just emit
        // it to the output stream.
        if let Some(held) = self.held.take_if(|held| *held != b'\r' || input.is_none()) {
            output[o] = held;
            o += 1;
        }
        // We are told to drain.
        let Some(input) = input else { return Some((0, o)) };

        let mut was_cr = self.held.take().is_some();
        let mut i = 0;
        while o < output.len() && i < input.len() {
            let ch = input[i];
            i += 1;
            // Either this LF needs one, or the previous round saw CR and it is
            // not followed by a LF.
            if ch == b'\n' || was_cr {
                output[o] = b'\r';
                o += 1;
            }
            // We may have consumed the last output slot; hold the current
            // character before returning.
            if o >= output.len() {
                self.held = Some(ch);
                continue;
            }
            was_cr = ch == b'\r';
            if !was_cr {
                output[o] = ch;
                o += 1;
            }
        }
        if was_cr && self.held.is_none() {
            self.held = Some(b'\r');
        }
        Some((i, o))
    }
}

struct CascadeFilter {
    one: Box<dyn StreamFilter>,
    two: Box<dyn StreamFilter>,
    buf: [u8; 1024],
    end: usize,
    ptr: usize,
}

impl StreamFilter for CascadeFilter {
    fn filter(&mut self, mut input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)> {
        let size = input.map_or(0, <[u8]>::len);
        let mut filled = 0;
        // input -- (one) --> buf -- (two) --> output
        while filled < output.len() {
            // Do we already have something to feed two with?
            if self.ptr < self.end {
                let (used, made) = self.two.filter(Some(&self.buf[self.ptr..self.end]), &mut output[filled..])?;
                self.ptr += used;
                filled += made;
                continue;
            }

            // Feed one from upstream and have it emit into our buffer.
            if input.is_some_and(<[u8]>::is_empty) {
                break;
            }
            let (used, made) = self.one.filter(input, &mut self.buf)?;
            self.end = made;
            self.ptr = 0;
            input = input.map(|input| &input[used..]);

            // Do we know that we drained one completely?
            if input.is_some() || self.end > 0 {
                continue;
            }

            // Tell two to drain; we have nothing more to give it.
            let (_, made) = self.two.filter(None, &mut output[filled..])?;
            if made == 0 {
                break; // Completely drained two.
            }
            filled += made;
        }
        Some((size - input.map_or(0, <[u8]>::len), filled))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdentState {
    /// This many bytes of "$Id" have been seen.
    Seen(usize),
    Draining,
    Skipping,
}

struct IdentFilter {
    left: Vec<u8>,
    state: IdentState,
    /// ": <object ID> $"
    ident: Vec<u8>,
}

fn is_foreign_ident(s: &[u8]) -> bool {
    let Some(s) = s.strip_prefix(b"$Id: ") else { return false };
    let s = crate::cstdlib::c_str(s);
    (0..s.len()).any(|i| isspace(s[i]) && at(s, i + 1) != b'$')
}

impl IdentFilter {
    fn drain(&mut self, output: &mut [u8]) -> usize {
        let to_drain = self.left.len().min(output.len());
        output[..to_drain].copy_from_slice(&self.left[..to_drain]);
        self.left.drain(..to_drain);
        if self.left.is_empty() {
            self.state = IdentState::Seen(0);
        }
        to_drain
    }
}

impl StreamFilter for IdentFilter {
    fn filter(&mut self, input: Option<&[u8]>, output: &mut [u8]) -> Option<(usize, usize)> {
        // As in C, the NUL counts: it is what may follow in the input.
        const HEAD: &[u8] = b"$Id\0";
        let Some(input) = input else {
            // Drain upon eof.
            if let IdentState::Seen(n) = self.state {
                self.left.extend_from_slice(&HEAD[..n]);
                self.state = IdentState::Draining;
            }
            return Some((0, self.drain(output)));
        };

        let (mut i, mut o) = (0, 0);
        while i < input.len() || self.state == IdentState::Draining {
            if self.state == IdentState::Draining {
                o += self.drain(&mut output[o..]);
                if o == output.len() {
                    break;
                }
                continue;
            }
            let ch = input[i];
            i += 1;

            let IdentState::Seen(seen) = self.state else {
                // Skipping until '$' or LF, but keeping them in case it is a
                // foreign ident.
                self.left.push(ch);
                if ch != b'\n' && ch != b'$' {
                    continue;
                }
                if ch == b'$' && !is_foreign_ident(&self.left) {
                    self.left.truncate(3);
                    self.left.extend_from_slice(&self.ident);
                }
                self.state = IdentState::Draining;
                continue;
            };

            if HEAD.get(seen) == Some(&ch) {
                self.state = IdentState::Seen(seen + 1);
                continue;
            }
            self.left.extend_from_slice(&HEAD[..seen]);
            self.state = match ch {
                b':' if seen == 3 => {
                    self.left.push(ch);
                    IdentState::Skipping
                }
                b'$' if seen == 3 => {
                    self.left.extend_from_slice(&self.ident);
                    IdentState::Draining
                }
                _ => {
                    self.left.push(ch);
                    if seen == 3 { IdentState::Seen(0) } else { IdentState::Draining }
                }
            };
        }
        Some((i, o))
    }
}

/// Returns a filter that converts to the working tree, or `None` if the contents
/// cannot be filtered without reading the whole thing in-core.
///
/// Note that you would be crazy to set CRLF, smudge/clean or ident to a large
/// binary blob you would want us not to slurp into the memory!
pub fn get_stream_filter_ca(ca: &ConvAttrs, oid: &ObjectId) -> Option<Box<dyn StreamFilter>> {
    if classify_conv_attrs(ca) != ConvAttrsClassification::Streamable {
        return None;
    }
    let ident = ca.ident.then(|| -> Box<dyn StreamFilter> {
        Box::new(IdentFilter { left: Vec::new(), state: IdentState::Seen(0), ident: xstrfmt!(": {} $", oid) })
    });
    let crlf = (ca.crlf_action.output_eol() == EOL_CRLF)
        .then(|| -> Box<dyn StreamFilter> { Box::new(LfToCrlfFilter::default()) });
    Some(match (ident, crlf) {
        (Some(one), Some(two)) => Box::new(CascadeFilter { one, two, buf: [0; 1024], end: 0, ptr: 0 }),
        (one, two) => one.or(two).unwrap_or_else(|| Box::new(NullFilter)),
    })
}

pub fn get_stream_filter(istate: Option<&IndexState>, path: &[u8], oid: &ObjectId) -> Option<Box<dyn StreamFilter>> {
    get_stream_filter_ca(&ConvAttrs::new(istate, path), oid)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConvAttrsClassification {
    /// The blob must be loaded in-core before it can be converted.
    Incore,
    /// The same, and it is passed to a single-file filter.
    IncoreFilter,
    /// The same, and it is passed to a long-running process.
    IncoreProcess,
    /// The blob can be converted piece by piece.
    Streamable,
}

pub fn classify_conv_attrs(ca: &ConvAttrs) -> ConvAttrsClassification {
    if let Some(drv) = &ca.drv {
        if drv.process.is_some() {
            return ConvAttrsClassification::IncoreProcess;
        }
        if drv.smudge.is_some() || drv.clean.is_some() {
            return ConvAttrsClassification::IncoreFilter;
        }
    }
    if ca.working_tree_encoding.is_some() || matches!(ca.crlf_action, CrlfAction::Auto | CrlfAction::AutoCrlf) {
        return ConvAttrsClassification::Incore;
    }
    ConvAttrsClassification::Streamable
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a filter with all combinations of small buffers.
    fn run(mut make: impl FnMut() -> Box<dyn StreamFilter>, input: &[u8]) -> Vec<u8> {
        let mut results: Vec<Vec<u8>> = Vec::new();
        for (isize, osize) in [(1, 1), (1, 7), (3, 2), (5, 64), (4096, 1), (4096, 4096)] {
            let mut filter = make();
            let mut out = Vec::new();
            let mut buf = vec![0; osize];
            for mut chunk in input.chunks(isize) {
                while !chunk.is_empty() {
                    let (used, made) = filter.filter(Some(chunk), &mut buf).unwrap();
                    assert!(used + made > 0);
                    chunk = &chunk[used..];
                    out.extend_from_slice(&buf[..made]);
                }
            }
            while let Some((0, made @ 1..)) = filter.filter(None, &mut buf) {
                out.extend_from_slice(&buf[..made]);
            }
            results.push(out);
        }
        results.dedup();
        assert_eq!(results.len(), 1);
        results.remove(0)
    }

    #[test]
    fn stream_filters() {
        let ca = |ident, crlf_action| ConvAttrs {
            drv: None,
            attr_action: crlf_action,
            crlf_action,
            ident,
            working_tree_encoding: None,
        };
        let oid = crate::hash::HashAlgo::Sha1.null_oid();
        let text = b"$Id$\na\r\nb\r\r\n\n$Id: old $ $Id: a b c $\n$Id: open\n$ $I $Idx $Id";
        let expanded = [
            &b"$Id: "[..],
            oid.to_string().as_bytes(),
            b" $\na\r\nb\r\r\n\n$Id: ",
            oid.to_string().as_bytes(),
            b" $ $Id: a b c $\n$Id: open\n$ $I $Idx $Id",
        ]
        .concat();
        let get = |ident, action| get_stream_filter_ca(&ca(ident, action), &oid).unwrap();
        assert_eq!(run(|| get(false, CrlfAction::Binary), text), text);
        assert_eq!(run(|| get(true, CrlfAction::Binary), text), expanded);
        for (ident, want) in [(false, &text[..]), (true, &expanded)] {
            let want = crlf_to_worktree(want, CrlfAction::TextCrlf).unwrap();
            assert_eq!(run(|| get(ident, CrlfAction::TextCrlf), text), want);
        }
    }

    #[test]
    fn ident() {
        for (src, want) in [
            ("$Id: x $ $Id$ $Id:$", Some("$Id$ $Id$ $Id$")),
            ("$Id: x\n$ $Id: y$", Some("$Id: x\n$ $Id$")),
            ("$Id: x\n", None),
            ("$Id", None),
        ] {
            assert_eq!(ident_to_git(src.as_bytes(), true).as_deref(), want.map(str::as_bytes), "{src:?}");
        }
    }
}
