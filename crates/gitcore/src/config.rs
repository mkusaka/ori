//! Configuration files. Ported from config.c.
//
// Copyright (C) Linus Torvalds, 2005
// Copyright (C) Johannes Schindelin, 2005

use crate::abspath::{absolute_path, is_absolute_path, is_dir_sep, realpath};
use crate::ctype::{isalnum, isalpha, isspace};
use crate::exec_cmd::system_path;
use crate::hash::ObjectId;
use crate::lockfile::LockFile;
use crate::mmap::{Mmap, mmap_os_err};
use crate::parse::*;
use crate::path::*;
use crate::quote::{sq_dequote_step, sq_quote_buf, sq_quote_buf_pretty};
use crate::refs::REF_ISSYMREF;
use crate::regex::{REG_EXTENDED, Regex};
use crate::repository::Repository;
use crate::stdio;
use crate::strbuf;
use crate::usage::{b, errno, set_errno};
use crate::wildmatch::{WM_CASEFOLD, WM_PATHNAME, wildmatch};
use crate::wrapper::*;
use crate::{environment, trace2};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConfigScope {
    #[default]
    Unknown,
    System,
    Global,
    Local,
    Worktree,
    Command,
    Submodule,
}

impl ConfigScope {
    pub fn name(self) -> &'static str {
        match self {
            ConfigScope::System => "system",
            ConfigScope::Global => "global",
            ConfigScope::Local => "local",
            ConfigScope::Worktree => "worktree",
            ConfigScope::Command => "command",
            ConfigScope::Submodule => "submodule",
            ConfigScope::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConfigOrigin {
    #[default]
    Unknown,
    Blob,
    File,
    Stdin,
    SubmoduleBlob,
    Cmdline,
}

impl ConfigOrigin {
    pub fn name(self) -> &'static str {
        match self {
            ConfigOrigin::Blob => "blob",
            ConfigOrigin::File => "file",
            ConfigOrigin::Stdin => "standard input",
            ConfigOrigin::SubmoduleBlob => "submodule-blob",
            ConfigOrigin::Cmdline => "command line",
            ConfigOrigin::Unknown => BUG!("unknown config origin type"),
        }
    }
}

/// Where a key-value pair came from.
#[derive(Clone, Debug)]
pub struct KeyValueInfo {
    pub filename: Option<Rc<[u8]>>,
    pub linenr: i32,
    pub origin_type: ConfigOrigin,
    pub scope: ConfigScope,
}

impl Default for KeyValueInfo {
    fn default() -> KeyValueInfo {
        KeyValueInfo { filename: None, linenr: -1, origin_type: ConfigOrigin::Unknown, scope: ConfigScope::Unknown }
    }
}

impl KeyValueInfo {
    /// `kvi_from_param()`.
    pub fn from_param() -> KeyValueInfo {
        KeyValueInfo { origin_type: ConfigOrigin::Cmdline, scope: ConfigScope::Command, ..KeyValueInfo::default() }
    }
}

/// Receives a normalized key, its value (`None` for a bare key) and origin.
/// A negative result is an error.
pub type ConfigFn<'a> = dyn FnMut(&[u8], Option<&[u8]>, &KeyValueInfo) -> i32 + 'a;

// Negated by git_config_parse_key().
pub const CONFIG_INVALID_KEY: i32 = 1;
pub const CONFIG_NO_SECTION_OR_NAME: i32 = 2;
pub const CONFIG_NO_LOCK: i32 = -1;
pub const CONFIG_INVALID_FILE: i32 = 3;
pub const CONFIG_NO_WRITE: i32 = 4;
pub const CONFIG_NOTHING_SET: i32 = 5;
pub const CONFIG_INVALID_PATTERN: i32 = 6;
pub const CONFIG_GENERIC_ERROR: i32 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigEvent {
    Section,
    Entry,
    Whitespace,
    Comment,
    Eof,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigErrorAction {
    Die,
    Error,
    Silent,
}

#[derive(Default, Clone, Debug)]
pub struct GitConfigSource {
    pub use_stdin: bool,
    pub file: Option<Vec<u8>>,
    pub blob: Option<Vec<u8>>,
    pub scope: ConfigScope,
}

#[derive(Default, Clone, Debug)]
pub struct ConfigOptions {
    pub respect_includes: bool,
    pub ignore_repo: bool,
    pub ignore_worktree: bool,
    pub ignore_cmdline: bool,
    pub system_gently: bool,
    /// Include all `includeIf.hasconfig:remote.*.url` files, verifying that
    /// they do not configure remote URLs themselves.
    pub(crate) unconditional_remote_url: bool,
    pub commondir: Option<Vec<u8>>,
    pub git_dir: Option<Vec<u8>>,
}

type EventFn<'a> = dyn FnMut(ConfigEvent, usize, usize, &ConfigSource<'_>) -> i32 + 'a;

/// Parser hooks used when rewriting a file.
#[derive(Default)]
pub struct ParseOptions<'a> {
    pub event_fn: Option<&'a mut EventFn<'a>>,
    pub error_action: Option<ConfigErrorAction>,
}

/// Parser state. The input is read completely before parsing starts.
pub struct ConfigSource<'a> {
    buf: &'a [u8],
    pos: usize,
    origin_type: ConfigOrigin,
    name: &'a [u8],
    default_error_action: ConfigErrorAction,
    linenr: i32,
    eof: bool,
    total_len: usize,
    value: Vec<u8>,
    var: Vec<u8>,
    subsection_case_sensitive: bool,
}

pub fn config_error_nonbool(var: &[u8]) -> i32 {
    error!("missing value for '{}'", b(var))
}

// Includes.

const MAX_INCLUDE_DEPTH: i32 = 10;

struct IncludeData<'a> {
    depth: i32,
    opts: &'a ConfigOptions,
    config_source: Option<&'a GitConfigSource>,
    repo: Option<&'static Repository>,
    remote_urls: Option<Vec<Vec<u8>>>,
    /// Within a file included because of a remote URL.
    forbid_remote_url: bool,
}

fn handle_path_include(
    kvi: &KeyValueInfo,
    path: Option<&[u8]>,
    inc: &mut IncludeData<'_>,
    f: &mut ConfigFn<'_>,
) -> i32 {
    let Some(path) = path else { return config_error_nonbool(b"include.path") };
    let Some(mut expanded) = interpolate_path(path, false) else {
        return error!("could not expand include path '{}'", b(path));
    };
    // Relative paths are relative to the including file.
    if !is_absolute_path(&expanded) {
        let (ConfigOrigin::File, Some(from)) = (kvi.origin_type, &kvi.filename) else {
            return error!("relative config includes must come from files");
        };
        if let Some(slash) = from.iter().rposition(|&c| is_dir_sep(c)) {
            expanded = [&from[..=slash], &expanded].concat();
        }
    }
    let mut ret = 0;
    if access_or_die(&expanded, libc::R_OK, false) == 0 {
        inc.depth += 1;
        if inc.depth > MAX_INCLUDE_DEPTH {
            die!(
                "exceeded maximum include depth ({}) while including\n\t{}\nfrom\n\t{}\nThis might be due to circular includes.",
                MAX_INCLUDE_DEPTH,
                b(&expanded),
                b(kvi.filename.as_deref().unwrap_or(b"the command line"))
            );
        }
        ret = git_config_from_file_with_options(
            &mut |var, value, kvi| git_config_include(var, value, kvi, inc, f),
            &expanded,
            kvi.scope,
            ParseOptions::default(),
        );
        inc.depth -= 1;
    }
    ret
}

fn add_trailing_starstar_for_dir(pat: &mut Vec<u8>) {
    if pat.last().is_some_and(|&c| is_dir_sep(c)) {
        pat.extend_from_slice(b"**");
    }
}

/// Returns the length of the prefix to match literally, or `None` on error.
fn prepare_include_condition_pattern(kvi: &KeyValueInfo, pat: &mut Vec<u8>) -> Option<usize> {
    let mut prefix = 0;
    if let Some(expanded) = interpolate_path(pat, true) {
        *pat = expanded;
    }
    if pat.first() == Some(&b'.') && pat.get(1).is_some_and(|&c| is_dir_sep(c)) {
        let (ConfigOrigin::File, Some(from)) = (kvi.origin_type, &kvi.filename) else {
            error!("relative config include conditionals must come from files");
            return None;
        };
        let path = realpath(from);
        let slash = path.iter().rposition(|&c| is_dir_sep(c)).unwrap_or_else(|| BUG!("how is this possible?"));
        pat.splice(0..1, path[..slash].iter().copied());
        prefix = slash + 1;
    } else if !is_absolute_path(pat) {
        pat.splice(0..0, *b"**/");
    }
    add_trailing_starstar_for_dir(pat);
    Some(prefix)
}

fn include_by_path(kvi: &KeyValueInfo, path: Option<&[u8]>, cond: &[u8], icase: bool) -> bool {
    let Some(path) = path else { return false };
    let mut text = realpath(path);
    let mut pattern = cond.to_vec();
    // Upstream treats the error as "true" here (it returns a negative value).
    let Some(prefix) = prepare_include_condition_pattern(kvi, &mut pattern) else { return true };
    let flags = WM_PATHNAME | if icase { WM_CASEFOLD } else { 0 };
    let matches = |text: &[u8]| {
        if prefix > 0 {
            if text.len() < prefix {
                return None;
            }
            let (p, t) = (&pattern[..prefix], &text[..prefix]);
            if if icase { !p.eq_ignore_ascii_case(t) } else { p != t } {
                return None;
            }
        }
        Some(wildmatch(&pattern[prefix..], &text[prefix..], flags))
    };
    match matches(&text) {
        None => false,
        Some(true) => true,
        Some(false) => {
            // The path may have been given through a symbolic link.
            text = absolute_path(path);
            matches(&text) == Some(true)
        }
    }
}

fn include_by_branch(data: &IncludeData<'_>, cond: &[u8]) -> bool {
    let Some(repo) = data.repo else { return false };
    if repo.ref_storage_format.get() == crate::repository::RefStorageFormat::Unknown {
        return false;
    }
    let Ok(head) = crate::refs::get_main_ref_store(repo).resolve_ref_unsafe(b"HEAD", 0) else { return false };
    let Some(shortname) = head.name.strip_prefix(b"refs/heads/").filter(|_| head.flags & REF_ISSYMREF != 0) else {
        return false;
    };
    let mut pattern = cond.to_vec();
    add_trailing_starstar_for_dir(&mut pattern);
    wildmatch(&pattern, shortname, WM_PATHNAME)
}

