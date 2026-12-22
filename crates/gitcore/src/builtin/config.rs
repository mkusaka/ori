//! `git config`. Ported from builtin/config.c.

use crate::abspath::{is_absolute_path, prefix_filename};
use crate::color::*;
use crate::config::*;
use crate::editor::launch_editor;
use crate::environment::{PAGER_USE_COLOR, git_default_config};
use crate::git::setup_auto_pager;
use crate::pager::pager_in_use;
use crate::parse::{git_parse_int, git_parse_int64, git_parse_maybe_bool, git_parse_maybe_bool_text};
use crate::parse_options::*;
use crate::path::repo_git_path;
use crate::quote::{quote_c_style, sq_quote_buf_pretty};
use crate::regex::{REG_EXTENDED, Regex};
use crate::repository::{Repository, the_repository};
use crate::setup::have_repository;
use crate::stdio::{self, puts, stdout};
use crate::urlmatch::{UrlmatchCallbacks, UrlmatchConfig, url_normalize, urlmatch_config_entry};
use crate::usage::{b, errno};
use crate::wrapper::{close, getenv, open, write_in_full};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;

const USAGE: &[&str] = &[
    "git config list [<file-option>] [<display-option>] [--includes]",
    "git config get [<file-option>] [<display-option>] [--includes] [--all] [--regexp] [--value=<pattern>] [--fixed-value] [--default=<default>] [--url=<url>] <name>",
    "git config set [<file-option>] [--type=<type>] [--all] [--value=<pattern>] [--fixed-value] <name> <value>",
    "git config unset [<file-option>] [--all] [--value=<pattern>] [--fixed-value] <name>",
    "git config rename-section [<file-option>] <old-name> <new-name>",
    "git config remove-section [<file-option>] <name>",
    "git config edit [<file-option>]",
    "git config [<file-option>] --get-colorbool <name> [<stdout-is-tty>]",
];
const LIST_USAGE: &[&str] = &["git config list [<file-option>] [<display-option>] [--includes]"];
const GET_USAGE: &[&str] = &[
    "git config get [<file-option>] [<display-option>] [--includes] [--all] [--regexp=<regexp>] [--value=<pattern>] [--fixed-value] [--default=<default>] <name>",
];
const SET_USAGE: &[&str] = &[
    "git config set [<file-option>] [--type=<type>] [--comment=<message>] [--all] [--value=<pattern>] [--fixed-value] <name> <value>",
];
const UNSET_USAGE: &[&str] = &["git config unset [<file-option>] [--all] [--value=<pattern>] [--fixed-value] <name>"];
const RENAME_SECTION_USAGE: &[&str] = &["git config rename-section [<file-option>] <old-name> <new-name>"];
const REMOVE_SECTION_USAGE: &[&str] = &["git config remove-section [<file-option>] <name>"];
const EDIT_USAGE: &[&str] = &["git config edit [<file-option>]"];

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

/// Reports wrong usage without printing the synopsis.
macro_rules! die_usage {
    ($($a:tt)*) => {{
        error!($($a)*);
        stdio::exit(129)
    }};
}

/// `struct config_location_options` while parsing options.
struct LocationArgs {
    file: RefCell<OptString>,
    blob: RefCell<OptString>,
    global: Cell<bool>,
    system: Cell<bool>,
    local: Cell<bool>,
    worktree: Cell<bool>,
    respect_includes: Cell<Option<bool>>,
}

/// `struct config_location_options` after `location_options_init()`.
struct Location {
    source: GitConfigSource,
    options: ConfigOptions,
    global: bool,
}

impl LocationArgs {
    fn new() -> LocationArgs {
        LocationArgs {
            file: RefCell::default(),
            blob: RefCell::default(),
            global: Cell::new(false),
            system: Cell::new(false),
            local: Cell::new(false),
            worktree: Cell::new(false),
            respect_includes: Cell::new(None),
        }
    }

