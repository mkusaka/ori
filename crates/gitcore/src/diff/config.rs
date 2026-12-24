//! Configuration of diffs, and parsing of values that options share with it.

use super::*;
use crate::color::*;
use crate::config::*;
use crate::cstdlib::StrCase;
use crate::ctype::isdigit;
use crate::environment::{Flag, Int, Text, git_default_config};
use crate::parse::git_parse_maybe_bool;
use crate::usage::b;
use crate::userdiff::{ExternalDiff, userdiff_config};
use crate::xdiff::{
    XDF_HISTOGRAM_DIFF, XDF_IGNORE_WHITESPACE, XDF_IGNORE_WHITESPACE_AT_EOL, XDF_IGNORE_WHITESPACE_CHANGE,
    XDF_NEED_MINIMAL, XDF_PATIENCE_DIFF, XDF_WHITESPACE_FLAGS,
};
use std::sync::{Mutex, RwLock};

pub(super) static DIFF_DETECT_RENAME_DEFAULT: Int = Int::new(0);
pub(super) static DIFF_INDENT_HEURISTIC: Flag = Flag::new(true);
pub(super) static DIFF_RENAME_LIMIT_DEFAULT: Int = Int::new(1000);
pub(super) static DIFF_SUPPRESS_BLANK_EMPTY: Flag = Flag::new(false);
pub(super) static DIFF_INTERHUNK_CONTEXT_DEFAULT: Int = Int::new(0);
pub(super) static DIFF_CONTEXT_DEFAULT: Int = Int::new(3);
pub(super) static DIFF_WORD_REGEX_CFG: Text = Text::new();
static DIFF_ORDER_FILE_CFG: Text = Text::new();
pub static DIFF_AUTO_REFRESH_INDEX: Flag = Flag::new(true);
pub(super) static DIFF_MNEMONIC_PREFIX: Flag = Flag::new(false);
static DIFF_NO_PREFIX: Flag = Flag::new(false);
static DIFF_SRC_PREFIX: Text = Text::new();
static DIFF_DST_PREFIX: Text = Text::new();
static DIFF_RELATIVE: Flag = Flag::new(false);
pub(super) static DIFF_STAT_NAME_WIDTH: Int = Int::new(0);
pub(super) static DIFF_STAT_GRAPH_WIDTH: Int = Int::new(0);

/// Defaults that are not plain numbers or strings.
#[derive(Clone)]
struct Defaults {
    use_color: GitColorbool,
    color_moved: ColorMoved,
    color_moved_ws: u64,
    external: ExternalDiff,
    dirstat_permille: i32,
    algorithm: u64,
    ws_error_highlight: u32,
    // default_diff_options
    flags: DiffFlags,
    submodule_format: DiffSubmoduleFormat,
}

static DEFAULTS: Mutex<Option<Defaults>> = Mutex::new(None);

fn with_defaults<T>(f: impl FnOnce(&mut Defaults) -> T) -> T {
    let mut defaults = DEFAULTS.lock().unwrap_or_else(|e| e.into_inner());
    f(defaults.get_or_insert_with(|| Defaults {
        use_color: GitColorbool::Unknown,
        color_moved: ColorMoved::No,
        color_moved_ws: 0,
        external: ExternalDiff::default(),
        dirstat_permille: 30,
        algorithm: 0,
        ws_error_highlight: WSEH_NEW,
        flags: DiffFlags::default(),
        submodule_format: DiffSubmoduleFormat::Short,
    }))
}

/// `enum color_diff`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum ColorDiff {
    Reset,
    Context,
    Metainfo,
    Fraginfo,
    FileOld,
    FileNew,
    Commit,
    Whitespace,
    Funcinfo,
    FileOldMoved,
    FileOldMovedAlt,
    FileOldMovedDim,
    FileOldMovedAltDim,
    FileNewMoved,
    FileNewMovedAlt,
    FileNewMovedDim,
    FileNewMovedAltDim,
    ContextDim,
    FileOldDim,
    FileNewDim,
    ContextBold,
    FileOldBold,
    FileNewBold,
}