fn include_by_hostname(cond: &[u8]) -> bool {
    crate::wrapper::gethostname().is_some_and(|host| wildmatch(cond, &host, 0))
}

fn is_remote_url_key(var: &[u8]) -> bool {
    matches!(parse_config_key(var, b"remote"), Some((Some(_), b"url")))
}

fn include_by_remote_url(inc: &mut IncludeData<'_>, cond: &[u8]) -> bool {
    if inc.opts.unconditional_remote_url {
        return true;
    }
    if inc.remote_urls.is_none() {
        let mut opts = inc.opts.clone();
        opts.unconditional_remote_url = true;
        let mut urls = Vec::new();
        config_with_options(
            &mut |var, value, _| {
                if let (true, Some(value)) = (is_remote_url_key(var), value) {
                    urls.push(value.to_vec());
                }
                0
            },
            inc.config_source,
            inc.repo,
            &opts,
        );
        inc.remote_urls = Some(urls);
    }
    inc.remote_urls.iter().flatten().any(|url| wildmatch(cond, url, WM_PATHNAME))
}

fn include_condition_is_true(kvi: &KeyValueInfo, inc: &mut IncludeData<'_>, cond: &[u8]) -> bool {
    let opts = inc.opts;
    let work_tree = || inc.repo.and_then(Repository::work_tree);
    if let Some(c) = cond.strip_prefix(b"gitdir:") {
        include_by_path(kvi, opts.git_dir.as_deref(), c, false)
    } else if let Some(c) = cond.strip_prefix(b"gitdir/i:") {
        include_by_path(kvi, opts.git_dir.as_deref(), c, true)
    } else if let Some(c) = cond.strip_prefix(b"worktree:") {
        include_by_path(kvi, work_tree(), c, false)
    } else if let Some(c) = cond.strip_prefix(b"worktree/i:") {
        include_by_path(kvi, work_tree(), c, true)
    } else if let Some(c) = cond.strip_prefix(b"onbranch:") {
        include_by_branch(inc, c)
    } else if let Some(c) = cond.strip_prefix(b"hasconfig:remote.*.url:") {
        include_by_remote_url(inc, c)
    } else if let Some(c) = cond.strip_prefix(b"hostname:") {
        include_by_hostname(c)
    } else {
        // Unknown conditions are always false.
        false
    }
}

fn git_config_include(
    var: &[u8],
    value: Option<&[u8]>,
    kvi: &KeyValueInfo,
    inc: &mut IncludeData<'_>,
    f: &mut ConfigFn<'_>,
) -> i32 {
    // Include directives are passed along as well, so they can be queried.
    let mut ret = if inc.forbid_remote_url {
        if is_remote_url_key(var) {
            die!(
                "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url"
            );
        }
        0
    } else {
        f(var, value, kvi)
    };
    if ret < 0 {
        return ret;
    }
    if var == b"include.path" {
        ret = handle_path_include(kvi, value, inc, f);
    }
    if let Some((Some(cond), key)) = parse_config_key(var, b"includeif")
        && include_condition_is_true(kvi, inc, cond)
        && key == b"path"
    {
        let old = inc.forbid_remote_url;
        if inc.opts.unconditional_remote_url {
            inc.forbid_remote_url = true;
        }
        ret = handle_path_include(kvi, value, inc, f);
        inc.forbid_remote_url = old;
    }
    ret
}

// Command-line and environment parameters.

const CONFIG_DATA_ENVIRONMENT: &str = "GIT_CONFIG_PARAMETERS";
const CONFIG_COUNT_ENVIRONMENT: &str = "GIT_CONFIG_COUNT";

pub fn git_config_append_parameter(env: &mut Vec<u8>, key: &[u8], value: Option<&[u8]>) {
    if !env.is_empty() {
        env.push(b' ');
    }
    sq_quote_buf(env, key);
    env.push(b'=');
    if let Some(value) = value {
        sq_quote_buf(env, value);
    }
}

fn git_config_push_split_parameter(key: &[u8], value: Option<&[u8]>) {
    let mut env = getenv(CONFIG_DATA_ENVIRONMENT).unwrap_or_default();
    git_config_append_parameter(&mut env, key, value);
    setenv(CONFIG_DATA_ENVIRONMENT, &env);
}

/// `-c key[=value]`. The first `=` ends the key, so subsections with an equals
/// sign need [`git_config_push_env`].
pub fn git_config_push_parameter(text: &[u8]) {
    match text.iter().position(|&c| c == b'=') {
        Some(i) => git_config_push_split_parameter(&text[..i], Some(&text[i + 1..])),
        None => git_config_push_split_parameter(text, None),
    }
}

/// `--config-env=key=ENVVAR`.
pub fn git_config_push_env(spec: &[u8]) {
    let Some(i) = spec.iter().rposition(|&c| c == b'=') else {
        die!("invalid config format: {}", b(spec));
    };
    let (key, env_name) = (&spec[..i], &spec[i + 1..]);
    if env_name.is_empty() {
        die!("missing environment variable name for configuration '{}'", b(key));
    }
    let Some(value) = getenv(env_name) else {
        die!("missing environment variable '{}' for configuration '{}'", b(env_name), b(key));
    };
    git_config_push_split_parameter(key, Some(&value));
}

fn iskeychar(c: u8) -> bool {
    isalnum(c) || c == b'-'
}

/// Checks a key and splits it. Returns the key with lower-cased section and
/// variable names and the length of the section part, or a negative code.
fn do_parse_config_key(key: &[u8], quiet: bool) -> Result<(Vec<u8>, usize), i32> {
    let baselen = match key.iter().rposition(|&c| c == b'.') {
        None | Some(0) => {
            if !quiet {
                error!("key does not contain a section: {}", b(key));
            }
            return Err(-CONFIG_NO_SECTION_OR_NAME);
        }
        Some(i) => i,
    };
    if baselen + 1 == key.len() {
        if !quiet {
            error!("key does not contain variable name: {}", b(key));
        }
        return Err(-CONFIG_NO_SECTION_OR_NAME);
    }
    let mut store = Vec::with_capacity(key.len());
    let mut dot = false;
    for (i, &c) in key.iter().enumerate() {
        let mut out = c;
        if c == b'.' {
            dot = true;
        }
        // The subsection is left untouched.
        if !dot || i > baselen {
            if !iskeychar(c) || (i == baselen + 1 && !isalpha(c)) {
                if !quiet {
                    error!("invalid key: {}", b(key));
                }
                return Err(-CONFIG_INVALID_KEY);
            }
            out = c.to_ascii_lowercase();
        } else if c == b'\n' {
            if !quiet {
                error!("invalid key (newline): {}", b(key));
            }
            return Err(-CONFIG_INVALID_KEY);
        }
        store.push(out);
    }
    Ok((store, baselen))
}

pub fn git_config_parse_key(key: &[u8]) -> Result<(Vec<u8>, usize), i32> {
    do_parse_config_key(key, false)
}

pub fn git_config_key_is_valid(key: &[u8]) -> bool {
    do_parse_config_key(key, true).is_ok()
}

fn config_parse_pair(key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo, f: &mut ConfigFn<'_>) -> i32 {
    if key.is_empty() {
        return error!("empty config key");
    }
    match git_config_parse_key(key) {
        Ok((name, _)) if f(&name, value, kvi) >= 0 => 0,
        _ => -1,
    }
}

pub fn git_config_parse_parameter(text: &[u8], f: &mut ConfigFn<'_>) -> i32 {
    let (key, value) = match text.iter().position(|&c| c == b'=') {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => (text, None),
    };
    if key.is_empty() {
        return error!("bogus config parameter: {}", b(text));
    }
    config_parse_pair(key, value, &KeyValueInfo::from_param(), f)
}

fn parse_config_env_list(env: &[u8], kvi: &KeyValueInfo, f: &mut ConfigFn<'_>) -> i32 {
    let bogus = || error!("bogus format in {}", CONFIG_DATA_ENVIRONMENT);
    let mut cur = env;
    while !cur.is_empty() {
        let Some((key, rest)) = sq_dequote_step(cur) else { return bogus() };
        let mut next = rest;
        match rest {
            // Old style: 'key=value'.
            None => {
                if git_config_parse_parameter(&key, f) < 0 {
                    return -1;
                }
            }
            Some(r) if r.first().is_some_and(|&c| isspace(c)) => {
                if git_config_parse_parameter(&key, f) < 0 {
                    return -1;
                }
            }
            // New style: 'key'='value', or 'key'= for an implicit boolean.
            Some([b'=', r @ ..]) => {
                let value;
                if r.first() == Some(&b'\'') {
                    let Some((v, after)) = sq_dequote_step(r) else { return bogus() };
                    if after.is_some_and(|a| !a.first().is_some_and(|&c| isspace(c))) {
                        return bogus();
                    }
                    value = Some(v);
                    next = after;
                } else if r.first().is_none_or(|&c| isspace(c)) {
                    value = None;
                    next = Some(r);
                } else {
                    return bogus();
                }
                if config_parse_pair(&key, value.as_deref(), kvi, f) < 0 {
                    return -1;
                }
            }
            Some(_) => return bogus(),
        }
        cur = next.unwrap_or(b"");
        while cur.first().is_some_and(|&c| isspace(c)) {
            cur = &cur[1..];
        }
    }
    0
}

pub fn git_config_from_parameters(f: &mut ConfigFn<'_>) -> i32 {
    let kvi = KeyValueInfo::from_param();
    if let Some(env) = getenv(CONFIG_COUNT_ENVIRONMENT) {
        let (count, used) = strtoumax(&env, 10);
        if used != env.len() {
            return error!("bogus count in {}", CONFIG_COUNT_ENVIRONMENT);
        }
        if count > i32::MAX as u64 {
            return error!("too many entries in {}", CONFIG_COUNT_ENVIRONMENT);
        }
        for i in 0..count {
            let name = format!("GIT_CONFIG_KEY_{i}");
            let Some(key) = getenv(&name) else { return error!("missing config key {}", name) };
            let name = format!("GIT_CONFIG_VALUE_{i}");
            let Some(value) = getenv(&name) else { return error!("missing config value {}", name) };
            if config_parse_pair(&key, Some(&value), &kvi, f) < 0 {
                return -1;
            }
        }
    }
    if let Some(env) = getenv(CONFIG_DATA_ENVIRONMENT)
        && parse_config_env_list(&env, &kvi, f) < 0
    {
        return -1;
    }
    0
}