    fn options(&self) -> Vec<Opt<'_>> {
        vec![
            opt_group("Config file location"),
            opt_bool(0, "global", &self.global, "use global config file"),
            opt_bool(0, "system", &self.system, "use system config file"),
            opt_bool(0, "local", &self.local, "use repository config file"),
            opt_bool(0, "worktree", &self.worktree, "use per-worktree config file"),
            opt_string(b'f', "file", &self.file, "file", "use given config file"),
            opt_string(0, "blob", &self.blob, "blob-id", "read config from given blob object"),
        ]
    }

    fn includes_option(&self) -> Opt<'_> {
        opt_bool(0, "includes", &self.respect_includes, "respect include directives on lookup")
    }

    /// `location_options_init()`
    fn init(self, prefix: Prefix) -> Location {
        let repo = the_repository();
        let mut source = GitConfigSource {
            file: self.file.into_inner().or_else(|| getenv("GIT_CONFIG")),
            blob: self.blob.into_inner(),
            ..GitConfigSource::default()
        };
        let chosen = [
            self.global.get(),
            self.system.get(),
            self.local.get(),
            self.worktree.get(),
            source.file.is_some(),
            source.blob.is_some(),
        ];
        if chosen.into_iter().filter(|&c| c).count() > 1 {
            die_usage!("only one config file at a time");
        }

        if !have_repository() {
            if self.local.get() {
                die!("--local can only be used inside a git repository");
            }
            if source.blob.is_some() {
                die!("--blob can only be used inside a git repository");
            }
            if self.worktree.get() {
                die!("--worktree can only be used inside a git repository");
            }
        }

        if source.file.as_deref() == Some(b"-") {
            source.file = None;
            source.use_stdin = true;
            source.scope = ConfigScope::Command;
        }

        if self.global.get() {
            // It is unknown if HOME/.gitconfig exists, so
            // we do not know if we should write to XDG
            // location; error out even if XDG_CONFIG_HOME
            // is set and points at a sane location.
            source.file = Some(git_global_config().unwrap_or_else(|| die!("$HOME not set")));
            source.scope = ConfigScope::Global;
        } else if self.system.get() {
            source.file = Some(git_system_config());
            source.scope = ConfigScope::System;
        } else if self.local.get() {
            source.file = Some(repo_git_path(repo, "config"));
            source.scope = ConfigScope::Local;
        } else if self.worktree.get() {
            let name = if repo.repository_format_worktree_config.get() {
                "config.worktree"
            } else if has_linked_worktrees(repo) {
                die!(
                    "--worktree cannot be used with multiple working trees unless the config\nextension worktreeConfig is enabled. Please read \"CONFIGURATION FILE\"\nsection in \"git help worktree\" for details"
                );
            } else {
                "config"
            };
            source.file = Some(repo_git_path(repo, name));
            source.scope = ConfigScope::Local;
        } else if let Some(file) = &mut source.file {
            if !is_absolute_path(file) && prefix.is_some() {
                *file = prefix_filename(prefix, file);
            }
            source.scope = ConfigScope::Command;
        } else if source.blob.is_some() {
            source.scope = ConfigScope::Command;
        }

        let mut options = ConfigOptions {
            respect_includes: self.respect_includes.get().unwrap_or(source.file.is_none()),
            ..ConfigOptions::default()
        };
        if have_repository() {
            options.commondir = Some(repo.common_dir().to_vec());
            options.git_dir = Some(repo.git_dir().to_vec());
        }
        Location { source, options, global: self.global.get() }
    }
}

fn has_linked_worktrees(repo: &'static Repository) -> bool {
    if crate::path::file_exists(&[repo.common_dir(), b"/worktrees"].concat()) {
        die!("not ported: listing worktrees");
    }
    false
}

impl Location {
    fn read(&self, f: &mut ConfigFn<'_>) -> i32 {
        config_with_options(f, Some(&self.source), Some(the_repository()), &self.options)
    }

    fn check_write(&self) {
        if self.source.file.is_none() && !have_repository() {
            die!("not in a git directory");
        }
        if self.source.use_stdin {
            die!("writing to stdin is not supported");
        }
        if self.source.blob.is_some() {
            die!("writing config blobs is not supported");
        }
    }

    fn set_multivar(
        &self,
        key: &[u8],
        value: Option<&[u8]>,
        pattern: ValuePattern<'_>,
        comment: Option<&[u8]>,
        multi_replace: bool,
    ) -> i32 {
        let file = self.source.file.as_deref();
        repo_config_set_multivar_in_file_gently(the_repository(), file, key, value, pattern, comment, multi_replace)
    }

    fn set(&self, key: &[u8], comment: Option<&[u8]>, value: Option<&[u8]>) -> i32 {
        repo_config_set_in_file_gently(the_repository(), self.source.file.as_deref(), key, comment, value)
    }

    /// Without a new name the section is removed.
    fn rename_section(&self, old_name: &[u8], new_name: Option<&[u8]>) -> i32 {
        let file = self.source.file.as_deref();
        match repo_config_rename_section_in_file(the_repository(), file, old_name, new_name) {
            0 => die!("no such section: {}", b(old_name)),
            ret => ret.min(0),
        }
    }

