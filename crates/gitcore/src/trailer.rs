//! Trailers of log messages. Ported from trailer.c.
//!
//! Copyright (c) 2013, 2014 Christian Couder <chriscool@tuxfamily.org>
//!
//! The linked lists of C are vectors here. The configuration is read once, by
//! whichever function needs it first.

use crate::config::{config_error_nonbool, repo_config};
use crate::ctype::{isalnum, isspace};
use crate::environment::{LOCAL_REPO_ENV, comment_line_str};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, capture_command};
use crate::strbuf;
use crate::tempfile::{Tempfile, mks_tempfile_sm};
use crate::usage::b;
use crate::wrapper::{stat, write_in_full};
use std::cell::OnceCell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrailerWhere {
    #[default]
    Default,
    End,
    After,
    Before,
    Start,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrailerIfExists {
    #[default]
    Default,
    AddIfDifferentNeighbor,
    AddIfDifferent,
    Add,
    Replace,
    DoNothing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrailerIfMissing {
    #[default]
    Default,
    Add,
    DoNothing,
}

/// A newly added trailer, such as those of `--trailer`.
#[derive(Clone, Debug, Default)]
pub struct NewTrailerItem {
    pub text: Vec<u8>,
    pub where_: TrailerWhere,
    pub if_exists: TrailerIfExists,
    pub if_missing: TrailerIfMissing,
}

#[derive(Clone, Default)]
pub struct ProcessTrailerOptions<'a> {
    pub in_place: bool,
    pub trim_empty: bool,
    pub only_trailers: bool,
    pub only_input: bool,
    pub unfold: bool,
    pub no_divider: bool,
    pub key_only: bool,
    pub value_only: bool,
    pub separator: Option<Vec<u8>>,
    pub key_value_separator: Option<Vec<u8>>,
    /// Decides by its key whether a trailer is shown.
    pub filter: Option<&'a dyn Fn(&[u8]) -> bool>,
}

/// Where the trailers are in a text, as offsets, and the lines themselves.
#[derive(Clone, Debug, Default)]
pub struct TrailerBlock {
    /// Whether a blank line precedes `start`.
    pub blank_line_before_trailer: bool,
    pub start: usize,
    pub end: usize,
    /// One entry per trailer, including continuation lines.
    pub trailers: Vec<Vec<u8>>,
}

#[derive(Clone, Default)]
struct ConfInfo {
    name: Vec<u8>,
    key: Option<Vec<u8>>,
    command: Option<Vec<u8>>,
    cmd: Option<Vec<u8>>,
    where_: TrailerWhere,
    if_exists: TrailerIfExists,
    if_missing: TrailerIfMissing,
}

/// If this is not a trailer line, the line is stored in value (excluding the
/// terminating newline) and token is `None`.
#[derive(Clone, Debug)]
pub struct TrailerItem {
    pub token: Option<Vec<u8>>,
    pub value: Vec<u8>,
}

struct ArgItem {
    token: Vec<u8>,
    value: Vec<u8>,
    conf: ConfInfo,
}

struct TrailerConfig {
    default: ConfInfo,
    items: Vec<ConfInfo>,
    separators: Vec<u8>,
}

const TRAILER_ARG_STRING: &[u8] = b"$ARG";
const GIT_GENERATED_PREFIXES: [&[u8]; 2] = [b"Signed-off-by: ", b"(cherry picked from commit "];

/// The text up to the first NUL.
fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

fn after_or_end(where_: TrailerWhere) -> bool {
    matches!(where_, TrailerWhere::After | TrailerWhere::End)
}

/// Return the length of the string not including any final punctuation. E.g.,
/// the input "Signed-off-by:" would return 13, stripping the trailing
/// punctuation but retaining internal punctuation.
fn token_len_without_separator(token: &[u8]) -> usize {
    token.iter().rposition(|&c| isalnum(c)).map_or(0, |i| i + 1)
}

fn same_token(a: &TrailerItem, arg: &ArgItem) -> bool {
    let Some(token) = &a.token else { return false };
    let min_len = token_len_without_separator(token).min(token_len_without_separator(&arg.token));
    token[..min_len].eq_ignore_ascii_case(&arg.token[..min_len])
}

fn same_trailer(a: &TrailerItem, arg: &ArgItem) -> bool {
    same_token(a, arg) && a.value.eq_ignore_ascii_case(&arg.value)
}

/// Whether the first line of `s` is blank.
fn is_blank_line(s: &[u8]) -> bool {
    s.iter().find(|&&c| c == b'\n' || !isspace(c)).is_none_or(|&c| c == b'\n')
}

fn check_if_different(list: &[TrailerItem], mut i: usize, arg: &ArgItem, check_all: bool) -> bool {
    loop {
        if same_trailer(&list[i], arg) {
            return false;
        }
        // if we want to add a trailer after another one, we have to check
        // those before this one
        let next = if after_or_end(arg.conf.where_) { i.checked_sub(1) } else { Some(i + 1) };
        match next.filter(|&next| check_all && next < list.len()) {
            Some(next) => i = next,
            None => return true,
        }
    }
}

fn apply_command(conf: &ConfInfo, arg: &[u8]) -> Vec<u8> {
    let mut cp = ChildProcess::new();
    let mut cmd = Vec::new();
    if let Some(conf_cmd) = &conf.cmd {
        cmd.extend_from_slice(conf_cmd);
        cp.arg(&cmd).arg(arg);
    } else if let Some(command) = &conf.command {
        cmd.extend_from_slice(command);
        if let Some(pos) = cmd.windows(TRAILER_ARG_STRING.len()).position(|w| w == TRAILER_ARG_STRING) {
            cmd.splice(pos..pos + TRAILER_ARG_STRING.len(), arg.iter().copied());
        }
        cp.arg(&cmd);
    }
    LOCAL_REPO_ENV.iter().for_each(|var| _ = cp.env(var));
    cp.no_stdin = true;
    cp.use_shell = true;
    let mut buf = Vec::new();
    if capture_command(&mut cp, &mut buf, 1024) != 0 {
        error!("running trailer command '{}' failed", b(&cmd));
        return Vec::new();
    }
    strbuf::trim(&mut buf);
    cstr(&buf).to_vec()
}

fn apply_item_command(in_tok: Option<&TrailerItem>, arg: &mut ArgItem) {
    if arg.conf.command.is_some() || arg.conf.cmd.is_some() {
        let value = if arg.value.is_empty() { in_tok.map_or(&b""[..], |t| &t.value) } else { &arg.value };
        arg.value = apply_command(&arg.conf, value);
    }
}

fn apply_arg_if_exists(list: &mut Vec<TrailerItem>, in_tok: usize, mut arg: ArgItem, on_tok: usize) {
    let if_exists = arg.conf.if_exists;
    if if_exists == TrailerIfExists::DoNothing {
        return;
    }
    if if_exists == TrailerIfExists::Default {
        BUG!("trailer.c: unhandled value {}", 0);
    }
    apply_item_command(Some(&list[in_tok]), &mut arg);
    let add = match if_exists {
        TrailerIfExists::AddIfDifferent => check_if_different(list, in_tok, &arg, true),
        TrailerIfExists::AddIfDifferentNeighbor => check_if_different(list, on_tok, &arg, false),
        _ => true,
    };
    if !add {
        return;
    }
    let pos = if after_or_end(arg.conf.where_) { on_tok + 1 } else { on_tok };
    list.insert(pos, TrailerItem { token: Some(arg.token), value: arg.value });
    if if_exists == TrailerIfExists::Replace {
        list.remove(if pos <= in_tok { in_tok + 1 } else { in_tok });
    }
}

fn apply_arg_if_missing(list: &mut Vec<TrailerItem>, mut arg: ArgItem) {
    match arg.conf.if_missing {
        TrailerIfMissing::DoNothing => (),
        TrailerIfMissing::Add => {
            apply_item_command(None, &mut arg);
            let pos = if after_or_end(arg.conf.where_) { list.len() } else { 0 };
            list.insert(pos, TrailerItem { token: Some(arg.token), value: arg.value });
        }
        TrailerIfMissing::Default => BUG!("trailer.c: unhandled value {}", 0),
    }
}

fn process_trailers_lists(list: &mut Vec<TrailerItem>, args: Vec<ArgItem>) {
    for arg in args {
        let where_ = arg.conf.where_;
        let middle = matches!(where_, TrailerWhere::After | TrailerWhere::Before);
        let backwards = after_or_end(where_);
        let found = if backwards {
            list.iter().rposition(|t| same_token(t, &arg))
        } else {
            list.iter().position(|t| same_token(t, &arg))
        };
        match found {
            Some(in_tok) => {
                let start_tok = if backwards { list.len() - 1 } else { 0 };
                apply_arg_if_exists(list, in_tok, arg, if middle { in_tok } else { start_tok });
            }
            None => apply_arg_if_missing(list, arg),
        }
    }
}

/// Returns false for unknown values; `None` resets.
pub fn trailer_set_where(item: &mut TrailerWhere, value: Option<&[u8]>) -> bool {
    *item = match value.map(<[u8]>::to_ascii_lowercase).as_deref() {
        None => TrailerWhere::Default,
        Some(b"after") => TrailerWhere::After,
        Some(b"before") => TrailerWhere::Before,
        Some(b"end") => TrailerWhere::End,
        Some(b"start") => TrailerWhere::Start,
        _ => return false,
    };
    true
}

/// See [`trailer_set_where`].
pub fn trailer_set_if_exists(item: &mut TrailerIfExists, value: Option<&[u8]>) -> bool {
    *item = match value.map(<[u8]>::to_ascii_lowercase).as_deref() {
        None => TrailerIfExists::Default,
        Some(b"addifdifferent") => TrailerIfExists::AddIfDifferent,
        Some(b"addifdifferentneighbor") => TrailerIfExists::AddIfDifferentNeighbor,
        Some(b"add") => TrailerIfExists::Add,
        Some(b"replace") => TrailerIfExists::Replace,
        Some(b"donothing") => TrailerIfExists::DoNothing,
        _ => return false,
    };
    true
}

/// See [`trailer_set_where`].
pub fn trailer_set_if_missing(item: &mut TrailerIfMissing, value: Option<&[u8]>) -> bool {
    *item = match value.map(<[u8]>::to_ascii_lowercase).as_deref() {
        None => TrailerIfMissing::Default,
        Some(b"donothing") => TrailerIfMissing::DoNothing,
        Some(b"add") => TrailerIfMissing::Add,
        _ => return false,
    };
    true
}

/// `where`, `ifexists` and `ifmissing`. Returns false if `key` is another one.
fn set_placement(conf: &mut ConfInfo, key: &[u8], conf_key: &[u8], value: Option<&[u8]>) -> bool {
    let ok = match key {
        b"where" => trailer_set_where(&mut conf.where_, value),
        b"ifexists" => trailer_set_if_exists(&mut conf.if_exists, value),
        b"ifmissing" => trailer_set_if_missing(&mut conf.if_missing, value),
        _ => return false,
    };
    if !ok {
        warning!("unknown value '{}' for key '{}'", b(value.unwrap_or_default()), b(conf_key));
    }
    true
}

impl TrailerConfig {
    fn default_config(&mut self, conf_key: &[u8], value: Option<&[u8]>) -> i32 {
        let Some(key) = conf_key.strip_prefix(b"trailer.").filter(|k| !k.contains(&b'.')) else {
            return 0;
        };
        if !set_placement(&mut self.default, key, conf_key, value) && key == b"separators" {
            let Some(value) = value else { return config_error_nonbool(conf_key) };
            self.separators = value.to_vec();
        }
        0
    }

    fn item_config(&mut self, conf_key: &[u8], value: Option<&[u8]>) -> i32 {
        let Some(item) = conf_key.strip_prefix(b"trailer.") else { return 0 };
        let Some(dot) = item.iter().rposition(|&c| c == b'.') else { return 0 };
        let (name, key) = (&item[..dot], &item[dot + 1..]);
        if ![&b"key"[..], b"command", b"cmd", b"where", b"ifexists", b"ifmissing"].contains(&key) {
            return 0;
        }
        let i = self.items.iter().position(|c| c.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| {
            self.items.push(ConfInfo { name: name.to_vec(), ..self.default.clone() });
            self.items.len() - 1
        });
        let conf = &mut self.items[i];
        if set_placement(conf, key, conf_key, value) {
            return 0;
        }
        let field = match key {
            b"key" => &mut conf.key,
            b"command" => &mut conf.command,
            _ => &mut conf.cmd,
        };
        if field.is_some() {
            warning!("more than one {}", b(conf_key));
        }
        let Some(value) = value else { return config_error_nonbool(conf_key) };
        *field = Some(value.to_vec());
        0
    }

    /// The configured item that is meant by `tok[..tok_len]`, which may be
    /// abbreviated.
    fn matching(&self, tok: &[u8], tok_len: usize) -> Option<&ConfInfo> {
        let tok = &tok[..tok_len];
        let is = |s: &[u8]| s.get(..tok_len).is_some_and(|s| s.eq_ignore_ascii_case(tok));
        self.items.iter().find(|item| is(&item.name) || item.key.as_deref().is_some_and(is))
    }

    fn cl_separators(&self) -> Vec<u8> {
        // In command-line arguments, '=' is accepted (in addition to the
        // separators that are defined).
        [b"=", &self.separators[..]].concat()
    }
}

/// `trailer_config_init()`
fn config() -> Rc<TrailerConfig> {
    thread_local! {
        static CONFIG: OnceCell<Rc<TrailerConfig>> = const { OnceCell::new() };
    }
    if let Some(config) = CONFIG.with(|c| c.get().cloned()) {
        return config;
    }
    // Default config must be setup first
    let mut config = TrailerConfig {
        default: ConfInfo {
            where_: TrailerWhere::End,
            if_exists: TrailerIfExists::AddIfDifferentNeighbor,
            if_missing: TrailerIfMissing::Add,
            ..ConfInfo::default()
        },
        items: Vec::new(),
        separators: b":".to_vec(),
    };
    repo_config(Some(the_repository()), &mut |key, value, _| config.default_config(key, value));
    repo_config(Some(the_repository()), &mut |key, value, _| config.item_config(key, value));
    let config = Rc::new(config);
    CONFIG.with(|c| c.get_or_init(|| config).clone())
}

/// Reads the configuration, unless that was done before.
pub fn trailer_config_init() {
    config();
}

fn token_from_item(item: &ConfInfo, tok: Option<Vec<u8>>) -> Vec<u8> {
    item.key.clone().or(tok).unwrap_or_else(|| item.name.clone())
}

/// If the given line is of the form
/// `<token><optional whitespace><separator>...` or `<separator>...`, return the
/// location of the separator. The optional whitespace is allowed there
/// primarily to allow things like "Bug #43" where `<token>` is "Bug" and
/// `<separator>` is "#".
///
/// The separator-starts-line case (in which this function returns 0) is
/// distinguished from the non-well-formed-line case because some callers of
/// this function need such a distinction.
fn find_separator(line: &[u8], separators: &[u8]) -> Option<usize> {
    let mut whitespace_found = false;
    for (i, &c) in line.iter().enumerate() {
        if separators.contains(&c) {
            // avoid accidental URL matches
            return (whitespace_found || !line[i..].starts_with(b"://")).then_some(i);
        }
        if !whitespace_found && (isalnum(c) || c == b'-') {
            continue;
        }
        if i != 0 && (c == b' ' || c == b'\t') {
            whitespace_found = true;
            continue;
        }
        break;
    }
    None
}

/// Obtain the token, value, and conf from the given trailer. Without a
/// separator the whole trailer is the token.
fn parse_trailer<'a>(
    config: &'a TrailerConfig,
    trailer: &[u8],
    separator_pos: Option<usize>,
) -> (Vec<u8>, Vec<u8>, &'a ConfInfo) {
    let (tok, val) = separator_pos.map_or((trailer, &b""[..]), |pos| (&trailer[..pos], &trailer[pos + 1..]));
    let (mut tok, mut val) = (tok.to_vec(), val.to_vec());
    strbuf::trim(&mut tok);
    strbuf::trim(&mut val);
    // Lookup if the token matches something in the config
    let tok_len = token_len_without_separator(&tok);
    match config.matching(&tok, tok_len) {
        Some(item) => (token_from_item(item, Some(tok)), val, item),
        None => (tok, val, &config.default),
    }
}