// The parser.

struct EventData {
    previous_type: ConfigEvent,
    previous_offset: usize,
}

impl ConfigSource<'_> {
    pub fn var(&self) -> &[u8] {
        &self.var
    }

    fn fgetc(&mut self) -> Option<u8> {
        let c = self.buf.get(self.pos).copied();
        self.pos += usize::from(c.is_some());
        c
    }

    fn next_char(&mut self) -> u8 {
        let mut c = self.fgetc();
        if c == Some(b'\r') {
            c = self.fgetc();
            if c != Some(b'\n') {
                if c.is_some() {
                    self.pos -= 1;
                }
                c = Some(b'\r');
            }
        }
        if c.is_some() {
            self.total_len += 1;
            if self.total_len > i32::MAX as usize {
                // Absurdly long: the garbage value triggers a parse error.
                self.eof = true;
                return 0;
            }
        }
        match c {
            Some(c) => {
                self.linenr += i32::from(c == b'\n');
                c
            }
            None => {
                self.eof = true;
                self.linenr += 1;
                b'\n'
            }
        }
    }

    /// Reads a value into `self.value`; false on a syntax error.
    fn parse_value(&mut self) -> bool {
        let (mut quote, mut comment) = (false, false);
        let mut trim_len = 0;
        self.value.clear();
        loop {
            let mut c = self.next_char();
            if c == b'\n' {
                if quote {
                    self.linenr -= 1;
                    return false;
                }
                if trim_len != 0 {
                    self.value.truncate(trim_len);
                }
                return true;
            }
            if comment {
                continue;
            }
            if isspace(c) && !quote {
                if trim_len == 0 {
                    trim_len = self.value.len();
                }
                if !self.value.is_empty() {
                    self.value.push(c);
                }
                continue;
            }
            if !quote && (c == b';' || c == b'#') {
                comment = true;
                continue;
            }
            trim_len = 0;
            if c == b'\\' {
                c = match self.next_char() {
                    b'\n' => continue,
                    b't' => b'\t',
                    b'b' => 8,
                    b'n' => b'\n',
                    c @ (b'\\' | b'"') => c,
                    _ => return false,
                };
                self.value.push(c);
                continue;
            }
            if c == b'"' {
                quote = !quote;
                continue;
            }
            self.value.push(c);
        }
    }

    fn get_value(&mut self, kvi: &mut KeyValueInfo, f: &mut ConfigFn<'_>) -> i32 {
        let mut c;
        loop {
            c = self.next_char();
            if self.eof || !iskeychar(c) {
                break;
            }
            self.var.push(c.to_ascii_lowercase());
        }
        while c == b' ' || c == b'\t' {
            c = self.next_char();
        }
        let mut has_value = false;
        if c != b'\n' {
            if c != b'=' || !self.parse_value() {
                return -1;
            }
            has_value = true;
        }
        // The newline was consumed already; report the line just parsed.
        self.linenr -= 1;
        kvi.linenr = self.linenr;
        // C strings end at the first NUL.
        let cut = |v: &[u8]| v.iter().position(|&c| c == 0).unwrap_or(v.len());
        let value = has_value.then(|| &self.value[..cut(&self.value)]);
        let ret = f(&self.var[..cut(&self.var)], value, kvi);
        if ret >= 0 {
            self.linenr += 1;
        }
        ret
    }

    fn get_extended_base_var(&mut self, mut c: u8) -> i32 {
        self.subsection_case_sensitive = false;
        loop {
            if c == b'\n' {
                self.linenr -= 1;
                return -1;
            }
            c = self.next_char();
            if !isspace(c) {
                break;
            }
        }
        if c != b'"' {
            return -1;
        }
        self.var.push(b'.');
        loop {
            let mut c = self.next_char();
            if c == b'\n' {
                self.linenr -= 1;
                return -1;
            }
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                c = self.next_char();
                if c == b'\n' {
                    self.linenr -= 1;
                    return -1;
                }
            }
            self.var.push(c);
        }
        if self.next_char() != b']' { -1 } else { 0 }
    }

    fn get_base_var(&mut self) -> i32 {
        self.subsection_case_sensitive = true;
        loop {
            let c = self.next_char();
            if self.eof {
                return -1;
            }
            if c == b']' {
                return 0;
            }
            if isspace(c) {
                return self.get_extended_base_var(c);
            }
            if !iskeychar(c) && c != b'.' {
                return -1;
            }
            self.var.push(c.to_ascii_lowercase());
        }
    }

    fn do_event(&self, kind: ConfigEvent, data: &mut EventData, opts: &mut ParseOptions<'_>) -> i32 {
        let Some(event_fn) = &mut opts.event_fn else { return 0 };
        if kind == ConfigEvent::Whitespace && data.previous_type == kind {
            return 0;
        }
        // Except at the end, one character of the next event was consumed.
        let offset = if kind == ConfigEvent::Eof { self.pos } else { self.pos.wrapping_sub(1) };
        if data.previous_type != ConfigEvent::Eof
            && event_fn(data.previous_type, data.previous_offset, offset, self) < 0
        {
            return -1;
        }
        data.previous_type = kind;
        data.previous_offset = offset;
        0
    }

    fn parse(&mut self, f: &mut ConfigFn<'_>, kvi: &mut KeyValueInfo, opts: &mut ParseOptions<'_>) -> i32 {
        const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";
        let mut comment = false;
        let mut baselen = 0;
        let mut bom = Some(0);
        let mut ev = EventData { previous_type: ConfigEvent::Eof, previous_offset: 0 };
        loop {
            let c = self.next_char();
            if let Some(n) = bom.filter(|&n| n < UTF8_BOM.len()) {
                if c == UTF8_BOM[n] {
                    bom = Some(n + 1);
                    continue;
                }
                // A partial byte order mark is not tolerated.
                if n != 0 {
                    break;
                }
                bom = None;
            }
            if c == b'\n' {
                if self.eof {
                    return if self.do_event(ConfigEvent::Eof, &mut ev, opts) < 0 { -1 } else { 0 };
                }
                if self.do_event(ConfigEvent::Whitespace, &mut ev, opts) < 0 {
                    return -1;
                }
                comment = false;
                continue;
            }
            if comment {
                continue;
            }
            if isspace(c) {
                if self.do_event(ConfigEvent::Whitespace, &mut ev, opts) < 0 {
                    return -1;
                }
                continue;
            }
            if c == b'#' || c == b';' {
                if self.do_event(ConfigEvent::Comment, &mut ev, opts) < 0 {
                    return -1;
                }
                comment = true;
                continue;
            }
            if c == b'[' {
                if self.do_event(ConfigEvent::Section, &mut ev, opts) < 0 {
                    return -1;
                }
                self.var.clear();
                if self.get_base_var() < 0 || self.var.is_empty() {
                    break;
                }
                self.var.push(b'.');
                baselen = self.var.len();
                continue;
            }
            if !isalpha(c) {
                break;
            }
            if self.do_event(ConfigEvent::Entry, &mut ev, opts) < 0 {
                return -1;
            }
            self.var.truncate(baselen);
            self.var.push(c.to_ascii_lowercase());
            if self.get_value(kvi, f) < 0 {
                break;
            }
        }
        if self.do_event(ConfigEvent::Error, &mut ev, opts) < 0 {
            return -1;
        }
        let name = b(self.name);
        let line = self.linenr;
        let msg = match self.origin_type {
            ConfigOrigin::Blob => xstrfmt!(_("bad config line {} in blob {}"), line, name),
            ConfigOrigin::File => xstrfmt!(_("bad config line {} in file {}"), line, name),
            ConfigOrigin::Stdin => xstrfmt!(_("bad config line {} in standard input"), line),
            ConfigOrigin::SubmoduleBlob => xstrfmt!(_("bad config line {} in submodule-blob {}"), line, name),
            ConfigOrigin::Cmdline => xstrfmt!(_("bad config line {} in command line {}"), line, name),
            ConfigOrigin::Unknown => xstrfmt!(_("bad config line {} in {}"), line, name),
        };
        match opts.error_action.unwrap_or(self.default_error_action) {
            ConfigErrorAction::Die => die!("{}", b(&msg)),
            ConfigErrorAction::Error => error!("{}", b(&msg)),
            ConfigErrorAction::Silent => -1,
        }
    }
}

fn do_config_from(
    f: &mut ConfigFn<'_>,
    origin_type: ConfigOrigin,
    name: &[u8],
    buf: &[u8],
    default_error_action: ConfigErrorAction,
    scope: ConfigScope,
    mut opts: ParseOptions<'_>,
) -> i32 {
    let mut cs = ConfigSource {
        buf,
        pos: 0,
        origin_type,
        name,
        default_error_action,
        linenr: 1,
        eof: false,
        total_len: 0,
        value: Vec::with_capacity(1024),
        var: Vec::with_capacity(1024),
        subsection_case_sensitive: false,
    };
    let mut kvi = KeyValueInfo { filename: Some(name.into()), linenr: 1, origin_type, scope };
    cs.parse(f, &mut kvi, &mut opts)
}

fn git_config_from_stdin(f: &mut ConfigFn<'_>, scope: ConfigScope) -> i32 {
    let mut buf = Vec::new();
    let mut chunk = [0; 8192];
    let mut stdin = stdio::stdin();
    loop {
        match stdin.read(&mut chunk) {
            0 => break,
            n => buf.extend_from_slice(&chunk[..n]),
        }
    }
    drop(stdin);
    do_config_from(f, ConfigOrigin::Stdin, b"", &buf, ConfigErrorAction::Die, scope, ParseOptions::default())
}

pub fn git_config_from_file_with_options(
    f: &mut ConfigFn<'_>,
    filename: &[u8],
    scope: ConfigScope,
    opts: ParseOptions<'_>,
) -> i32 {
    let Some(fp) = fopen_or_warn(filename) else { return -1 };
    let mut buf = Vec::new();
    // A read error ends the input, as getc() returning EOF does.
    strbuf::read(&mut buf, fp.fd(), 0);
    drop(fp);
    do_config_from(f, ConfigOrigin::File, filename, &buf, ConfigErrorAction::Die, scope, opts)
}