    fn list(&self, display: &Display) {
        let ret = self.read(&mut |key, value, kvi| {
            let mut formatted = Vec::new();
            if display.format(&mut formatted, key, value, kvi, true) >= 0 {
                stdout().write(&formatted);
            }
            0
        });
        if ret < 0 {
            match &self.source.file {
                Some(file) => die_errno!("unable to read config file '{}'", b(file)),
                None => die!("error processing config file(s)"),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigType {
    None,
    Bool,
    Int,
    BoolOrInt,
    Path,
    ExpiryDate,
    Color,
    BoolOrStr,
}

fn type_options(ty: &Cell<ConfigType>) -> Vec<Opt<'_>> {
    let set = |new_type: ConfigType| {
        // Complain when there is a new type not equal to the old type.
        // This allows for combinations like '--int --type=int' and
        // '--type=int --type=int', but disallows ones like '--type=bool
        // --int' and '--type=bool
        // --type=int'.
        if ty.get() != ConfigType::None && ty.get() != new_type {
            die_usage!("only one type at a time");
        }
        ty.set(new_type);
        0
    };
    let mut options = vec![
        opt_group("Type"),
        opt_callback(b't', "type", "type", "value is given this type", move |_, arg, _| {
            let Some(arg) = arg else {
                ty.set(ConfigType::None);
                return 0;
            };
            set(match arg {
                b"bool" => ConfigType::Bool,
                b"int" => ConfigType::Int,
                b"bool-or-int" => ConfigType::BoolOrInt,
                b"bool-or-str" => ConfigType::BoolOrStr,
                b"path" => ConfigType::Path,
                b"expiry-date" => ConfigType::ExpiryDate,
                b"color" => ConfigType::Color,
                _ => die!("unrecognized --type argument, {}", b(arg)),
            })
        }),
    ];
    for (name, help, new_type) in [
        ("bool", "value is \"true\" or \"false\"", ConfigType::Bool),
        ("int", "value is decimal number", ConfigType::Int),
        ("bool-or-int", "value is --bool or --int", ConfigType::BoolOrInt),
        ("bool-or-str", "value is --bool or string", ConfigType::BoolOrStr),
        ("path", "value is a path (file or directory name)", ConfigType::Path),
        ("expiry-date", "value is an expiry date", ConfigType::ExpiryDate),
    ] {
        let flags = PARSE_OPT_NOARG | PARSE_OPT_NONEG;
        options.push(opt_callback(0, name, "", help, move |_, _, _| set(new_type)).flags(flags));
    }
    options
}

/// `struct config_display_options` while parsing options.
struct DisplayArgs {
    end_nul: Cell<bool>,
    omit_values: Cell<bool>,
    show_origin: Cell<bool>,
    show_scope: Cell<bool>,
    show_keys: Cell<bool>,
    ty: Cell<ConfigType>,
    default_value: RefCell<OptString>,
}

/// `struct config_display_options`
struct Display {
    end_nul: bool,
    omit_values: bool,
    show_origin: bool,
    show_scope: bool,
    show_keys: bool,
    ty: ConfigType,
    default_value: Option<Vec<u8>>,
    term: u8,
    key_delim: u8,
}

impl DisplayArgs {
    fn new() -> DisplayArgs {
        DisplayArgs {
            end_nul: Cell::new(false),
            omit_values: Cell::new(false),
            show_origin: Cell::new(false),
            show_scope: Cell::new(false),
            show_keys: Cell::new(false),
            ty: Cell::new(ConfigType::None),
            default_value: RefCell::default(),
        }
    }

    fn options(&self) -> Vec<Opt<'_>> {
        let mut options = vec![
            opt_group("Display options"),
            opt_bool(b'z', "null", &self.end_nul, "terminate values with NUL byte"),
            opt_bool(0, "name-only", &self.omit_values, "show variable names only"),
            opt_bool(
                0,
                "show-origin",
                &self.show_origin,
                "show origin of config (file, standard input, blob, command line)",
            ),
            opt_bool(
                0,
                "show-scope",
                &self.show_scope,
                "show scope of config (worktree, local, global, system, command)",
            ),
            opt_bool(0, "show-names", &self.show_keys, "show config keys in addition to their values"),
        ];
        options.extend(type_options(&self.ty));
        options
    }

    /// `display_options_init()`
    fn init(self) -> Display {
        let end_nul = self.end_nul.get();
        Display {
            end_nul,
            omit_values: self.omit_values.get(),
            show_origin: self.show_origin.get(),
            show_scope: self.show_scope.get(),
            show_keys: self.show_keys.get(),
            ty: self.ty.get(),
            default_value: self.default_value.into_inner(),
            term: if end_nul { 0 } else { b'\n' },
            key_delim: if end_nul { b'\n' } else { b' ' },
        }
    }
}

fn add_bool(buf: &mut Vec<u8>, v: bool) {
    buf.extend_from_slice(if v { b"true" } else { b"false" });
}

fn add_bool_or_int(buf: &mut Vec<u8>, v: BoolOrInt) {
    match v {
        BoolOrInt::Bool(v) => add_bool(buf, v),
        BoolOrInt::Int(v) => addf!(*buf, "{}", v),
    }
}

/// Adds what is there, or fails with -1.
fn add_or_fail<T>(buf: &mut Vec<u8>, v: Option<T>, add: fn(&mut Vec<u8>, T)) -> i32 {
    let Some(v) = v else { return -1 };
    add(buf, v);
    0
}

impl Display {
    /// `display_options_init_list()`
    fn init_list(&mut self) {
        self.show_keys = true;
        self.key_delim = if self.end_nul { b'\n' } else { b'=' };
    }

    fn show_origin(&self, kvi: &KeyValueInfo, buf: &mut Vec<u8>) {
        let filename = kvi.filename.as_deref().unwrap_or_default();
        addf!(*buf, "{}:", kvi.origin_type.name());
        if self.end_nul {
            buf.extend_from_slice(filename);
        } else {
            quote_c_style(filename, buf, 0);
        }
        buf.push(if self.end_nul { 0 } else { b'\t' });
    }

    /// `format_config()`: formats the configuration key-value pair and appends
    /// it to `buf`.  Returns a negative value on failure,
    /// 0 on success, 1 on a missing optional value (i.e., telling the
    /// caller to pretend that <key,value> did not exist).
    fn format(&self, buf: &mut Vec<u8>, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo, gently: bool) -> i32 {
        if self.show_scope {
            buf.extend_from_slice(kvi.scope.name().as_bytes());
            buf.push(if self.end_nul { 0 } else { b'\t' });
        }
        if self.show_origin {
            self.show_origin(kvi, buf);
        }
        if self.show_keys {
            buf.extend_from_slice(key);
        }
        let mut res = 0;
        if !self.omit_values {
            if self.show_keys {
                buf.push(self.key_delim);
            }
            res = self.format_value(buf, key, value, kvi, gently);
        }
        buf.push(self.term);
        res
    }

    /// Without `gently` this may die.
    fn format_value(
        &self,
        buf: &mut Vec<u8>,
        key: &[u8],
        value: Option<&[u8]>,
        kvi: &KeyValueInfo,
        gently: bool,
    ) -> i32 {
        match self.ty {
            ConfigType::Int => {
                let v = if gently {
                    value.and_then(git_parse_int64)
                } else {
                    Some(git_config_int64(key, Some(value.unwrap_or_default()), kvi))
                };
                add_or_fail(buf, v, |buf, v| addf!(*buf, "{}", v))
            }
            ConfigType::Bool => {
                let v = if gently { git_parse_maybe_bool(value) } else { Some(git_config_bool(key, value)) };
                add_or_fail(buf, v, add_bool)
            }
            ConfigType::BoolOrInt => {
                let v = if gently {
                    let text = git_parse_maybe_bool_text(value).map(BoolOrInt::Bool);
                    text.or_else(|| value.and_then(git_parse_int).map(BoolOrInt::Int))
                } else {
                    Some(git_config_bool_or_int(key, value, kvi))
                };
                add_or_fail(buf, v, add_bool_or_int)
            }
            // This mode is always gentle.
            ConfigType::BoolOrStr => {
                match git_parse_maybe_bool(value) {
                    Some(v) => add_bool(buf, v),
                    None => buf.extend_from_slice(value.unwrap_or_default()),
                }
                0
            }
            ConfigType::Path => {
                let mut path = None;
                if git_config_pathname(&mut path, key, value) < 0 {
                    return -1;
                }
                match path {
                    Some(path) => buf.extend_from_slice(&path),
                    None if gently => return -1,
                    None => return 1, // :(optional)no-such-file
                }
                0
            }
            ConfigType::ExpiryDate => {
                let mut t = 0;
                if gently {
                    match value.and_then(crate::date::parse_expiry_date) {
                        Some(v) => t = v,
                        None => return -1,
                    }
                } else if git_config_expiry_date(&mut t, key, value) < 0 {
                    return -1;
                }
                addf!(*buf, "{}", t);
                0
            }
            ConfigType::Color => {
                let mut color = Vec::new();
                if gently {
                    match value.and_then(color_parse_quietly) {
                        Some(v) => color = v,
                        None => return -1,
                    }
                } else if git_config_color(&mut color, key, value) < 0 {
                    return -1;
                }
                buf.extend_from_slice(&color);
                0
            }
            ConfigType::None => {
                match value {
                    Some(value) => buf.extend_from_slice(value),
                    // Just show the key name; back out delimiter
                    None if self.show_keys => _ = buf.pop(),
                    None => {}
                }
                0
            }
        }
    }
}

fn check_argc(args: &Args, min: usize, max: usize) {
    if (min..=max).contains(&args.len()) {
        return;
    }
    if min == max {
        die_usage!("wrong number of arguments, should be {}", min);
    }
    die_usage!("wrong number of arguments, should be from {} to {}", min, max);
}

/// The `=` in the last component of a key.
fn equals_in_name(arg: &[u8]) -> Option<usize> {
    let last_dot = arg.iter().rposition(|&c| c == b'.')?;
    Some(last_dot + 1 + arg[last_dot + 1..].iter().position(|&c| c == b'=')?)
}

fn die_missing_set_value(arg: &[u8]) -> ! {
    match equals_in_name(arg).map(|eq| (&arg[..eq], &arg[eq + 1..])) {
        Some((prefix, value)) if git_config_key_is_valid(prefix) => {
            let mut suggestion = Vec::new();
            sq_quote_buf_pretty(&mut suggestion, prefix);
            suggestion.push(b' ');
            sq_quote_buf_pretty(&mut suggestion, value);
            error!("missing value to set to the variable '{}'", b(arg));
            advise!("did you mean:\n\n\tgit config set {}", b(&suggestion));
        }
        _ if git_config_key_is_valid(arg) => _ = error!("missing value to set to the variable '{}'", b(arg)),
        _ => _ = error!("missing value to set to a variable with an invalid name '{}'", b(arg)),
    }
    stdio::exit(129)
}

fn value_pattern(pattern: Option<&[u8]>, fixed: bool) -> ValuePattern<'_> {
    match pattern {
        None => ValuePattern::Any,
        Some(pattern) if fixed => ValuePattern::Fixed(pattern),
        Some(pattern) => ValuePattern::Regex(pattern),
    }
}

fn get_value(
    location: &Location,
    display: &Display,
    key: &[u8],
    pattern: ValuePattern<'_>,
    all: bool,
    key_regexp: bool,
) -> i32 {
    let match_key: Box<dyn Fn(&[u8]) -> bool> = if key_regexp {
        // NEEDSWORK: this naive pattern lowercasing obviously does not
        // work for more complex patterns like "^[^.]*Foo.*bar".
        // Perhaps we should deprecate this altogether someday.
        let mut lowered = key.to_vec();
        let last = lowered.iter().rposition(|&c| c == b'.').map_or(0, |dot| dot + 1);
        lowered[last..].make_ascii_lowercase();
        let first = lowered.iter().position(|&c| c == b'.').unwrap_or(lowered.len());
        lowered[..first].make_ascii_lowercase();
        let Ok(regexp) = Regex::new(&lowered, REG_EXTENDED) else {
            error!("invalid key pattern: {}", b(key));
            return CONFIG_INVALID_PATTERN;
        };
        Box::new(move |k| regexp.is_match(k))
    } else {
        let Ok((parsed, _)) = git_config_parse_key(key) else { return CONFIG_INVALID_KEY };
        Box::new(move |k| k == parsed)
    };
    let match_value: Box<dyn Fn(&[u8]) -> bool + '_> = match pattern {
        ValuePattern::Any => Box::new(|_| true),
        ValuePattern::Never => Box::new(|_| false),
        ValuePattern::Fixed(want) => Box::new(move |value| value == want),
        ValuePattern::Regex(regex) => {
            let (regex, negated) = regex.strip_prefix(b"!").map_or((regex, false), |r| (r, true));
            let Ok(regexp) = Regex::new(regex, REG_EXTENDED) else {
                error!("invalid pattern: {}", b(regex));
                return CONFIG_INVALID_PATTERN;
            };
            Box::new(move |value| regexp.is_match(value) != negated)
        }
    };