/// `parse_trailers_from_config()`: an item for each trailer with a command.
fn parse_trailers_from_config(config: &TrailerConfig) -> Vec<ArgItem> {
    let items = config.items.iter().filter(|item| item.command.is_some());
    items.map(|item| ArgItem { token: token_from_item(item, None), value: Vec::new(), conf: item.clone() }).collect()
}

fn parse_trailers_from_command_line_args(args: &mut Vec<ArgItem>, config: &TrailerConfig, new: &[NewTrailerItem]) {
    let cl_separators = config.cl_separators();
    for tr in new {
        let separator_pos = find_separator(&tr.text, &cl_separators);
        if separator_pos == Some(0) {
            let mut sb = tr.text.clone();
            strbuf::trim(&mut sb);
            error!("empty trailer token in trailer '{}'", b(&sb));
            continue;
        }
        let (token, value, conf) = parse_trailer(config, &tr.text, separator_pos);
        let mut conf = conf.clone();
        if tr.where_ != TrailerWhere::Default {
            conf.where_ = tr.where_;
        }
        if tr.if_exists != TrailerIfExists::Default {
            conf.if_exists = tr.if_exists;
        }
        if tr.if_missing != TrailerIfMissing::Default {
            conf.if_missing = tr.if_missing;
        }
        args.push(ArgItem { token, value, conf });
    }
}