pub fn git_config_from_file(f: &mut ConfigFn<'_>, filename: &[u8]) -> i32 {
    git_config_from_file_with_options(f, filename, ConfigScope::Unknown, ParseOptions::default())
}

pub fn git_config_from_mem(
    f: &mut ConfigFn<'_>,
    origin_type: ConfigOrigin,
    name: &[u8],
    buf: &[u8],
    scope: ConfigScope,
    opts: ParseOptions<'_>,
) -> i32 {
    do_config_from(f, origin_type, name, buf, ConfigErrorAction::Error, scope, opts)
}

pub fn git_config_from_blob_oid(
    f: &mut ConfigFn<'_>,
    name: &[u8],
    repo: &'static Repository,
    oid: &ObjectId,
    scope: ConfigScope,
) -> i32 {
    let Some((kind, buf)) = repo.objects().read_object(oid) else {
        return error!("unable to load config blob object '{}'", b(name));
    };
    if kind != crate::object::ObjectType::Blob {
        return error!("reference '{}' does not point to a blob", b(name));
    }
    git_config_from_mem(f, ConfigOrigin::Blob, name, &buf, scope, ParseOptions::default())
}

fn git_config_from_blob_ref(f: &mut ConfigFn<'_>, repo: &'static Repository, name: &[u8], scope: ConfigScope) -> i32 {
    match crate::object_name::repo_get_oid(repo, name) {
        Some(oid) => git_config_from_blob_oid(f, name, repo, &oid, scope),
        None => error!("unable to resolve config blob '{}'", b(name)),
    }
}

// Typed values.