    let mut values: Vec<Vec<u8>> = Vec::new();
    location.read(&mut |key, value, kvi| {
        if !match_key(key) || !match_value(value.unwrap_or_default()) {
            return 0;
        }
        let mut formatted = Vec::new();
        let status = display.format(&mut formatted, key, value, kvi, false);
        if status <= 0 {
            values.push(formatted);
        }
        status.min(0)
    });

    if values.is_empty()
        && let Some(default_value) = &display.default_value
    {
        let mut formatted = Vec::new();
        let status = display.format(&mut formatted, key, Some(default_value), &KeyValueInfo::from_param(), false);
        if status < 0 {
            die!("failed to format default config value: {}", b(default_value));
        }
        // default may be a missing optional value
        if status == 0 {
            values.push(formatted);
        }
    }

    let skip = if all { 0 } else { values.len().saturating_sub(1) };
    values[skip..].iter().for_each(|value| stdout().write(value));
    i32::from(values.is_empty())
}

fn normalize_value(key: &[u8], value: &[u8], ty: ConfigType) -> Vec<u8> {
    let kvi = KeyValueInfo::default();
    let mut buf = Vec::new();
    match ty {
        // We don't do normalization for TYPE_PATH here: If
        // the path is like ~/foobar/, we prefer to store
        // "~/foobar/" in the config file, and to expand the ~
        // when retrieving the value.
        // Also don't do normalization for expiry dates.
        ConfigType::None | ConfigType::Path | ConfigType::ExpiryDate => return value.to_vec(),
        ConfigType::Int => addf!(buf, "{}", git_config_int64(key, Some(value), &kvi)),
        ConfigType::Bool => add_bool(&mut buf, git_config_bool(key, Some(value))),
        ConfigType::BoolOrInt => add_bool_or_int(&mut buf, git_config_bool_or_int(key, Some(value), &kvi)),
        ConfigType::BoolOrStr => match git_parse_maybe_bool(Some(value)) {
            Some(v) => add_bool(&mut buf, v),
            None => return value.to_vec(),
        },
        ConfigType::Color => {
            if git_config_color(&mut buf, key, Some(value)) != 0 {
                die!("cannot parse color '{}'", b(value));
            }
            // The contents now are an ANSI escape
            // sequence, not suitable for including within a
            // configuration file. Treat the above as a
            // "sanity-check", and return the given value, which we
            // know is representable as valid color code.
            return value.to_vec();
        }
    }
    buf
}