/// `diff_colors`, by [`ColorDiff`].
static DIFF_COLORS: RwLock<[&[u8]; 23]> = RwLock::new([
    GIT_COLOR_RESET,
    GIT_COLOR_NORMAL,
    GIT_COLOR_BOLD,
    GIT_COLOR_CYAN,
    GIT_COLOR_RED,
    GIT_COLOR_GREEN,
    GIT_COLOR_YELLOW,
    GIT_COLOR_BG_RED,
    GIT_COLOR_NORMAL,
    GIT_COLOR_BOLD_MAGENTA,
    GIT_COLOR_BOLD_BLUE,
    GIT_COLOR_FAINT,
    GIT_COLOR_FAINT_ITALIC,
    GIT_COLOR_BOLD_CYAN,
    GIT_COLOR_BOLD_YELLOW,
    GIT_COLOR_FAINT,
    GIT_COLOR_FAINT_ITALIC,
    GIT_COLOR_FAINT,
    GIT_COLOR_FAINT_RED,
    GIT_COLOR_FAINT_GREEN,
    GIT_COLOR_BOLD,
    GIT_COLOR_BOLD_RED,
    GIT_COLOR_BOLD_GREEN,
]);

/// By [`ColorDiff`]
pub const COLOR_DIFF_SLOTS: [Option<&str>; 23] = [
    None,
    Some("context"),
    Some("meta"),
    Some("frag"),
    Some("old"),
    Some("new"),
    Some("commit"),
    Some("whitespace"),
    Some("func"),
    Some("oldMoved"),
    Some("oldMovedAlternative"),
    Some("oldMovedDimmed"),
    Some("oldMovedAlternativeDimmed"),
    Some("newMoved"),
    Some("newMovedAlternative"),
    Some("newMovedDimmed"),
    Some("newMovedAlternativeDimmed"),
    Some("contextDimmed"),
    Some("oldDimmed"),
    Some("newDimmed"),
    Some("contextBold"),
    Some("oldBold"),
    Some("newBold"),
];

pub(super) fn diff_color(ix: ColorDiff) -> &'static [u8] {
    DIFF_COLORS.read().unwrap_or_else(|e| e.into_inner())[ix as usize]
}

fn parse_diff_color_slot(var: &[u8]) -> Option<usize> {
    if var.strcaseeq(b"plain") {
        return Some(ColorDiff::Context as usize);
    }
    lookup_config(&COLOR_DIFF_SLOTS, var)
}

/// Returns messages about the errors found, if any.
pub(super) fn parse_dirstat_params(flags: &mut DiffFlags, permille: &mut i32, params: &[u8]) -> Option<Vec<u8>> {
    let mut errmsg = Vec::new();
    if params.is_empty() {
        return None;
    }
    for p in params.split(|&c| c == b',') {
        match p {
            b"changes" => (flags.dirstat_by_line, flags.dirstat_by_file) = (false, false),
            b"lines" => (flags.dirstat_by_line, flags.dirstat_by_file) = (true, false),
            b"files" => (flags.dirstat_by_line, flags.dirstat_by_file) = (false, true),
            b"noncumulative" => flags.dirstat_cumulative = false,
            b"cumulative" => flags.dirstat_cumulative = true,
            [c, ..] if isdigit(*c) => {
                let (value, len) = crate::cstdlib::strtoumax(p);
                let mut value = value.wrapping_mul(10) as i32;
                let mut end = &p[len..];
                if let [b'.', digit, rest @ ..] = end
                    && isdigit(*digit)
                {
                    // only use first digit
                    value = value.wrapping_add(i32::from(digit - b'0'));
                    // .. and ignore any further digits
                    end = &rest[rest.iter().take_while(|&&c| isdigit(c)).count()..];
                } else if let [b'.', rest @ ..] = end {
                    end = rest;
                }
                if end.is_empty() {
                    *permille = value;
                } else {
                    addf!(errmsg, _("  Failed to parse dirstat cut-off percentage '{}'\n"), b(p));
                }
            }
            _ => addf!(errmsg, _("  Unknown dirstat parameter '{}'\n"), b(p)),
        }
    }
    (!errmsg.is_empty()).then_some(errmsg)
}