/// Returns 0, or -1 after complaining about the first bad argument.
pub fn validate_trailer_args(cli_args: &[Vec<u8>]) -> i32 {
    let cl_separators = config().cl_separators();
    for txt in cli_args {
        if txt.is_empty() {
            return error!("empty --trailer argument");
        }
        if find_separator(txt, &cl_separators) == Some(0) {
            return error!("invalid trailer '{}': missing key before separator", b(txt));
        }
    }
    0
}

/// The offset of the line after the one at `pos`.
fn next_line(buf: &[u8], pos: usize) -> usize {
    buf[pos..].iter().position(|&c| c == b'\n').map_or(buf.len(), |i| pos + i + 1)
}

/// Return the position of the start of the last line of `buf[..len]`. If len
/// is 0, there is none.
fn last_line(buf: &[u8], len: usize) -> Option<usize> {
    // Skip the last character, because if the last character is a newline, it
    // is considered as part of the last line anyway.
    let end = len.checked_sub(1)?;
    Some(buf[..end].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1))
}

/// `wt_status_locate_end()` of wt-status.c, until that is ported.
fn locate_end(s: &[u8], len: usize) -> usize {
    let mut pattern = xstrfmt!("\n{} ", b(&comment_line_str()));
    pattern.extend_from_slice(b"------------------------ >8 ------------------------\n");
    if s.starts_with(&pattern[1..]) {
        return 0;
    }
    s.windows(pattern.len()).position(|w| w == pattern).map_or(len, |p| len.min(p + 1))
}