fn get_color(location: &Location, slot: &[u8], def_color: Option<&[u8]>) -> i32 {
    let mut found = None;
    location.read(&mut |var, value, _| {
        if var == slot {
            if value.is_none() {
                config_error_nonbool(var);
            }
            match value.and_then(color_parse) {
                Some(color) => found = Some(color),
                None => return -1,
            }
        }
        0
    });
    if found.is_none()
        && let Some(def_color) = def_color
    {
        found = color_parse(def_color);
        if found.is_none() {
            return error!("unable to parse default color value");
        }
    }
    stdout().write(&found.unwrap_or_default());
    0
}

fn get_colorbool(location: &Location, slot: &[u8], print: bool) -> i32 {
    let mut found = [GitColorbool::Unknown; 3];
    location.read(&mut |var, value, _| {
        let names = [slot, b"diff.color", b"color.ui"];
        if let Some(i) = names.iter().position(|&name| name == var) {
            found[i] = git_config_colorbool(Some(var), value, git_config_bool);
        }
        0
    });
    let [mut color, diff_color, color_ui] = found;
    if color == GitColorbool::Unknown && slot == b"color.diff" {
        color = diff_color;
    }
    if color == GitColorbool::Unknown {
        color = color_ui;
    }
    if color == GitColorbool::Unknown {
        // default value if none found in config
        color = GitColorbool::Auto;
    }
    let result = want_color_fd(1, color, || pager_in_use() && PAGER_USE_COLOR.get());
    if print {
        puts(if result { "true" } else { "false" });
        return 0;
    }
    i32::from(!result)
}

/// The best values so far: `struct urlmatch_current_candidate_value`.
#[derive(Default)]
struct UrlmatchValues(BTreeMap<Vec<u8>, (Option<Vec<u8>>, KeyValueInfo)>);

impl UrlmatchCallbacks<KeyValueInfo> for UrlmatchValues {
    fn collect(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        self.0.insert(var.to_vec(), (value.map(<[u8]>::to_vec), kvi.clone()));
        0
    }
}

fn get_urlmatch(location: &Location, mut display: Display, var: &[u8], url: &[u8]) -> i32 {
    let url = url_normalize(url).unwrap_or_else(|err| die!("{}", err));
    let var = var.to_ascii_lowercase();
    let (section, key) = match var.iter().position(|&c| c == b'.') {
        Some(dot) => (var[..dot].to_vec(), Some(var[dot + 1..].to_vec())),
        None => (var, None),
    };
    display.show_keys = key.is_none();
    let mut config = UrlmatchConfig { url: Some(url), section, key, ..UrlmatchConfig::default() };
    let mut values = UrlmatchValues::default();
    location.read(&mut |var, value, kvi| urlmatch_config_entry(var, value, kvi, &mut config, &mut values));

    for (key, (value, kvi)) in &values.0 {
        let mut buf = Vec::new();
        if display.format(&mut buf, key, value.as_deref(), kvi, false) == 0 {
            stdout().write(&buf);
        }
    }
    i32::from(values.0.is_empty())
}