pub(super) fn parse_submodule_params(value: &[u8]) -> Option<DiffSubmoduleFormat> {
    match value {
        b"log" => Some(DiffSubmoduleFormat::Log),
        b"short" => Some(DiffSubmoduleFormat::Short),
        b"diff" => Some(DiffSubmoduleFormat::InlineDiff),
        _ => None,
    }
}

/// `handle_ignore_submodules_arg()` of submodule.c
pub fn handle_ignore_submodules_arg(flags: &mut DiffFlags, arg: &[u8]) {
    flags.ignore_submodule_set = true;
    flags.ignore_submodules = false;
    flags.ignore_untracked_in_submodules = false;
    flags.ignore_dirty_submodules = false;

    match arg {
        b"all" => flags.ignore_submodules = true,
        b"untracked" => flags.ignore_untracked_in_submodules = true,
        b"dirty" => flags.ignore_dirty_submodules = true,
        b"none" => {}
        _ => die!("bad --ignore-submodules argument: {}", b(arg)),
    }
    // Please update _git_status() in git-completion.bash when you
    // add new options
}

pub fn git_config_rename(var: &[u8], value: Option<&[u8]>) -> i32 {
    match value {
        None => DIFF_DETECT_RENAME,
        Some(v) if v.strcaseeq(b"copies") || v.strcaseeq(b"copy") => DIFF_DETECT_COPY,
        Some(_) if git_config_bool(var, value) => DIFF_DETECT_RENAME,
        Some(_) => 0,
    }
}

/// The `XDF_*` flags for the algorithm, or `None` if it is unknown.
pub fn parse_algorithm_value(value: &[u8]) -> Option<u64> {
    let is = |name: &str| value.strcaseeq(name.as_bytes());
    match () {
        () if is("myers") || is("default") => Some(0),
        () if is("minimal") => Some(XDF_NEED_MINIMAL),
        () if is("patience") => Some(XDF_PATIENCE_DIFF),
        () if is("histogram") => Some(XDF_HISTOGRAM_DIFF),
        () => None,
    }
}

/// Fails with the offset of the first unknown token.
pub(super) fn parse_ws_error_highlight(orig_arg: &[u8]) -> Result<u32, usize> {
    let mut arg = orig_arg;
    let mut val = 0;
    while !arg.is_empty() {
        let token = arg.split(|&c| c == b',').next().unwrap_or(b"");
        match token {
            b"none" => val = 0,
            b"default" => val = WSEH_NEW,
            b"all" => val = WSEH_NEW | WSEH_OLD | WSEH_CONTEXT,
            b"new" => val |= WSEH_NEW,
            b"old" => val |= WSEH_OLD,
            b"context" => val |= WSEH_CONTEXT,
            _ => return Err(orig_arg.len() - arg.len()),
        }
        arg = arg.get(token.len() + 1..).unwrap_or(b"");
    }
    Ok(val)
}

/// These are to give UI layer defaults.
/// The core-level commands such as git-diff-files should
/// never be affected by the setting of diff.renames
/// the user happens to have in the configuration file.
pub fn init_diff_ui_defaults() {
    DIFF_DETECT_RENAME_DEFAULT.set(DIFF_DETECT_RENAME);
}

pub fn git_diff_heuristic_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"diff.indentheuristic" {
        DIFF_INDENT_HEURISTIC.set(git_config_bool(var, value));
    }
    0
}

/// Reports an error if the mode is unknown.
pub(super) fn parse_color_moved(arg: Option<&[u8]>) -> Option<ColorMoved> {
    match git_parse_maybe_bool(arg) {
        Some(false) => return Some(ColorMoved::No),
        Some(true) => return Some(COLOR_MOVED_DEFAULT),
        None => {}
    }
    match arg.unwrap_or(b"") {
        b"no" => Some(ColorMoved::No),
        b"plain" => Some(ColorMoved::Plain),
        b"blocks" => Some(ColorMoved::Blocks),
        b"zebra" => Some(ColorMoved::Zebra),
        b"default" => Some(COLOR_MOVED_DEFAULT),
        b"dimmed-zebra" | b"dimmed_zebra" => Some(ColorMoved::ZebraDim),
        _ => {
            error!("color moved setting must be one of 'no', 'default', 'blocks', 'zebra', 'dimmed-zebra', 'plain'");
            None
        }
    }
}