/// `ignored_log_message_bytes()` of commit.c, until that is ported.
fn ignored_bytes(buf: &[u8], len: usize) -> usize {
    let comment = comment_line_str();
    let mut boc = 0;
    let mut bol = 0;
    let mut in_old_conflicts_block = false;
    let cutoff = locate_end(buf, len);
    while bol < cutoff {
        if buf[bol..cutoff].starts_with(&comment) || buf[bol] == b'\n' {
            // is this the first of the run of comments?
            if boc == 0 {
                boc = bol;
            }
        } else if buf[bol..].starts_with(b"Conflicts:\n") {
            in_old_conflicts_block = true;
            if boc == 0 {
                boc = bol;
            }
        } else if in_old_conflicts_block && buf[bol] == b'\t' {
            // a pathname in the conflicts block
        } else if boc != 0 {
            // the previous was not trailing comment
            boc = 0;
            in_old_conflicts_block = false;
        }
        bol = next_line(&buf[..len], bol);
    }
    if boc != 0 { len - boc } else { len - cutoff }
}

/// Find the end of the log message as an offset from the start of the input
/// (where callers of this function are interested in looking for a trailers
/// block in the same input). We have to consider two categories of content
/// that can come at the end of the input which we want to ignore (because they
/// don't belong in the log message):
///
/// (1) the "patch part" which begins with a "---" divider and has patch
/// information (like the output of git-format-patch), and
///
/// (2) any trailing comment lines, blank lines like in the output of "git
/// commit -v", or stuff below the "cut" (scissor) line.
fn find_end_of_log_message(input: &[u8], no_divider: bool) -> usize {
    // Assume the naive end of the input is already what we want.
    let mut end = input.len();
    // Optionally skip over any patch part ("---" line and below).
    if !no_divider {
        let mut s = 0;
        while s < input.len() {
            if input[s..].strip_prefix(b"---").and_then(<[u8]>::first).is_some_and(|&c| isspace(c)) {
                end = s;
                break;
            }
            s = next_line(input, s);
        }
    }
    // Skip over other ignorable bits.
    end - ignored_bytes(input, end)
}