fn default_user_config() -> Vec<u8> {
    xstrfmt!(
        "# This is Git's per-user configuration file.\n[user]\n# Please adapt and uncomment the following lines:\n#\tname = {}\n#\temail = {}\n",
        b(&crate::ident::ident_default_name()),
        b(&crate::ident::ident_default_email())
    )
}

fn show_editor(location: &Location) -> i32 {
    let repo = the_repository();
    let source = &location.source;
    if source.file.is_none() && !have_repository() {
        die!("not in a git directory");
    }
    if source.use_stdin {
        die!("editing stdin is not supported");
    }
    if source.blob.is_some() {
        die!("editing blobs is not supported");
    }
    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));
    let config_file = source.file.clone().unwrap_or_else(|| repo_git_path(repo, "config"));
    if location.global {
        let fd = open(&config_file, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o666);
        if fd >= 0 {
            let _ = write_in_full(fd, &default_user_config());
            close(fd);
        } else if errno() != libc::EEXIST {
            die_errno!("cannot create configuration file {}", b(&config_file));
        }
    }
    if launch_editor(&config_file, None, &[]) != 0 { -1 } else { 0 }
}

fn cmd_config_list(mut args: Args, prefix: Prefix) -> i32 {
    let (location, display) = (LocationArgs::new(), DisplayArgs::new());
    let mut options = location.options();
    options.extend(display.options());
    options.extend([opt_group("Other"), location.includes_option()]);
    parse_options(&mut args, prefix, &options, LIST_USAGE, 0);
    drop(options);
    check_argc(&args, 0, 0);

    let location = location.init(prefix);
    let mut display = display.init();
    display.init_list();
    setup_auto_pager("config", true);
    location.list(&display);
    0
}