/// The result contains `COLOR_MOVED_WS_ERROR` after errors, which are reported.
pub(super) fn parse_color_moved_ws(arg: &[u8]) -> u64 {
    let mut ret = 0;
    let mut l: StringList = StringList::new();
    l.split_f(arg, b",", None, crate::string_list::STRING_LIST_SPLIT_TRIM);
    for mode in l.strings() {
        match mode {
            b"no" => ret = 0,
            b"ignore-space-change" => ret |= XDF_IGNORE_WHITESPACE_CHANGE,
            b"ignore-space-at-eol" => ret |= XDF_IGNORE_WHITESPACE_AT_EOL,
            b"ignore-all-space" => ret |= XDF_IGNORE_WHITESPACE,
            b"allow-indentation-change" => ret |= COLOR_MOVED_WS_ALLOW_INDENTATION_CHANGE,
            _ => {
                ret |= COLOR_MOVED_WS_ERROR;
                error!(
                    "unknown color-moved-ws mode '{}', possible values are 'ignore-space-change', \
                     'ignore-space-at-eol', 'ignore-all-space', 'allow-indentation-change'",
                    b(mode)
                );
            }
        }
    }
    if ret & COLOR_MOVED_WS_ALLOW_INDENTATION_CHANGE != 0 && ret & XDF_WHITESPACE_FLAGS != 0 {
        error!("color-moved-ws: allow-indentation-change cannot be combined with other whitespace modes");
        ret |= COLOR_MOVED_WS_ERROR;
    }
    ret
}

/// `git_config_string()` into a global.
fn config_text(dest: &Text, var: &[u8], value: Option<&[u8]>) -> i32 {
    let mut new = None;
    let ret = git_config_string(&mut new, var, value);
    if ret == 0 {
        dest.set(new);
    }
    ret
}

pub fn git_diff_ui_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    match var {
        b"diff.color" | b"color.diff" => {
            let color = git_config_colorbool(Some(var), value, git_config_bool);
            with_defaults(|d| d.use_color = color);
            return 0;
        }
        b"diff.colormoved" => {
            let Some(cm) = parse_color_moved(value) else { return -1 };
            with_defaults(|d| d.color_moved = cm);
            return 0;
        }
        b"diff.colormovedws" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let cm = parse_color_moved_ws(value);
            if cm & COLOR_MOVED_WS_ERROR != 0 {
                return -1;
            }
            with_defaults(|d| d.color_moved_ws = cm);
            return 0;
        }
        b"diff.context" | b"diff.interhunkcontext" => {
            let val = git_config_int(var, value, kvi);
            if val < 0 {
                return -1;
            }
            let dest = if var == b"diff.context" { &DIFF_CONTEXT_DEFAULT } else { &DIFF_INTERHUNK_CONTEXT_DEFAULT };
            dest.set(val);
            return 0;
        }
        b"diff.renames" => {
            DIFF_DETECT_RENAME_DEFAULT.set(git_config_rename(var, value));
            return 0;
        }
        b"diff.autorefreshindex" => {
            DIFF_AUTO_REFRESH_INDEX.set(git_config_bool(var, value));
            return 0;
        }
        b"diff.mnemonicprefix" => {
            DIFF_MNEMONIC_PREFIX.set(git_config_bool(var, value));
            return 0;
        }
        b"diff.noprefix" => {
            DIFF_NO_PREFIX.set(git_config_bool(var, value));
            return 0;
        }
        b"diff.srcprefix" => return config_text(&DIFF_SRC_PREFIX, var, value),
        b"diff.dstprefix" => return config_text(&DIFF_DST_PREFIX, var, value),
        b"diff.relative" => {
            DIFF_RELATIVE.set(git_config_bool(var, value));
            return 0;
        }
        b"diff.statnamewidth" => {
            DIFF_STAT_NAME_WIDTH.set(git_config_int(var, value, kvi));
            return 0;
        }
        b"diff.statgraphwidth" => {
            DIFF_STAT_GRAPH_WIDTH.set(git_config_int(var, value, kvi));
            return 0;
        }
        b"diff.external" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            with_defaults(|d| d.external.cmd = Some(value.to_vec()));
            return 0;
        }
        b"diff.trustexitcode" => {
            let trust = git_config_bool(var, value);
            with_defaults(|d| d.external.trust_exit_code = trust);
            return 0;
        }
        b"diff.wordregex" => return config_text(&DIFF_WORD_REGEX_CFG, var, value),
        b"diff.orderfile" => {
            let mut path = None;
            let ret = git_config_pathname(&mut path, var, value);
            DIFF_ORDER_FILE_CFG.set(path);
            return ret;
        }
        b"diff.ignoresubmodules" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let mut flags = with_defaults(|d| d.flags);
            handle_ignore_submodules_arg(&mut flags, value);
            with_defaults(|d| d.flags = flags);
        }
        b"diff.submodule" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            match parse_submodule_params(value) {
                Some(format) => with_defaults(|d| d.submodule_format = format),
                None => warning!("Unknown value for 'diff.submodule' config variable: '{}'", b(value)),
            }
            return 0;
        }
        b"diff.algorithm" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let Some(algorithm) = parse_algorithm_value(value) else {
                return error!("unknown value for config '{}': {}", b(var), b(value));
            };
            with_defaults(|d| d.algorithm = algorithm);
            return 0;
        }
        _ => {}
    }

    if git_color_config(var, value, git_config_bool) < 0 {
        return -1;
    }
    git_diff_basic_config(var, value, kvi)
}