/// Return the position of the first trailer line or len if there are no
/// trailers.
fn find_trailer_block_start(config: &TrailerConfig, buf: &[u8], len: usize) -> usize {
    let comment = comment_line_str();
    let mut only_spaces = true;
    let mut recognized_prefix = false;
    let (mut trailer_lines, mut non_trailer_lines) = (0, 0);
    // Number of possible continuation lines encountered. This will be reset to
    // 0 if we encounter a trailer (since those lines are to be considered
    // continuations of that trailer), and added to non_trailer_lines if we
    // encounter a non-trailer (since those lines are to be considered
    // non-trailers).
    let mut possible_continuation_lines = 0;

    // The first paragraph is the title and cannot be trailers
    let mut end_of_title = 0;
    while end_of_title < len {
        if !buf[end_of_title..len].starts_with(&comment) && is_blank_line(&buf[end_of_title..]) {
            break;
        }
        end_of_title = next_line(buf, end_of_title);
    }

    // Get the start of the trailers by looking starting from the end for a
    // blank line before a set of non-blank lines that (i) are all trailers, or
    // (ii) contains at least one Git-generated trailer and consists of at
    // least 25% trailers.
    let mut next = last_line(buf, len);
    while let Some(l) = next.filter(|&l| l >= end_of_title) {
        next = last_line(buf, l);
        let bol = &buf[l..];
        if buf[l..len].starts_with(&comment) {
            non_trailer_lines += possible_continuation_lines;
            possible_continuation_lines = 0;
            continue;
        }
        if is_blank_line(bol) {
            if only_spaces {
                continue;
            }
            non_trailer_lines += possible_continuation_lines;
            if recognized_prefix && trailer_lines * 3 >= non_trailer_lines
                || trailer_lines != 0 && non_trailer_lines == 0
            {
                return next_line(buf, l);
            }
            return len;
        }
        only_spaces = false;
        if GIT_GENERATED_PREFIXES.iter().any(|p| bol.starts_with(p)) {
            trailer_lines += 1;
            possible_continuation_lines = 0;
            recognized_prefix = true;
            continue;
        }
        let starts_with_space = isspace(bol[0]);
        match find_separator(bol, &config.separators).filter(|&pos| pos >= 1 && !starts_with_space) {
            Some(separator_pos) => {
                trailer_lines += 1;
                possible_continuation_lines = 0;
                recognized_prefix = recognized_prefix || config.matching(bol, separator_pos).is_some();
            }
            None if starts_with_space => possible_continuation_lines += 1,
            None => {
                non_trailer_lines += 1 + possible_continuation_lines;
                possible_continuation_lines = 0;
            }
        }
    }
    len
}