fn die_bad_number(name: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> ! {
    let error_type = if errno() == libc::ERANGE { tr!("out of range") } else { tr!("invalid unit") };
    let (value, name) = (b(value.unwrap_or(b"")), b(name));
    let Some(f) = &kvi.filename else { die!("bad numeric config value '{value}' for '{name}': {error_type}") };
    let f = b(f);
    match kvi.origin_type {
        ConfigOrigin::Blob => die!("bad numeric config value '{value}' for '{name}' in blob {f}: {error_type}"),
        ConfigOrigin::File => die!("bad numeric config value '{value}' for '{name}' in file {f}: {error_type}"),
        ConfigOrigin::Stdin => die!("bad numeric config value '{value}' for '{name}' in standard input: {error_type}"),
        ConfigOrigin::SubmoduleBlob => {
            die!("bad numeric config value '{value}' for '{name}' in submodule-blob {f}: {error_type}")
        }
        ConfigOrigin::Cmdline => {
            die!("bad numeric config value '{value}' for '{name}' in command line {f}: {error_type}")
        }
        _ => die!("bad numeric config value '{value}' for '{name}' in {f}: {error_type}"),
    }
}

macro_rules! typed_value {
    ($($name:ident -> $ty:ty = $parse:ident;)*) => {$(
        pub fn $name(name: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> $ty {
            // A missing or empty value is an invalid number.
            if value.is_none() {
                set_errno(libc::EINVAL);
            }
            value.and_then($parse).unwrap_or_else(|| die_bad_number(name, value, kvi))
        }
    )*};
}
typed_value! {
    git_config_int -> i32 = git_parse_int;
    git_config_uint -> u32 = git_parse_uint;
    git_config_int64 -> i64 = git_parse_int64;
    git_config_ulong -> u64 = git_parse_ulong;
    git_config_ssize_t -> isize = git_parse_ssize_t;
    git_config_size_t -> usize = git_parse_size_t;
    git_config_double -> f64 = git_parse_double;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoolOrInt {
    Bool(bool),
    Int(i32),
}

impl BoolOrInt {
    pub fn as_int(self) -> i32 {
        match self {
            BoolOrInt::Bool(v) => i32::from(v),
            BoolOrInt::Int(v) => v,
        }
    }
}

pub fn git_config_bool_or_int(name: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> BoolOrInt {
    match git_parse_maybe_bool_text(value) {
        Some(v) => BoolOrInt::Bool(v),
        None => BoolOrInt::Int(git_config_int(name, value, kvi)),
    }
}

pub fn git_config_bool(name: &[u8], value: Option<&[u8]>) -> bool {
    git_parse_maybe_bool(value)
        .unwrap_or_else(|| die!("bad boolean config value '{}' for '{}'", b(value.unwrap_or(b"")), b(name)))
}

/// Stores a string value; negative if the value is missing.
pub fn git_config_string(dest: &mut Option<Vec<u8>>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    *dest = Some(value.to_vec());
    0
}

pub fn git_config_pathname(dest: &mut Option<Vec<u8>>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    let (value, optional) = match value.strip_prefix(b":(optional)") {
        Some(v) => (v, true),
        None => (value, false),
    };
    let Some(path) = interpolate_path(value, false) else {
        die!("failed to expand user dir in: '{}'", b(value));
    };
    *dest = if optional && is_missing_file(&path) { None } else { Some(path) };
    0
}

pub fn git_config_expiry_date(timestamp: &mut u64, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    match crate::date::parse_expiry_date(value) {
        Some(t) => {
            *timestamp = t;
            0
        }
        None => error!("'{}' for '{}' is not a valid timestamp", b(value), b(var)),
    }
}

pub fn git_config_color(dest: &mut Vec<u8>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some(value) = value else { return config_error_nonbool(var) };
    match crate::color::color_parse(value) {
        Some(c) => {
            *dest = c;
            0
        }
        None => -1,
    }
}

/// Parses `core.sharedRepository`. Ported from setup.c.
pub fn git_config_perm(var: &[u8], value: Option<&[u8]>) -> i32 {
    use crate::repository::*;
    let Some(value) = value else { return PERM_GROUP };
    match value {
        b"umask" => return PERM_UMASK,
        b"group" => return PERM_GROUP,
        b"all" | b"world" | b"everybody" => return PERM_EVERYBODY,
        _ => {}
    }
    let (i, used) = strtoimax(value, 8);
    if used != value.len() {
        return if git_config_bool(var, Some(value)) { PERM_GROUP } else { PERM_UMASK };
    }
    let i = i as i32;
    match i {
        PERM_UMASK => PERM_UMASK,
        OLD_PERM_GROUP => PERM_GROUP,
        OLD_PERM_EVERYBODY => PERM_EVERYBODY,
        _ => {
            if i & 0o600 != 0o600 {
                die!(
                    "problem with core.sharedRepository filemode value (0{:03o}).\nThe owner of files must always have read and write permissions.",
                    i
                );
            }
            // Others never get write permission; x is handled separately.
            -(i & 0o666)
        }
    }
}

// Reading the usual files.

pub fn git_system_config() -> Vec<u8> {
    let mut path = getenv("GIT_CONFIG_SYSTEM").unwrap_or_else(|| system_path(b"etc/gitconfig"));
    normalize_path_in_place(&mut path);
    path
}

/// The user's and the XDG configuration file.
pub fn git_global_config_paths() -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    match getenv("GIT_CONFIG_GLOBAL") {
        Some(p) => (Some(p), None),
        None => (interpolate_path(b"~/.gitconfig", false), xdg_config_home("config")),
    }
}

pub fn git_global_config() -> Option<Vec<u8>> {
    let (user, xdg) = git_global_config_paths();
    let user = user?;
    match xdg {
        Some(xdg) if access_or_warn(&user, libc::R_OK, false) != 0 && access_or_warn(&xdg, libc::R_OK, false) == 0 => {
            Some(xdg)
        }
        _ => Some(user),
    }
}

pub fn git_config_system() -> bool {
    !git_env_bool("GIT_CONFIG_NOSYSTEM", false)
}

fn do_git_config_sequence(opts: &ConfigOptions, repo: Option<&'static Repository>, f: &mut ConfigFn<'_>) -> i32 {
    let mut ret = 0;
    if opts.git_dir.is_none() != opts.commondir.is_none() {
        BUG!("only one of commondir and git_dir is non-NULL");
    }
    let mut read = |path: &[u8], scope| git_config_from_file_with_options(f, path, scope, ParseOptions::default());
    let system = git_system_config();
    if git_config_system() && access_or_die(&system, libc::R_OK, opts.system_gently) == 0 {
        ret += read(&system, ConfigScope::System);
    }
    let (user, xdg) = git_global_config_paths();
    for path in [xdg, user].into_iter().flatten() {
        if access_or_die(&path, libc::R_OK, true) == 0 {
            ret += read(&path, ConfigScope::Global);
        }
    }
    if let (false, Some(dir)) = (opts.ignore_repo, &opts.commondir) {
        let path = mkpath!("{}/config", b(dir));
        if access_or_die(&path, libc::R_OK, false) == 0 {
            ret += read(&path, ConfigScope::Local);
        }
    }
    if let (false, Some(dir)) = (opts.ignore_worktree, &opts.git_dir)
        && repo.is_some_and(|r| r.repository_format_worktree_config.get())
    {
        let path = mkpath!("{}/config.worktree", b(dir));
        if access_or_die(&path, libc::R_OK, false) == 0 {
            ret += read(&path, ConfigScope::Worktree);
        }
    }
    if !opts.ignore_cmdline && git_config_from_parameters(f) < 0 {
        die!("unable to parse command-line config");
    }
    ret
}

pub fn config_with_options(
    f: &mut ConfigFn<'_>,
    source: Option<&GitConfigSource>,
    repo: Option<&'static Repository>,
    opts: &ConfigOptions,
) -> i32 {
    let run = |f: &mut ConfigFn<'_>| match source {
        Some(GitConfigSource { use_stdin: true, scope, .. }) => git_config_from_stdin(f, *scope),
        Some(GitConfigSource { file: Some(file), scope, .. }) => {
            git_config_from_file_with_options(f, file, *scope, ParseOptions::default())
        }
        Some(GitConfigSource { blob: Some(blob), scope, .. }) => match repo {
            Some(repo) => git_config_from_blob_ref(f, repo, blob, *scope),
            None => BUG!("reading a config blob without a repository"),
        },
        _ => do_git_config_sequence(opts, repo, f),
    };
    if !opts.respect_includes {
        return run(f);
    }
    let mut inc =
        IncludeData { depth: 0, opts, config_source: source, repo, remote_urls: None, forbid_remote_url: false };
    run(&mut |var, value, kvi| git_config_include(var, value, kvi, &mut inc, f))
}

pub fn read_early_config(repo: Option<&'static Repository>, f: &mut ConfigFn<'_>) {
    let mut opts = ConfigOptions { respect_includes: true, ..ConfigOptions::default() };
    if let Some(repo) = repo.filter(|r| r.has_git_dir()) {
        opts.commondir = Some(repo.common_dir().to_vec());
        opts.git_dir = Some(repo.git_dir().to_vec());
    } else if let Some((commondir, gitdir)) = crate::setup::discover_git_directory() {
        // Unlike a real setup this changes no global state.
        opts.commondir = Some(commondir);
        opts.git_dir = Some(gitdir);
    }
    config_with_options(f, None, None, &opts);
}

/// Reads only the system and global files, for use before any setup.
pub fn read_very_early_config(f: &mut ConfigFn<'_>) {
    let opts = ConfigOptions {
        respect_includes: true,
        ignore_repo: true,
        ignore_worktree: true,
        ignore_cmdline: true,
        system_gently: true,
        ..ConfigOptions::default()
    };
    config_with_options(f, None, None, &opts);
}

// Config sets.

#[derive(Clone, Debug)]
pub struct ConfigValue {
    pub value: Option<Vec<u8>>,
    pub kvi: KeyValueInfo,
}

/// Parsed values, both by key and in the order they were read.
#[derive(Default, Debug)]
pub struct ConfigSet {
    by_key: HashMap<Rc<[u8]>, Vec<usize>>,
    list: Vec<(Rc<[u8]>, ConfigValue)>,
}

impl ConfigSet {
    pub fn new() -> ConfigSet {
        ConfigSet::default()
    }

    /// `key` must already be normalized.
    pub fn add_value(&mut self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
        let idx = self.list.len();
        let key: Rc<[u8]> = match self.by_key.get_key_value(key) {
            Some((k, _)) => k.clone(),
            None => key.into(),
        };
        self.by_key.entry(key.clone()).or_default().push(idx);
        self.list.push((key, ConfigValue { value: value.map(<[u8]>::to_vec), kvi: kvi.clone() }));
    }

    pub fn add_file(&mut self, filename: &[u8]) -> i32 {
        git_config_from_file(
            &mut |k, v, kvi| {
                self.add_value(k, v, kvi);
                0
            },
            filename,
        )
    }

    /// All values for a possibly unnormalized key; `None` if there are none
    /// or the key is invalid.
    pub fn get_multi(&self, key: &[u8]) -> Option<Vec<&ConfigValue>> {
        let (key, _) = git_config_parse_key(key).ok()?;
        let idx = self.by_key.get(&key[..])?;
        Some(idx.iter().map(|&i| &self.list[i].1).collect())
    }

    /// The last value wins.
    pub fn get_last(&self, key: &[u8]) -> Option<&ConfigValue> {
        let (key, _) = git_config_parse_key(key).ok()?;
        self.by_key.get(&key[..])?.last().map(|&i| &self.list[i].1)
    }

    pub fn iterate(&self, f: &mut ConfigFn<'_>) {
        for (key, v) in &self.list {
            if f(key, v.value.as_deref(), &v.kvi) < 0 {
                git_die_config_linenr(key, v.kvi.filename.as_deref(), v.kvi.linenr);
            }
        }
    }

    pub fn get_value(&self, key: impl AsRef<[u8]>) -> Option<Option<Vec<u8>>> {
        self.get_last(key.as_ref()).map(|v| v.value.clone())
    }

    /// `Err` if any value is missing its string.
    pub fn get_string_multi(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<Vec<u8>>>, i32> {
        let key = key.as_ref();
        let Some(values) = self.get_multi(key) else { return Ok(None) };
        let strings: Option<Vec<_>> = values.iter().map(|v| v.value.clone()).collect();
        strings.map(Some).ok_or_else(|| config_error_nonbool(key))
    }

    pub fn get_string(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>, i32> {
        let key = key.as_ref();
        match self.get_last(key) {
            None => Ok(None),
            Some(ConfigValue { value: Some(v), .. }) => Ok(Some(v.clone())),
            Some(_) => Err(config_error_nonbool(key)),
        }
    }

    pub fn get_int(&self, key: impl AsRef<[u8]>) -> Option<i32> {
        let key = key.as_ref();
        self.get_last(key).map(|v| git_config_int(key, v.value.as_deref(), &v.kvi))
    }

    pub fn get_uint(&self, key: impl AsRef<[u8]>) -> Option<u32> {
        let key = key.as_ref();
        self.get_last(key).map(|v| git_config_uint(key, v.value.as_deref(), &v.kvi))
    }

    pub fn get_ulong(&self, key: impl AsRef<[u8]>) -> Option<u64> {
        let key = key.as_ref();
        self.get_last(key).map(|v| git_config_ulong(key, v.value.as_deref(), &v.kvi))
    }

    pub fn get_bool(&self, key: impl AsRef<[u8]>) -> Option<bool> {
        let key = key.as_ref();
        self.get_last(key).map(|v| git_config_bool(key, v.value.as_deref()))
    }

    pub fn get_bool_or_int(&self, key: impl AsRef<[u8]>) -> Option<BoolOrInt> {
        let key = key.as_ref();
        self.get_last(key).map(|v| git_config_bool_or_int(key, v.value.as_deref(), &v.kvi))
    }

    /// `None` as well if the value is not a boolean.
    pub fn get_maybe_bool(&self, key: impl AsRef<[u8]>) -> Option<bool> {
        self.get_last(key.as_ref()).and_then(|v| git_parse_maybe_bool(v.value.as_deref()))
    }
}

pub fn git_die_config_linenr(key: &[u8], filename: Option<&[u8]>, linenr: i32) -> ! {
    match filename {
        None => die!("unable to parse '{}' from command-line config", b(key)),
        Some(f) => die!("bad config variable '{}' in file '{}' at line {}", b(key), b(f), linenr),
    }
}

// Warnings about the deprecated core.commentChar=auto.

#[derive(Default)]
struct CommentCharConfig {
    last_key: usize,
    auto_set: bool,
    auto_set_in_file: bool,
    /// Path, key and whether the key occurs more than once in that file.
    items: Vec<(Rc<[u8]>, usize, ConfigScope, bool)>,
}

const COMMENT_KEYS: [&str; 2] = ["core.commentChar", "core.commentString"];

impl CommentCharConfig {
    fn callback(&mut self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) {
        let id = match key {
            b"core.commentchar" => 0,
            b"core.commentstring" => 1,
            _ => return,
        };
        self.last_key = id;
        self.auto_set = value == Some(b"auto");
        let (ConfigOrigin::File, Some(file)) = (kvi.origin_type, &kvi.filename) else { return };
        match self.items.iter_mut().find(|i| i.0 == *file && i.1 == id) {
            Some(item) => item.3 = true,
            None => self.items.push((file.clone(), id, kvi.scope, false)),
        }
        self.auto_set_in_file = self.auto_set;
    }

    fn add_scope_arg(repo: &Repository, buf: &mut Vec<u8>, path: &[u8], scope: ConfigScope) {
        let same = |p: &[u8]| environment::fspatheq(path, p);
        if scope == ConfigScope::System && access(path, libc::W_OK) != 0 {
            // Recommend the global file if the system one is not writable.
            buf.extend_from_slice(b"--global ");
        } else if same(&git_system_config()) {
            buf.extend_from_slice(b"--system ");
        } else if git_global_config().is_some_and(|g| same(&g)) {
            buf.extend_from_slice(b"--global ");
        } else if same(&mkpath!("{}/config", b(repo.git_dir()))) {
            // --local is the default.
        } else if same(&mkpath!("{}/config.worktree", b(repo.common_dir()))) {
            buf.extend_from_slice(b"--worktree ");
        } else {
            let mut path = path;
            buf.extend_from_slice(b"--file ");
            if let Some(home) = getenv("HOME")
                && path.len() >= home.len()
                && environment::fspatheq(&path[..home.len()], &home)
            {
                path = &path[home.len()..];
                path = path.strip_prefix(b"/").unwrap_or(path);
                buf.extend_from_slice(b"~/");
            }
            sq_quote_buf_pretty(buf, path);
            buf.push(b' ');
        }
    }

    fn add_advice(&self, repo: &Repository) {
        if !self.auto_set_in_file {
            return;
        }
        let locked =
            |i: &(Rc<[u8]>, usize, ConfigScope, bool)| i.2 == ConfigScope::System && access(&i.0, libc::W_OK) != 0;
        if !self.items.iter().any(locked) {
            let mut buf = Vec::new();
            for (path, id, scope, twice) in &self.items {
                buf.extend_from_slice(b"    git config unset ");
                Self::add_scope_arg(repo, &mut buf, path, *scope);
                if *twice {
                    buf.extend_from_slice(b"--all ");
                }
                addf!(&mut buf, "{}\n", COMMENT_KEYS[*id]);
            }
            advise!("\nTo use the default comment string (#) please run\n\n{}", b(&buf));
        }
        if let Some((path, id, scope, _)) = self.items.last() {
            let placeholder = tr!("<comment string>");
            let mut buf = b"    git config set ".to_vec();
            Self::add_scope_arg(repo, &mut buf, path, *scope);
            addf!(&mut buf, "{} {}\n", COMMENT_KEYS[*id], placeholder);
            advise!(
                "\nTo set a custom comment string please run\n\n{}\nwhere '{}' is the string you wish to use.\n",
                b(&buf),
                placeholder
            );
        }
    }

    fn check(&self, repo: &Repository) {
        const GIVEN: &str = "GIT_AUTO_COMMENT_CHAR_CONFIG_WARNING_GIVEN";
        if !self.auto_set || !environment::WARN_ON_AUTO_COMMENT_CHAR.get() || git_env_bool(GIVEN, false) {
            return;
        }
        // Keeps subprocesses from repeating the warning.
        setenv(GIVEN, b"true");
        warning!("Support for '{}=auto' is deprecated and will be removed in Git 3.0", COMMENT_KEYS[self.last_key]);
        self.add_advice(repo);
    }
}

// Repository configuration.

fn repo_read_config(repo: &'static Repository) -> Rc<ConfigSet> {
    let opts = ConfigOptions {
        respect_includes: true,
        commondir: repo.commondir.get().map(<[u8]>::to_vec),
        git_dir: repo.gitdir.get().map(<[u8]>::to_vec),
        ..ConfigOptions::default()
    };
    let mut set = ConfigSet::new();
    let mut comment = CommentCharConfig::default();
    let ret = config_with_options(
        &mut |k, v, kvi| {
            comment.callback(k, v, kvi);
            set.add_value(k, v, kvi);
            0
        },
        None,
        Some(repo),
        &opts,
    );
    if ret < 0 {
        die!("unknown error occurred while reading the configuration files");
    }
    let set = Rc::new(set);
    *repo.config.borrow_mut() = Some(set.clone());
    if repo.check_deprecated_config.get() {
        comment.check(repo);
    }
    set
}

/// `repo_config()`; without a repository only the global files are read.
pub fn repo_config(repo: Option<&'static Repository>, f: &mut ConfigFn<'_>) {
    match repo {
        Some(repo) => repo.config().iterate(f),
        None => read_very_early_config(f),
    }
}

impl Repository {
    /// The cached configuration, reading it if necessary.
    pub fn config(&'static self) -> Rc<ConfigSet> {
        let cached = self.config.borrow().clone();
        cached.unwrap_or_else(|| repo_read_config(self))
    }

    pub fn config_clear(&self) {
        *self.config.borrow_mut() = None;
    }

    pub fn config_has(&'static self, key: impl AsRef<[u8]>) -> bool {
        self.config().get_last(key.as_ref()).is_some()
    }

    pub fn config_get_value(&'static self, key: impl AsRef<[u8]>) -> Option<Option<Vec<u8>>> {
        self.config().get_value(key)
    }

    pub fn config_get_value_multi(&'static self, key: impl AsRef<[u8]>) -> Option<Vec<Option<Vec<u8>>>> {
        self.config().get_multi(key.as_ref()).map(|v| v.iter().map(|v| v.value.clone()).collect())
    }

    pub fn config_get_string_multi(&'static self, key: impl AsRef<[u8]>) -> Result<Option<Vec<Vec<u8>>>, i32> {
        self.config().get_string_multi(key)
    }

    /// Dies if the key has no value.
    pub fn config_get_string(&'static self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        let key = key.as_ref();
        self.config().get_string(key).unwrap_or_else(|_| git_die_config(self, key, None))
    }

    pub fn config_get_string_tmp(&'static self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        self.config_get_string(key)
    }

    pub fn config_get_int(&'static self, key: impl AsRef<[u8]>) -> Option<i32> {
        self.config().get_int(key)
    }

    pub fn config_get_uint(&'static self, key: impl AsRef<[u8]>) -> Option<u32> {
        self.config().get_uint(key)
    }

    pub fn config_get_ulong(&'static self, key: impl AsRef<[u8]>) -> Option<u64> {
        self.config().get_ulong(key)
    }

    pub fn config_get_bool(&'static self, key: impl AsRef<[u8]>) -> Option<bool> {
        self.config().get_bool(key)
    }

    pub fn config_get_bool_or_int(&'static self, key: impl AsRef<[u8]>) -> Option<BoolOrInt> {
        self.config().get_bool_or_int(key)
    }

    pub fn config_get_maybe_bool(&'static self, key: impl AsRef<[u8]>) -> Option<bool> {
        self.config().get_maybe_bool(key)
    }

    pub fn config_get_pathname(&'static self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        let key = key.as_ref();
        let value = self.config_get_value(key)?;
        let mut dest = None;
        if git_config_pathname(&mut dest, key, value.as_deref()) < 0 {
            git_die_config(self, key, None);
        }
        dest
    }

    pub fn config_get_expiry(&'static self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        let key = key.as_ref();
        let output = self.config_get_string(key)?;
        if output != b"now" {
            let now = crate::date::approxidate(b"now");
            if crate::date::approxidate(&output) >= now {
                git_die_config(self, key, Some(fmt!(_("Invalid {}: '{}'"), b(key), b(&output))));
            }
        }
        Some(output)
    }

    /// `None` if unset, `Some(None)` if the value cannot be parsed.
    pub fn config_get_expiry_in_days(&'static self, key: impl AsRef<[u8]>, now: u64) -> Option<Option<u64>> {
        let value = self.config_get_string_tmp(key)?;
        if let Some(days) = git_parse_int(&value) {
            return Some(Some(now.wrapping_sub((i64::from(days) * 86400) as u64)));
        }
        Some(crate::date::parse_expiry_date(&value))
    }

    pub fn config_get_split_index(&'static self) -> Option<bool> {
        self.config_get_maybe_bool("core.splitindex")
    }

    pub fn config_get_max_percent_split_change(&'static self) -> i32 {
        match self.config_get_int("splitindex.maxpercentchange") {
            Some(v @ 0..=100) => v,
            Some(v) => error!("splitIndex.maxPercentChange value '{}' should be between 0 and 100", v),
            None => -1,
        }
    }

    /// Number of index threads; 0 means automatic.
    pub fn config_get_index_threads(&'static self) -> Option<i32> {
        let val = git_env_ulong("GIT_TEST_INDEX_THREADS", 0);
        if val != 0 {
            return Some(val as i32);
        }
        self.config_get_bool_or_int("index.threads").map(|v| match v {
            BoolOrInt::Bool(true) => 0,
            BoolOrInt::Bool(false) => 1,
            BoolOrInt::Int(n) => n,
        })
    }
}

pub fn git_die_config(repo: &'static Repository, key: &[u8], err: Option<fmt::Arguments<'_>>) -> ! {
    if let Some(err) = err {
        crate::usage::error_fmt(err);
    }
    let set = repo.config();
    let Some(v) = set.get_last(key) else {
        BUG!("for key '{}' we must have a value to report on", b(key));
    };
    git_die_config_linenr(key, v.kvi.filename.as_deref(), v.kvi.linenr)
}

thread_local! {
    /// Values from trusted scopes: system, global and command line.
    static PROTECTED_CONFIG: RefCell<Option<Rc<ConfigSet>>> = const { RefCell::new(None) };
}

pub fn git_protected_config(f: &mut ConfigFn<'_>) {
    let cached = PROTECTED_CONFIG.with(|p| p.borrow().clone());
    let set = cached.unwrap_or_else(|| {
        let opts = ConfigOptions {
            respect_includes: true,
            ignore_repo: true,
            ignore_worktree: true,
            system_gently: true,
            ..ConfigOptions::default()
        };
        let mut set = ConfigSet::new();
        config_with_options(
            &mut |k, v, kvi| {
                set.add_value(k, v, kvi);
                0
            },
            None,
            None,
            &opts,
        );
        let set = Rc::new(set);
        PROTECTED_CONFIG.with(|p| *p.borrow_mut() = Some(set.clone()));
        set
    });
    set.iterate(f);
}

// Writing.

/// Which existing values an update applies to.
#[derive(Clone, Copy, Debug)]
pub enum ValuePattern<'a> {
    Any,
    /// Never matches: always add a new value.
    Never,
    /// Extended regular expression, negated by a leading `!`.
    Regex(&'a [u8]),
    Fixed(&'a [u8]),
}

enum Matcher<'a> {
    Any,
    Never,
    Regex(Regex, bool),
    Fixed(&'a [u8]),
}

struct Parsed {
    begin: usize,
    end: usize,
    kind: ConfigEvent,
    is_keys_section: bool,
}

struct StoreData<'a> {
    baselen: usize,
    key: Vec<u8>,
    matcher: Matcher<'a>,
    multi_replace: bool,
    parsed: Vec<Parsed>,
    /// Indices into `parsed`; only the first `seen_nr` are confirmed, the one
    /// after that is a candidate position within the right section.
    seen: Vec<usize>,
    seen_nr: usize,
    key_seen: bool,
    section_seen: bool,
    is_keys_section: bool,
}

impl StoreData<'_> {
    fn new(key: Vec<u8>, baselen: usize) -> Self {
        StoreData {
            baselen,
            key,
            matcher: Matcher::Any,
            multi_replace: false,
            parsed: Vec::new(),
            seen: Vec::new(),
            seen_nr: 0,
            key_seen: false,
            section_seen: false,
            is_keys_section: false,
        }
    }

    fn set_seen(&mut self) {
        self.seen.truncate(self.seen_nr);
        self.seen.push(self.parsed.len());
    }

    fn matches(&self, key: &[u8], value: Option<&[u8]>) -> bool {
        if key != self.key {
            return false;
        }
        match (&self.matcher, value) {
            (Matcher::Fixed(f), Some(v)) => *f == v,
            (Matcher::Any | Matcher::Fixed(_), _) => true,
            (Matcher::Never, _) => false,
            (Matcher::Regex(re, negate), v) => *negate ^ v.is_some_and(|v| re.is_match(v)),
        }
    }

    fn aux_event(&mut self, kind: ConfigEvent, begin: usize, end: usize, cs: &ConfigSource<'_>) -> i32 {
        let mut is_keys_section = false;
        if kind == ConfigEvent::Section {
            let var = cs.var();
            if var.len() < 2 || var.last() != Some(&b'.') {
                return error!("invalid section name '{}'", b(var));
            }
            let (name, want) = (&var[..var.len() - 1], &self.key[..self.baselen]);
            is_keys_section = if cs.subsection_case_sensitive { name.eq_ignore_ascii_case(want) } else { name == want };
            self.is_keys_section = is_keys_section;
            if is_keys_section {
                self.section_seen = true;
                self.set_seen();
            }
        }
        self.parsed.push(Parsed { begin, end, kind, is_keys_section });
        0
    }

    fn aux(&mut self, key: &[u8], value: Option<&[u8]>) -> i32 {
        if self.key_seen {
            if self.matches(key, value) {
                if self.seen_nr == 1 && !self.multi_replace {
                    warning!("{} has multiple values", b(key));
                }
                self.set_seen();
                self.seen_nr += 1;
            }
        } else if self.is_keys_section {
            // Not a match yet, but a place within the right section.
            self.set_seen();
            self.section_seen = true;
            if self.matches(key, value) {
                self.seen_nr += 1;
                self.key_seen = true;
            }
        }
        0
    }

    /// Extends the removed range to the whole section if it becomes empty and
    /// no comments belong to it.
    fn maybe_remove_section(&self, begin_offset: &mut usize, end_offset: &mut usize, seen_ptr: &mut usize) {
        let mut seen = *seen_ptr;
        let mut section_seen = false;
        let mut i = self.seen[seen];
        while i > 0 {
            match self.parsed[i - 1].kind {
                ConfigEvent::Comment => return,
                ConfigEvent::Entry => {
                    if !section_seen {
                        return;
                    }
                    break;
                }
                ConfigEvent::Section => {
                    if !self.parsed[i - 1].is_keys_section {
                        break;
                    }
                    section_seen = true;
                }
                _ => {}
            }
            i -= 1;
        }
        let begin = self.parsed[i].begin;
        i = self.seen[seen] + 1;
        while i < self.parsed.len() {
            match self.parsed[i].kind {
                ConfigEvent::Comment => return,
                ConfigEvent::Section => {
                    if !self.parsed[i].is_keys_section {
                        break;
                    }
                }
                ConfigEvent::Entry => {
                    seen += 1;
                    if !(seen < self.seen_nr && i == self.seen[seen]) {
                        return;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        *seen_ptr = seen;
        *begin_offset = begin;
        *end_offset = self.parsed.get(i).map_or_else(|| self.parsed[self.parsed.len() - 1].end, |p| p.begin);
    }
}

fn write_error(filename: &[u8]) -> i32 {
    error!("failed to write new configuration file {}", b(filename));
    // Same code as for a failed rename.
    4
}

fn store_create_section(section: &[u8]) -> Vec<u8> {
    let mut sb = b"[".to_vec();
    match section.iter().position(|&c| c == b'.') {
        Some(dot) => {
            sb.extend_from_slice(&section[..dot]);
            sb.extend_from_slice(b" \"");
            for &c in &section[dot + 1..] {
                if c == b'"' || c == b'\\' {
                    sb.push(b'\\');
                }
                sb.push(c);
            }
            sb.extend_from_slice(b"\"]\n");
        }
        None => {
            sb.extend_from_slice(section);
            sb.extend_from_slice(b"]\n");
        }
    }
    sb
}

fn format_pair(name: &[u8], value: &[u8], comment: Option<&[u8]>) -> Vec<u8> {
    // Leading or trailing blanks and comment characters need quotes.
    let needs_quote = value.first() == Some(&b' ')
        || value.last() == Some(&b' ')
        || value.iter().any(|c| matches!(c, b';' | b'#' | b'\r'));
    let quote: &[u8] = if needs_quote { b"\"" } else { b"" };
    let mut sb = xstrfmt!("\t{} = {}", b(name), b(quote));
    for &c in value {
        match c {
            b'\n' => sb.extend_from_slice(b"\\n"),
            b'\t' => sb.extend_from_slice(b"\\t"),
            b'"' | b'\\' => sb.extend_from_slice(&[b'\\', c]),
            _ => sb.push(c),
        }
    }
    sb.extend_from_slice(quote);
    sb.extend_from_slice(comment.unwrap_or(b""));
    sb.push(b'\n');
    sb
}

/// Turns a user-supplied comment into the text appended after a value.
pub fn git_config_prepare_comment_string(comment: Option<&[u8]>) -> Option<Vec<u8>> {
    let comment = comment?;
    if comment.contains(&b'\n') {
        die!("no multi-line comment allowed: '{}'", b(comment));
    }
    let blanks = comment.iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
    Some(if blanks > 0 && comment.get(blanks) == Some(&b'#') {
        comment.to_vec()
    } else if comment.first() == Some(&b'#') {
        xstrfmt!(" {}", b(comment))
    } else {
        xstrfmt!(" # {}", b(comment))
    })
}

fn validate_comment_string(comment: Option<&[u8]>) {
    let Some(comment) = comment else { return };
    if comment.contains(&b'\n') {
        BUG!("multi-line comments are not permitted: '{}'", b(comment));
    }
    let blanks = comment.iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
    if blanks == 0 || comment.get(blanks) != Some(&b'#') {
        BUG!("comment must begin with one or more SP followed by '#': '{}'", b(comment));
    }
}

/// How long to wait for another process that holds `config.lock`.
fn config_lock_timeout_ms(r: &'static Repository) -> i64 {
    thread_local!(static TIMEOUT: std::cell::OnceCell<i32> = const { std::cell::OnceCell::new() });
    TIMEOUT.with(|t| i64::from(*t.get_or_init(|| r.config_get_int("core.configlocktimeout").unwrap_or(1000))))
}

pub fn git_config_file(r: &'static Repository) -> Vec<u8> {
    repo_git_path(r, "config")
}

/// Sets (`Some`) or removes (`None`) a value. Without `multi_replace` only a
/// single existing match may be replaced. Returns 0 or a `CONFIG_*` code.
///
/// The new contents are written to the lock file, which then replaces the
/// configuration file.
pub fn repo_config_set_multivar_in_file_gently(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    comment: Option<&[u8]>,
    multi_replace: bool,
) -> i32 {
    // Deprecated settings must not keep the user from changing them.
    let saved = r.check_deprecated_config.replace(false);
    let mut lock = LockFile::new();
    let ret = set_multivar_locked(r, &mut lock, config_filename, key, value, pattern, comment, multi_replace);
    lock.rollback();
    r.check_deprecated_config.set(saved);
    ret
}

#[allow(clippy::too_many_arguments)]
fn set_multivar_locked(
    r: &'static Repository,
    lock: &mut LockFile,
    config_filename: Option<&[u8]>,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    comment: Option<&[u8]>,
    multi_replace: bool,
) -> i32 {
    validate_comment_string(comment);
    let mut store = match git_config_parse_key(key) {
        Ok((k, baselen)) => StoreData::new(k, baselen),
        Err(code) => return -code,
    };
    store.multi_replace = multi_replace;
    let default_name;
    let config_filename = match config_filename {
        Some(f) => f,
        None => {
            default_name = git_config_file(r);
            &default_name
        }
    };
    // Renaming the lock file would silently replace a read-only file.
    if access(config_filename, libc::W_OK) != 0 && errno() != libc::ENOENT {
        error_errno!("file {} unwritable", b(config_filename));
        return CONFIG_NO_WRITE;
    }
    let fd = lock.hold_timeout(r, config_filename, 0, config_lock_timeout_ms(r));
    if fd < 0 {
        error_errno!("could not lock config file {}", b(config_filename));
        return CONFIG_NO_LOCK;
    }

    let in_fd = open(config_filename, libc::O_RDONLY, 0);
    if in_fd < 0 {
        if errno() != libc::ENOENT {
            error_errno!("opening {}", b(config_filename));
            return CONFIG_INVALID_FILE;
        }
        let Some(value) = value else { return CONFIG_NOTHING_SET };
        // The key keeps the user's spelling in a new file.
        let (section, name) = (&key[..store.baselen], &key[store.baselen + 1..]);
        if !write_in_full(fd, &store_create_section(section)) || !write_in_full(fd, &format_pair(name, value, comment))
        {
            return write_error(lock.path());
        }
    } else {
        let ret = rewrite_config(lock, fd, in_fd, config_filename, &mut store, key, value, pattern, comment);
        close(in_fd);
        if ret != 0 {
            return ret;
        }
    }
    if !lock.commit() {
        error_errno!("could not write config file {}", b(config_filename));
        return CONFIG_NO_WRITE;
    }
    r.config_clear();
    0
}

#[allow(clippy::too_many_arguments)]
fn rewrite_config<'a>(
    lock: &LockFile,
    fd: i32,
    in_fd: i32,
    config_filename: &[u8],
    store: &mut StoreData<'a>,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'a>,
    comment: Option<&[u8]>,
) -> i32 {
    store.matcher = match pattern {
        ValuePattern::Any => Matcher::Any,
        ValuePattern::Never => Matcher::Never,
        ValuePattern::Fixed(v) => Matcher::Fixed(v),
        ValuePattern::Regex(p) => {
            let (p, negate) = match p.strip_prefix(b"!") {
                Some(p) => (p, true),
                None => (p, false),
            };
            match Regex::new(p, REG_EXTENDED) {
                Ok(re) => Matcher::Regex(re, negate),
                Err(_) => {
                    error!("invalid pattern: {}", b(p));
                    return CONFIG_INVALID_PATTERN;
                }
            }
        }
    };

    // Collects the offsets of all elements and, as a side effect, makes sure
    // that only valid files are changed.
    let failed = {
        let store = RefCell::new(&mut *store);
        let mut on_event = |kind, begin, end, cs: &ConfigSource<'_>| store.borrow_mut().aux_event(kind, begin, end, cs);
        let opts = ParseOptions { event_fn: Some(&mut on_event), error_action: None };
        git_config_from_file_with_options(
            &mut |k, v, _| store.borrow_mut().aux(k, v),
            config_filename,
            ConfigScope::Unknown,
            opts,
        )
    };
    if failed != 0 {
        error!("invalid config file {}", b(config_filename));
        return CONFIG_INVALID_FILE;
    }
    if (store.seen_nr == 0 && value.is_none()) || (store.seen_nr > 1 && !store.multi_replace) {
        return CONFIG_NOTHING_SET;
    }
    let Some(st) = fstat(in_fd) else {
        error_errno!("fstat on {} failed", b(config_filename));
        return CONFIG_INVALID_FILE;
    };
    let Some(contents) = Mmap::map(in_fd, 0, st.st_size as usize) else {
        if errno() == libc::ENODEV && s_isdir(st.st_mode) {
            set_errno(libc::EISDIR);
        }
        error_errno!("unable to mmap '{}'{}", b(config_filename), mmap_os_err());
        return CONFIG_INVALID_FILE;
    };
    if chmod(lock.path(), u32::from(st.st_mode) & 0o7777) < 0 {
        error_errno!("chmod on {} failed", b(lock.path()));
        return CONFIG_NO_WRITE;
    }
    if store.seen_nr == 0 {
        if store.seen.is_empty() {
            // Neither the key nor the section exists.
            store.seen.push(store.parsed.len().saturating_sub(1));
        }
        store.seen_nr = 1;
    }

    let mut copy_begin = 0;
    let mut i = 0;
    while i < store.seen_nr {
        // An empty file has no elements at all.
        let (begin, end) = store.parsed.get(store.seen[i]).map_or((0, 0), |p| (p.begin, p.end));
        let mut copy_end;
        let mut replace_end;
        if !store.key_seen {
            copy_end = end;
            // Include the newline when copying a section header.
            if copy_end > 0
                && copy_end < contents.len()
                && contents[copy_end - 1] != b'\n'
                && contents[copy_end] == b'\n'
            {
                copy_end += 1;
            }
            replace_end = copy_end;
        } else {
            replace_end = end;
            copy_end = begin;
            if value.is_none() {
                store.maybe_remove_section(&mut copy_end, &mut replace_end, &mut i);
            }
            // Swallow preceding blanks on the same line.
            while copy_end > 0 && isspace(contents[copy_end - 1]) && contents[copy_end - 1] != b'\n' {
                copy_end -= 1;
            }
        }
        let new_line = copy_end > 0 && contents[copy_end - 1] != b'\n';
        if copy_end > copy_begin
            && (!write_in_full(fd, &contents[copy_begin..copy_end]) || (new_line && !write_in_full(fd, b"\n")))
        {
            return write_error(lock.path());
        }
        copy_begin = replace_end;
        i += 1;
    }
    if let Some(value) = value {
        let (section, name) = (&key[..store.baselen], &key[store.baselen + 1..]);
        if !store.section_seen && !write_in_full(fd, &store_create_section(section)) {
            return write_error(lock.path());
        }
        if !write_in_full(fd, &format_pair(name, value, comment)) {
            return write_error(lock.path());
        }
    }
    if copy_begin < contents.len() && !write_in_full(fd, &contents[copy_begin..]) {
        return write_error(lock.path());
    }
    0
}

fn die_unless_set(ret: i32, key: &[u8], value: Option<&[u8]>) {
    if ret != 0 {
        match value {
            Some(v) => die!("could not set '{}' to '{}'", b(key), b(v)),
            None => die!("could not unset '{}'", b(key)),
        }
    }
}

pub fn repo_config_set_multivar_in_file(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    multi_replace: bool,
) {
    let ret = repo_config_set_multivar_in_file_gently(r, config_filename, key, value, pattern, None, multi_replace);
    die_unless_set(ret, key, value);
}

pub fn repo_config_set_multivar_gently(
    r: &'static Repository,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    multi_replace: bool,
) -> i32 {
    repo_config_set_multivar_in_file_gently(r, None, key, value, pattern, None, multi_replace)
}

pub fn repo_config_set_multivar(
    r: &'static Repository,
    key: &[u8],
    value: Option<&[u8]>,
    pattern: ValuePattern<'_>,
    multi_replace: bool,
) {
    repo_config_set_multivar_in_file(r, None, key, value, pattern, multi_replace);
}

pub fn repo_config_set_in_file_gently(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    key: &[u8],
    comment: Option<&[u8]>,
    value: Option<&[u8]>,
) -> i32 {
    repo_config_set_multivar_in_file_gently(r, config_filename, key, value, ValuePattern::Any, comment, false)
}

pub fn repo_config_set_in_file(r: &'static Repository, file: &[u8], key: &[u8], value: Option<&[u8]>) {
    repo_config_set_multivar_in_file(r, Some(file), key, value, ValuePattern::Any, false);
}

pub fn repo_config_set_gently(r: &'static Repository, key: &[u8], value: Option<&[u8]>) -> i32 {
    repo_config_set_multivar_gently(r, key, value, ValuePattern::Any, false)
}

/// Uses the worktree-specific file, but only if it is already enabled.
pub fn repo_config_set_worktree_gently(r: &'static Repository, key: &[u8], value: Option<&[u8]>) -> i32 {
    if r.repository_format_worktree_config.get() {
        let file = repo_git_path(r, "config.worktree");
        return repo_config_set_in_file_gently(r, Some(&file), key, None, value);
    }
    repo_config_set_gently(r, key, value)
}

pub fn repo_config_set(r: &'static Repository, key: &[u8], value: Option<&[u8]>) {
    repo_config_set_multivar(r, key, value, ValuePattern::Any, false);
    trace2::cmd_set_config(key, value);
}

/// If the header in `buf` is for section `name`, the length to skip.
fn section_name_match(buf: &[u8], name: &[u8]) -> usize {
    let at = |i: usize| buf.get(i).copied().unwrap_or(0);
    let mut j = 0;
    let mut next = || {
        j += 1;
        name.get(j - 1).copied().unwrap_or(0)
    };
    let mut dot = false;
    if at(0) != b'[' {
        return 0;
    }
    let mut i = 1;
    while at(i) != 0 && at(i) != b']' {
        if !dot && isspace(at(i)) {
            dot = true;
            if next() != b'.' {
                break;
            }
            i += 1;
            while isspace(at(i)) {
                i += 1;
            }
            if at(i) != b'"' {
                break;
            }
            i += 1;
            continue;
        }
        if at(i) == b'\\' && dot {
            i += 1;
        } else if at(i) == b'"' && dot {
            i += 1;
            while isspace(at(i)) {
                i += 1;
            }
            break;
        }
        if at(i) != next() {
            break;
        }
        i += 1;
    }
    if at(i) == b']' && j == name.len() {
        i += 1;
        while isspace(at(i)) {
            i += 1;
        }
        return i;
    }
    0
}

fn section_name_is_ok(name: &[u8]) -> bool {
    // After the first dot anything goes.
    !name.is_empty() && name.iter().take_while(|&&c| c != b'.').all(|&c| c == b'-' || isalnum(c))
}

/// Renames, copies or (without a new name) removes a section. Returns the
/// number of sections affected or a negative/positive error code.
fn copy_or_rename_section_in_file(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    old_name: &[u8],
    new_name: Option<&[u8]>,
    copy: bool,
) -> i32 {
    if let Some(n) = new_name
        && !section_name_is_ok(n)
    {
        return error!("invalid section name: {}", b(n));
    }
    let config_filename = config_filename.map_or_else(|| git_config_file(r), <[u8]>::to_vec);
    let mut lock = LockFile::new();
    let ret = rename_section_locked(r, &mut lock, &config_filename, old_name, new_name, copy);
    lock.rollback();
    ret
}

fn rename_section_locked(
    r: &'static Repository,
    lock: &mut LockFile,
    config_filename: &[u8],
    old_name: &[u8],
    new_name: Option<&[u8]>,
    copy: bool,
) -> i32 {
    const GIT_CONFIG_MAX_LINE_LEN: usize = 512 * 1024;
    let mut ret = 0;
    let out_fd = lock.hold_timeout(r, config_filename, 0, config_lock_timeout_ms(r));
    if out_fd < 0 {
        return error!("could not lock config file {}", b(config_filename));
    }
    match fopen_read(config_filename) {
        None => {
            // No configuration file means there is nothing to rename.
            if !warn_on_fopen_errors(config_filename) {
                return -1;
            }
        }
        Some(mut fp) => {
            let Some(st) = fstat(fp.fd()) else {
                return error_errno!("fstat on {} failed", b(config_filename));
            };
            if chmod(lock.path(), u32::from(st.st_mode) & 0o7777) < 0 {
                return error_errno!("chmod on {} failed", b(lock.path()));
            }
            let mut remove = false;
            let mut copystr: Vec<u8> = Vec::new();
            let mut buf = Vec::new();
            let mut line_nr = 0u32;
            while strbuf::getwholeline(&mut buf, &mut fp, b'\n') {
                line_nr += 1;
                if buf.len() >= GIT_CONFIG_MAX_LINE_LEN {
                    return error!(
                        "refusing to work with overly long line in '{}' on line {}",
                        b(config_filename),
                        line_nr
                    );
                }
                // Like the C string functions, stop at a NUL.
                buf.truncate(buf.iter().position(|&c| c == 0).unwrap_or(buf.len()));
                let i = buf.iter().take_while(|&&c| isspace(c)).count();
                let mut output = buf.clone();
                let is_section = buf.get(i) == Some(&b'[');
                if is_section {
                    // A new header ends the section being copied.
                    if !copystr.is_empty() {
                        if !write_in_full(out_fd, &copystr) {
                            return write_error(lock.path());
                        }
                        copystr.clear();
                    }
                    let offset = section_name_match(&buf[i..], old_name);
                    if offset > 0 {
                        ret += 1;
                        let Some(new_name) = new_name else {
                            remove = true;
                            continue;
                        };
                        if copy {
                            copystr = store_create_section(new_name);
                        } else {
                            if !write_in_full(out_fd, &store_create_section(new_name)) {
                                return write_error(lock.path());
                            }
                            // A setting on the header line moves to its own.
                            output.drain(..offset + i);
                            if !output.is_empty() {
                                output.insert(0, b'\t');
                            }
                        }
                    }
                    remove = false;
                }
                if remove {
                    continue;
                }
                if !is_section && !copystr.is_empty() {
                    copystr.extend_from_slice(&output);
                }
                if !write_in_full(out_fd, &output) {
                    return write_error(lock.path());
                }
            }
            if !copystr.is_empty() && !write_in_full(out_fd, &copystr) {
                return write_error(lock.path());
            }
        }
    }
    if !lock.commit() {
        return error_errno!("could not write config file {}", b(config_filename));
    }
    ret
}

pub fn repo_config_rename_section_in_file(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    old_name: &[u8],
    new_name: Option<&[u8]>,
) -> i32 {
    copy_or_rename_section_in_file(r, config_filename, old_name, new_name, false)
}

pub fn repo_config_copy_section_in_file(
    r: &'static Repository,
    config_filename: Option<&[u8]>,
    old_name: &[u8],
    new_name: &[u8],
) -> i32 {
    copy_or_rename_section_in_file(r, config_filename, old_name, Some(new_name), true)
}

/// Splits `section.[subsection.]key`; `None` if the section differs.
pub fn parse_config_key<'a>(var: &'a [u8], section: &[u8]) -> Option<(Option<&'a [u8]>, &'a [u8])> {
    let rest = var.strip_prefix(section)?;
    if rest.first() != Some(&b'.') {
        return None;
    }
    let dot = rest.iter().rposition(|&c| c == b'.')?;
    let key = &rest[dot + 1..];
    Some((if dot == 0 { None } else { Some(&rest[1..dot]) }, key))
}

pub fn lookup_config(mapping: &[Option<&str>], var: &[u8]) -> Option<usize> {
    mapping.iter().position(|n| n.is_some_and(|n| n.as_bytes().eq_ignore_ascii_case(var)))
}