pub fn git_diff_basic_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if var == b"diff.renamelimit" {
        DIFF_RENAME_LIMIT_DEFAULT.set(git_config_int(var, value, kvi));
        return 0;
    }

    if userdiff_config(var, value) < 0 {
        return -1;
    }

    if let Some(name) = var.strip_prefix(b"diff.color.").or_else(|| var.strip_prefix(b"color.diff.")) {
        let Some(slot) = parse_diff_color_slot(name) else { return 0 };
        let Some(value) = value else { return config_error_nonbool(var) };
        let Some(color) = color_parse(value) else { return -1 };
        DIFF_COLORS.write().unwrap_or_else(|e| e.into_inner())[slot] = color.leak();
        return 0;
    }

    match var {
        b"diff.wserrorhighlight" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let Ok(val) = parse_ws_error_highlight(value) else {
                return error!("unknown value for config '{}': {}", b(var), b(value));
            };
            with_defaults(|d| d.ws_error_highlight = val);
            return 0;
        }
        // like GNU diff's --suppress-blank-empty option;
        // the second one is for backwards compatibility
        b"diff.suppressblankempty" | b"diff.suppress-blank-empty" => {
            DIFF_SUPPRESS_BLANK_EMPTY.set(git_config_bool(var, value));
            return 0;
        }
        b"diff.dirstat" => {
            let Some(value) = value else { return config_error_nonbool(var) };
            let errors = with_defaults(|d| parse_dirstat_params(&mut d.flags, &mut d.dirstat_permille, value));
            if let Some(errmsg) = errors {
                warning!("Found errors in 'diff.dirstat' config variable:\n{}", b(&errmsg));
            }
            return 0;
        }
        _ => {}
    }

    if git_diff_heuristic_config(var, value) < 0 {
        return -1;
    }

    git_default_config(var, value, kvi)
}

/// `external_diff_cfg`
pub(super) fn external_diff_cfg() -> ExternalDiff {
    with_defaults(|d| d.external.clone())
}

/// `diff_color_moved_default`
pub(super) fn diff_color_moved_default() -> ColorMoved {
    with_defaults(|d| d.color_moved)
}

/// Makes [`diff_set_default_prefix`] ignore the configuration.
pub(super) fn diff_forget_configured_prefixes() {
    DIFF_SRC_PREFIX.set(None);
    DIFF_DST_PREFIX.set(None);
}

pub fn diff_set_noprefix(options: &mut DiffOptions) {
    options.a_prefix = Some(Vec::new());
    options.b_prefix = Some(Vec::new());
}

pub fn diff_set_default_prefix(options: &mut DiffOptions) {
    options.a_prefix = Some(DIFF_SRC_PREFIX.get().unwrap_or_else(|| b"a/".to_vec()));
    options.b_prefix = Some(DIFF_DST_PREFIX.get().unwrap_or_else(|| b"b/".to_vec()));
}