fn unfold_value(val: &mut Vec<u8>) {
    let mut out = Vec::with_capacity(val.len());
    let mut rest = &val[..];
    while let Some((&c, tail)) = rest.split_first() {
        rest = tail;
        if c == b'\n' {
            // Collapse continuation down to a single space.
            rest = &rest[rest.iter().take_while(|&&c| isspace(c)).count()..];
            out.push(b' ');
        } else {
            out.push(c);
        }
    }
    // Empty lines may have left us with whitespace cruft at the edges
    strbuf::trim(&mut out);
    *val = out;
}

fn trailer_block_get(opts: &ProcessTrailerOptions<'_>, text: &[u8]) -> TrailerBlock {
    let config = config();
    let end = find_end_of_log_message(text, opts.no_divider);
    let start = find_trailer_block_start(&config, text, end);
    let mut trailers: Vec<Vec<u8>> = Vec::new();
    let mut last_is_trailer = false;
    for line in text[start..end].split_inclusive(|&c| c == b'\n') {
        match trailers.last_mut() {
            Some(last) if last_is_trailer && isspace(line[0]) => last.extend_from_slice(line),
            _ => {
                last_is_trailer = find_separator(line, &config.separators) >= Some(1);
                trailers.push(line.to_vec());
            }
        }
    }
    TrailerBlock {
        blank_line_before_trailer: last_line(text, start).is_some_and(|l| is_blank_line(&text[l..])),
        start,
        end,
        trailers,
    }
}