fn cmd_config_get(mut args: Args, prefix: Prefix) -> i32 {
    let (location, display) = (LocationArgs::new(), DisplayArgs::new());
    let pattern: RefCell<OptString> = RefCell::default();
    let url: RefCell<OptString> = RefCell::default();
    let (all, regexp, fixed) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let mut options = location.options();
    options.extend([
        opt_group("Filter options"),
        opt_bool(0, "all", &all, "return all values for multi-valued config options"),
        opt_bool(0, "regexp", &regexp, "interpret the name as a regular expression"),
        opt_string(0, "value", &pattern, "pattern", "show config with values matching the pattern"),
        opt_bool(0, "fixed-value", &fixed, "use string equality when comparing values to value pattern"),
        opt_string(0, "url", &url, "URL", "show config matching the given URL"),
    ]);
    options.extend(display.options());
    options.extend([
        opt_group("Other"),
        location.includes_option(),
        opt_string(0, "default", &display.default_value, "value", "use default value when missing entry"),
    ]);
    parse_options(&mut args, prefix, &options, GET_USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    check_argc(&args, 1, 1);
    let (pattern, url) = (pattern.into_inner(), url.into_inner());

    if fixed.get() && pattern.is_none() {
        die!("--fixed-value only applies with 'value-pattern'");
    }
    if display.default_value.borrow().is_some() && (all.get() || url.is_some()) {
        die!("--default= cannot be used with --all or --url=");
    }
    if url.is_some() && (all.get() || regexp.get() || pattern.is_some()) {
        die!("--url= cannot be used with --all, --regexp or --value");
    }

    let location = location.init(prefix);
    let display = display.init();
    if display.ty != ConfigType::Color {
        setup_auto_pager("config", true);
    }
    let name = &args[0];
    if let Some(url) = &url {
        get_urlmatch(&location, display, name, url)
    } else if display.ty == ConfigType::Color && name.is_empty() && display.default_value.is_some() {
        get_color(&location, b"", display.default_value.as_deref())
    } else {
        get_value(&location, &display, name, value_pattern(pattern.as_deref(), fixed.get()), all.get(), regexp.get())
    }
}

fn cmd_config_set(mut args: Args, prefix: Prefix) -> i32 {
    let location = LocationArgs::new();
    let ty = Cell::new(ConfigType::None);
    let pattern: RefCell<OptString> = RefCell::default();
    let comment: RefCell<OptString> = RefCell::default();
    let (all, fixed, append) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let mut options = location.options();
    options.extend(type_options(&ty));
    options.extend([
        opt_group("Filter"),
        opt_bool(0, "all", &all, "replace multi-valued config option with new value"),
        opt_string(0, "value", &pattern, "pattern", "show config with values matching the pattern"),
        opt_bool(0, "fixed-value", &fixed, "use string equality when comparing values to value pattern"),
        opt_group("Other"),
        opt_string(0, "comment", &comment, "value", "human-readable comment string (# will be prepended as needed)"),
        opt_bool(0, "append", &append, "add a new line without altering any existing values"),
    ]);
    parse_options(&mut args, prefix, &options, SET_USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    if args.len() == 1 {
        die_missing_set_value(&args[0]);
    }
    check_argc(&args, 2, 2);
    let pattern = pattern.into_inner();

    if fixed.get() && pattern.is_none() {
        die!("--fixed-value only applies with --value=<pattern>");
    }
    if append.get() && pattern.is_some() {
        die!("--append cannot be used with --value=<pattern>");
    }
    let comment = git_config_prepare_comment_string(comment.into_inner().as_deref());

    let location = location.init(prefix);
    location.check_write();

    let name = &args[0];
    let value = normalize_value(name, &args[1], ty.get());
    if all.get() || append.get() || pattern.is_some() {
        let pattern = if append.get() { ValuePattern::Never } else { value_pattern(pattern.as_deref(), fixed.get()) };
        return location.set_multivar(name, Some(&value), pattern, comment.as_deref(), all.get());
    }
    let ret = location.set(name, comment.as_deref(), Some(&value));
    if ret == CONFIG_NOTHING_SET {
        error!(
            "cannot overwrite multiple values with a single value\n       Use --value=<pattern>, --append or --all to change {}.",
            b(name)
        );
    }
    ret
}

fn cmd_config_unset(mut args: Args, prefix: Prefix) -> i32 {
    let location = LocationArgs::new();
    let pattern: RefCell<OptString> = RefCell::default();
    let (all, fixed) = (Cell::new(false), Cell::new(false));
    let mut options = location.options();
    options.extend([
        opt_group("Filter"),
        opt_bool(0, "all", &all, "unset all multi-valued config options"),
        opt_string(0, "value", &pattern, "pattern", "unset multi-valued config options with matching values"),
        opt_bool(0, "fixed-value", &fixed, "use string equality when comparing values to value pattern"),
    ]);
    parse_options(&mut args, prefix, &options, UNSET_USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    check_argc(&args, 1, 1);
    let pattern = pattern.into_inner();

    if fixed.get() && pattern.is_none() {
        die!("--fixed-value only applies with 'value-pattern'");
    }

    let location = location.init(prefix);
    location.check_write();
    if all.get() || pattern.is_some() {
        location.set_multivar(&args[0], None, value_pattern(pattern.as_deref(), fixed.get()), None, all.get())
    } else {
        location.set(&args[0], None, None)
    }
}

/// Parses the options of a subcommand that only has the common ones and writes
/// to the configuration.
fn parse_location(args: &mut Args, prefix: Prefix, usage: &[&str], flags: u32, argc: usize) -> Location {
    let location = LocationArgs::new();
    parse_options(args, prefix, &location.options(), usage, flags);
    check_argc(args, argc, argc);
    let location = location.init(prefix);
    location.check_write();
    location
}

fn cmd_config_rename_section(mut args: Args, prefix: Prefix) -> i32 {
    let location = parse_location(&mut args, prefix, RENAME_SECTION_USAGE, PARSE_OPT_STOP_AT_NON_OPTION, 2);
    location.rename_section(&args[0], Some(&args[1]))
}

fn cmd_config_remove_section(mut args: Args, prefix: Prefix) -> i32 {
    let location = parse_location(&mut args, prefix, REMOVE_SECTION_USAGE, PARSE_OPT_STOP_AT_NON_OPTION, 1);
    location.rename_section(&args[0], None)
}

fn cmd_config_edit(mut args: Args, prefix: Prefix) -> i32 {
    show_editor(&parse_location(&mut args, prefix, EDIT_USAGE, 0, 0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Unset,
    Get,
    GetAll,
    GetRegexp,
    ReplaceAll,
    Add,
    UnsetOne,
    UnsetAll,
    RenameSection,
    RemoveSection,
    List,
    Edit,
    Set,
    SetAll,
    GetColor,
    GetColorbool,
    GetUrlmatch,
}

fn cmd_config_actions(mut args: Args, prefix: Prefix) -> i32 {
    use Action::*;
    let (location, display) = (LocationArgs::new(), DisplayArgs::new());
    let actions = Cell::new(Unset);
    let comment: RefCell<OptString> = RefCell::default();
    let fixed = Cell::new(false);
    let mode = |short, name, help, action| opt_cmdmode(short, name, &actions, help, action);
    let mut options = location.options();
    options.extend([
        opt_group("Action"),
        mode(0, "get", "get value: name [<value-pattern>]", Get),
        mode(0, "get-all", "get all values: key [<value-pattern>]", GetAll),
        mode(0, "get-regexp", "get values for regexp: name-regex [<value-pattern>]", GetRegexp),
        mode(0, "get-urlmatch", "get value specific for the URL: section[.var] URL", GetUrlmatch),
        mode(0, "replace-all", "replace all matching variables: name value [<value-pattern>]", ReplaceAll),
        mode(0, "add", "add a new variable: name value", Add),
        mode(0, "unset", "remove a variable: name [<value-pattern>]", UnsetOne),
        mode(0, "unset-all", "remove all matches: name [<value-pattern>]", UnsetAll),
        mode(0, "rename-section", "rename section: old-name new-name", RenameSection),
        mode(0, "remove-section", "remove a section: name", RemoveSection),
        mode(b'l', "list", "list all", List),
        mode(b'e', "edit", "open an editor", Edit),
        mode(0, "get-color", "find the color configured: slot [<default>]", GetColor),
        mode(0, "get-colorbool", "find the color setting: slot [<stdout-is-tty>]", GetColorbool),
    ]);
    options.extend(display.options());
    options.extend([
        opt_group("Other"),
        opt_string(0, "default", &display.default_value, "value", "with --get, use default value when missing entry"),
        opt_string(0, "comment", &comment, "value", "human-readable comment string (# will be prepended as needed)"),
        opt_bool(0, "fixed-value", &fixed, "use string equality when comparing values to value pattern"),
        location.includes_option(),
    ]);
    parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    drop(options);
    let mut action = actions.get();
    let (fixed, comment) = (fixed.get(), comment.into_inner());

    let location = location.init(prefix);
    let mut display = display.init();

    if matches!(action, GetColor | GetColorbool) && display.ty != ConfigType::None {
        die_usage!("--get-color and variable type are incoherent");
    }

    if action == Unset {
        action = match args.len() {
            1 => Get,
            2 => Set,
            3 => SetAll,
            _ => die_usage!("no action specified"),
        };
        if args.len() == 1 && equals_in_name(&args[0]).is_some() {
            die_missing_set_value(&args[0]);
        }
    }
    if display.omit_values && !matches!(action, List | GetRegexp) {
        die_usage!("--name-only is only applicable to --list or --get-regexp");
    }
    if display.show_origin && !matches!(action, Get | GetAll | GetRegexp | List) {
        die_usage!("--show-origin is only applicable to --get, --get-all, --get-regexp, and --list");
    }
    if display.default_value.is_some() && action != Get {
        die_usage!("--default is only applicable to --get");
    }
    if comment.is_some() && !matches!(action, Add | Set | SetAll | ReplaceAll) {
        die_usage!("--comment is only applicable to add/set/replace operations");
    }

    // check usage of --fixed-value
    if fixed {
        let allowed_usage = match action {
            // The value pattern follows the name,
            Get | GetAll | GetRegexp | UnsetOne | UnsetAll => args.len() > 1,
            // or the name and the value;
            SetAll | ReplaceAll => args.len() > 2,
            // other options don't allow --fixed-value
            _ => false,
        };
        if !allowed_usage {
            die_usage!("--fixed-value only applies with 'value-pattern'");
        }
    }

    let comment = git_config_prepare_comment_string(comment.as_deref());
    let comment = comment.as_deref();

    // The following actions may produce more than one line of output and
    // should therefore be paged.
    if matches!(action, List | GetAll | GetRegexp | GetUrlmatch) {
        setup_auto_pager("config", true);
    }

    let arg = |i: usize| args.get(i).map(|a| &a[..]);
    let pattern = |i: usize| value_pattern(arg(i), fixed);
    match action {
        List => {
            check_argc(&args, 0, 0);
            display.init_list();
            location.list(&display);
            0
        }
        Edit => show_editor(&location),
        Set | SetAll | Add | ReplaceAll => {
            location.check_write();
            check_argc(&args, 2, if matches!(action, Set | Add) { 2 } else { 3 });
            let name = &args[0];
            let value = normalize_value(name, &args[1], display.ty);
            match action {
                Add => location.set_multivar(name, Some(&value), ValuePattern::Never, comment, false),
                SetAll | ReplaceAll => {
                    location.set_multivar(name, Some(&value), pattern(2), comment, action == ReplaceAll)
                }
                _ => {
                    let ret = location.set(name, comment, Some(&value));
                    if ret == CONFIG_NOTHING_SET {
                        error!(
                            "cannot overwrite multiple values with a single value\n       Use a regexp, --add or --replace-all to change {}.",
                            b(name)
                        );
                    }
                    ret
                }
            }
        }
        Get | GetAll | GetRegexp => {
            check_argc(&args, 1, 2);
            display.show_keys |= action == GetRegexp;
            get_value(&location, &display, &args[0], pattern(1), action != Get, action == GetRegexp)
        }
        GetUrlmatch => {
            check_argc(&args, 2, 2);
            get_urlmatch(&location, display, &args[0], &args[1])
        }
        UnsetOne | UnsetAll => {
            location.check_write();
            check_argc(&args, 1, 2);
            location.set_multivar(&args[0], None, pattern(1), None, action == UnsetAll)
        }
        RenameSection => {
            location.check_write();
            check_argc(&args, 2, 2);
            location.rename_section(&args[0], arg(1))
        }
        RemoveSection => {
            location.check_write();
            check_argc(&args, 1, 1);
            location.rename_section(&args[0], None)
        }
        GetColor => {
            check_argc(&args, 1, 2);
            get_color(&location, &args[0], arg(1))
        }
        GetColorbool => {
            check_argc(&args, 1, 2);
            if let Some(tty) = arg(1) {
                COLOR_STDOUT_IS_TTY.store(i32::from(git_config_bool(b"command line", Some(tty))), Relaxed);
            }
            get_colorbool(&location, &args[0], args.len() == 2)
        }
        Unset => BUG!("no action"),
    }
}

pub fn cmd_config(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let subcommand: Cell<Option<fn(Args, Prefix) -> i32>> = Cell::new(None);
    let options = [
        opt_subcommand("list", &subcommand, cmd_config_list as fn(Args, Prefix) -> i32),
        opt_subcommand("get", &subcommand, cmd_config_get),
        opt_subcommand("set", &subcommand, cmd_config_set),
        opt_subcommand("unset", &subcommand, cmd_config_unset),
        opt_subcommand("rename-section", &subcommand, cmd_config_rename_section),
        opt_subcommand("remove-section", &subcommand, cmd_config_remove_section),
        opt_subcommand("edit", &subcommand, cmd_config_edit),
    ];

    // This is somewhat hacky: we first parse the command line while
    // keeping all args intact in order to determine whether a subcommand
    // has been specified. If so, we re-parse it a second time, but this
    // time we drop KEEP_ARGV0. This is so that we don't munge the command
    // line in case no subcommand was given, which would otherwise confuse
    // us when parsing the legacy-style modes that don't use subcommands.
    let flags = PARSE_OPT_SUBCOMMAND_OPTIONAL | PARSE_OPT_KEEP_UNKNOWN_OPT;
    parse_options(&mut args, prefix, &options, USAGE, flags | PARSE_OPT_KEEP_ARGV0);
    if subcommand.get().is_some() {
        parse_options(&mut args, prefix, &options, USAGE, flags);
    }
    match subcommand.get() {
        Some(subcommand) => subcommand(args, prefix),
        None => cmd_config_actions(args, prefix),
    }
}