impl DiffOptions {
    /// `repo_diff_setup()`
    pub fn new(r: &'static Repository) -> DiffOptions {
        let defaults = with_defaults(|d| d.clone());
        let mut flags = defaults.flags;
        flags.rename_empty = true;
        flags.relative_name = DIFF_RELATIVE.get();
        if !flags.ignore_submodule_set {
            flags.ignore_untracked_in_submodules = true;
        }
        let mut xdl_opts = defaults.algorithm;
        if DIFF_INDENT_HEURISTIC.get() {
            xdl_opts |= crate::xdiff::XDF_INDENT_HEURISTIC;
        }

        let mut options = DiffOptions {
            queue: Vec::new(),
            orderfile: DIFF_ORDER_FILE_CFG.get(),
            rotate_to: None,
            skip_instead_of_rotate: false,
            rotate_to_strict: false,
            pickaxe: None,
            pickaxe_opts: 0,
            ignore_regex: Vec::new(),
            single_follow: None,
            a_prefix: None,
            b_prefix: None,
            line_prefix: None,
            flags,
            filter: 0,
            filter_not: 0,
            use_color: defaults.use_color,
            context: DIFF_CONTEXT_DEFAULT.get() as u32,
            interhunkcontext: DIFF_INTERHUNK_CONTEXT_DEFAULT.get() as u32,
            break_opt: -1,
            detect_rename: DIFF_DETECT_RENAME_DEFAULT.get(),
            irreversible_delete: false,
            skip_stat_unmatch: 0,
            line_termination: b'\n',
            output_format: 0,
            rename_score: 0,
            rename_limit: -1,
            needed_rename_limit: 0,
            degraded_cc_to_c: false,
            show_rename_progress: false,
            dirstat_permille: defaults.dirstat_permille,
            abbrev: crate::environment::DEFAULT_ABBREV.get(),
            max_changes: 0,
            ita_invisible_in_index: false,
            ws_error_highlight: defaults.ws_error_highlight,
            prefix: None,
            prefix_length: 0,
            stat_sep: None,
            xdl_opts,
            ignore_driver_algorithm: false,
            anchors: Vec::new(),
            stat_width: 0,
            stat_name_width: 0,
            stat_graph_width: 0,
            stat_count: 0,
            word_regex: None,
            word_diff: DiffWordsType::None,
            submodule_format: defaults.submodule_format,
            objfind: None,
            found_changes: false,
            found_follow: false,
            skip_resolving_statuses: false,
            set_default: None,
            file: DiffFile::Stdout,
            close_file: false,
            output_indicators: *b"+- ",
            pathspec: Pathspec::default(),
            pathchange: None,
            change: None,
            add_remove: None,
            format_callback: None,
            output_prefix: None,
            diff_path_counter: 0,
            emitted_symbols: None,
            color_moved: defaults.color_moved,
            color_moved_ws_handling: defaults.color_moved_ws,
            repo: r,
            additional_path_headers: None,
            no_free: false,
            max_depth: 0,
            max_depth_valid: false,
        };

        if DIFF_NO_PREFIX.get() {
            diff_set_noprefix(&mut options);
        } else if !DIFF_MNEMONIC_PREFIX.get() {
            diff_set_default_prefix(&mut options);
        }
        options
    }

    /// `struct diff_options opts = { 0 }` without `repo_diff_setup()`: the configuration does not apply, files are
    /// broken into pairs and renames are not detected.
    pub fn zeroed(r: &'static Repository) -> DiffOptions {
        DiffOptions {
            orderfile: None,
            a_prefix: None,
            b_prefix: None,
            flags: DiffFlags::default(),
            use_color: GitColorbool::Never,
            context: 0,
            interhunkcontext: 0,
            break_opt: 0,
            detect_rename: 0,
            line_termination: 0,
            rename_limit: 0,
            dirstat_permille: 0,
            abbrev: 0,
            ws_error_highlight: 0,
            xdl_opts: 0,
            submodule_format: DiffSubmoduleFormat::default(),
            output_indicators: [0; 3],
            color_moved: ColorMoved::No,
            color_moved_ws_handling: 0,
            ..DiffOptions::new(r)
        }
    }
}