/// Finds the trailers of `text`, and parses them into the returned list.
pub fn parse_trailers(opts: &ProcessTrailerOptions<'_>, text: &[u8]) -> (TrailerBlock, Vec<TrailerItem>) {
    let text = cstr(text);
    let config = config();
    let comment = comment_line_str();
    let block = trailer_block_get(opts, text);
    let mut items = Vec::new();
    for trailer in block.trailers.iter().filter(|t| !t.starts_with(&comment)) {
        let separator_pos = find_separator(trailer, &config.separators);
        if separator_pos >= Some(1) {
            let (token, mut value, _) = parse_trailer(&config, trailer, separator_pos);
            if opts.unfold {
                unfold_value(&mut value);
            }
            items.push(TrailerItem { token: Some(token), value });
        } else if !opts.only_trailers {
            let value = trailer.strip_suffix(b"\n").unwrap_or(trailer).to_vec();
            items.push(TrailerItem { token: None, value });
        }
    }
    (block, items)
}

pub fn format_trailers(opts: &ProcessTrailerOptions<'_>, trailers: &[TrailerItem], out: &mut Vec<u8>) {
    let config = config();
    let origlen = out.len();
    for item in trailers {
        let Some(tok) = &item.token else {
            if opts.only_trailers {
                continue;
            }
            if let Some(separator) = opts.separator.as_ref().filter(|_| out.len() != origlen) {
                out.extend_from_slice(separator);
            }
            out.extend_from_slice(&item.value);
            if opts.separator.is_some() {
                strbuf::rtrim(out);
            } else {
                out.push(b'\n');
            }
            continue;
        };
        // Skip key/value pairs where the value was empty. This can happen from
        // trailers specified without a separator, like `--trailer
        // "Reviewed-by"` (no corresponding value).
        if opts.trim_empty && item.value.is_empty() || opts.filter.is_some_and(|filter| !filter(tok)) {
            continue;
        }
        if let Some(separator) = opts.separator.as_ref().filter(|_| out.len() != origlen) {
            out.extend_from_slice(separator);
        }
        if !opts.value_only {
            out.extend_from_slice(tok);
        }
        if !opts.key_only && !opts.value_only {
            match &opts.key_value_separator {
                Some(separator) => out.extend_from_slice(separator),
                None => {
                    let last = tok.iter().rfind(|&&c| !isspace(c));
                    if last.is_some_and(|c| !config.separators.contains(c)) {
                        out.push(config.separators.first().copied().unwrap_or(0));
                        out.push(b' ');
                    }
                }
            }
        }
        if !opts.key_only {
            out.extend_from_slice(&item.value);
        }
        if opts.separator.is_none() {
            out.push(b'\n');
        }
    }
}

/// Formats the trailers of a commit message into `out`.
pub fn format_trailers_from_commit(opts: &ProcessTrailerOptions<'_>, msg: &[u8], out: &mut Vec<u8>) {
    let (block, items) = parse_trailers(opts, msg);
    // If we want the whole block untouched, we can take the fast path.
    if !opts.only_trailers
        && !opts.unfold
        && opts.filter.is_none()
        && opts.separator.is_none()
        && !opts.key_only
        && !opts.value_only
        && opts.key_value_separator.is_none()
    {
        out.extend_from_slice(&msg[block.start..block.end]);
    } else {
        format_trailers(opts, &items, out);
    }
}

/// `struct trailer_iterator`: walks over the trailers of a commit message.
pub struct TrailerIterator {
    /// The line before being parsed. If it fails to parse as a trailer, then
    /// `key` is the entire line and `val` is empty.
    pub raw: Vec<u8>,
    pub key: Vec<u8>,
    /// Always unfolded.
    pub val: Vec<u8>,
    rest: std::vec::IntoIter<Vec<u8>>,
}

impl TrailerIterator {
    pub fn new(msg: &[u8]) -> TrailerIterator {
        let opts = ProcessTrailerOptions { no_divider: true, ..ProcessTrailerOptions::default() };
        let rest = trailer_block_get(&opts, cstr(msg)).trailers.into_iter();
        TrailerIterator { raw: Vec::new(), key: Vec::new(), val: Vec::new(), rest }
    }

    /// Fills in the next trailer. Returns false if there is none.
    pub fn advance(&mut self) -> bool {
        let Some(line) = self.rest.next() else { return false };
        let config = config();
        let (key, val, _) = parse_trailer(&config, &line, find_separator(&line, &config.separators));
        (self.raw, self.key, self.val) = (line, key, val);
        unfold_value(&mut self.val);
        true
    }
}

/// Creates `git-interpret-trailers-XXXXXX` in the same directory as `file`.
/// Complains on failure.
pub fn trailer_create_in_place_tempfile(file: &[u8]) -> Option<Tempfile> {
    let Some(st) = stat(file) else {
        error_errno!("could not stat {}", b(file));
        return None;
    };
    let mode = st.st_mode;
    if mode & libc::S_IFMT != libc::S_IFREG {
        error!("file {} is not a regular file", b(file));
        return None;
    }
    if mode & libc::S_IWUSR == 0 {
        error!("file {} is not writable by user", b(file));
        return None;
    }
    // Create temporary file in the same directory as the original
    let dir = file.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
    let template = [&file[..dir], b"git-interpret-trailers-XXXXXX"].concat();
    mks_tempfile_sm(&template, 0, mode.into())
}

/// Appends `input` to `out`, with its trailers changed according to `opts` and
/// `new_trailers`.
pub fn process_trailers(
    opts: &ProcessTrailerOptions<'_>,
    new_trailers: &[NewTrailerItem],
    input: &[u8],
    out: &mut Vec<u8>,
) {
    let (block, mut items) = parse_trailers(opts, input);
    // Print the lines before the trailer block
    if !opts.only_trailers {
        out.extend_from_slice(&input[..block.start]);
        if !block.blank_line_before_trailer {
            out.push(b'\n');
        }
    }
    if !opts.only_input {
        let config = config();
        let mut args = parse_trailers_from_config(&config);
        parse_trailers_from_command_line_args(&mut args, &config, new_trailers);
        process_trailers_lists(&mut items, args);
    }
    // Print trailer block.
    format_trailers(opts, &items, out);
    // Print the lines after the trailer block as is.
    if !opts.only_trailers {
        out.extend_from_slice(&input[block.end..]);
    }
}

/// Appends trailers in the format of `--trailer` to a message. Returns -1
/// after complaining about an empty one.
pub fn amend_strbuf_with_trailers(buf: &mut Vec<u8>, trailer_args: &[Vec<u8>]) -> i32 {
    if trailer_args.iter().any(Vec::is_empty) {
        return error!("empty --trailer argument");
    }
    let new: Vec<_> =
        trailer_args.iter().map(|text| NewTrailerItem { text: text.clone(), ..NewTrailerItem::default() }).collect();
    let opts = ProcessTrailerOptions { no_divider: true, ..ProcessTrailerOptions::default() };
    let mut out = Vec::new();
    process_trailers(&opts, &new, buf, &mut out);
    *buf = out;
    0
}

fn write_file_in_place(path: &[u8], buf: &[u8]) -> i32 {
    let Some(mut tempfile) = trailer_create_in_place_tempfile(path) else { return -1 };
    if !write_in_full(tempfile.fd(), buf) {
        return error_errno!("could not write to temporary file");
    }
    if !tempfile.rename(path) {
        return error_errno!("could not rename temporary file to {}", b(path));
    }
    0
}

/// [`amend_strbuf_with_trailers`] for a file. Returns 0 on success.
pub fn amend_file_with_trailers(path: &[u8], trailer_args: &[Vec<u8>]) -> i32 {
    if trailer_args.is_empty() {
        return 0;
    }
    if validate_trailer_args(trailer_args) != 0 {
        return -1;
    }
    let mut buf = Vec::new();
    if strbuf::read_file(&mut buf, path) < 0 {
        return error_errno!("could not read '{}'", b(path));
    }
    amend_strbuf_with_trailers(&mut buf, trailer_args);
    write_file_in_place(path, &buf)
}
