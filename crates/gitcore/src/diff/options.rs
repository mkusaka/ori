//! Set-up and parsing of options.

use super::*;
use crate::abspath::prefix_filename;
use crate::cstdlib::{strtol, strtoumax};
use crate::diffcore::MAX_SCORE;
use crate::environment::DEFAULT_ABBREV;
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::pathspec::{PATHSPEC_FROMTOP, PATHSPEC_LITERAL, pathspec_magic_names};
use crate::regex::{REG_EXTENDED, REG_NEWLINE};
use crate::repository::the_repository;
use crate::usage::b;
use crate::wrapper::xfopen_write;
use crate::xdiff::*;

const DIFF_STATUS_LETTERS: [u8; 10] = [
    DIFF_STATUS_ADDED,
    DIFF_STATUS_COPIED,
    DIFF_STATUS_DELETED,
    DIFF_STATUS_MODIFIED,
    DIFF_STATUS_RENAMED,
    DIFF_STATUS_TYPE_CHANGED,
    DIFF_STATUS_UNKNOWN,
    DIFF_STATUS_UNMERGED,
    DIFF_STATUS_FILTER_AON,
    DIFF_STATUS_FILTER_BROKEN,
];

/// The bit of a status letter in `filter`; 0 if there is no such letter.
pub fn diff_filter_bit(status: u8) -> u32 {
    DIFF_STATUS_LETTERS.iter().position(|&c| c == status).map_or(0, |i| 1 << i)
}

/// `filter_bit_tst()`
pub(super) fn filter_bit_tst(status: u8, opt: &DiffOptions) -> bool {
    opt.filter & diff_filter_bit(status) != 0
}

/// Whether `--follow` can work with the pathspec.
pub fn diff_check_follow_pathspec(ps: &Pathspec, die_on_error: bool) -> bool {
    let [item] = &ps.items[..] else {
        if die_on_error {
            die!("--follow requires exactly one pathspec");
        }
        return false;
    };
    let forbidden_magic = item.magic & !(PATHSPEC_FROMTOP | PATHSPEC_LITERAL);
    if forbidden_magic != 0 {
        if die_on_error {
            let mut sb = Vec::new();
            pathspec_magic_names(forbidden_magic, &mut sb);
            die!("pathspec magic not supported by --follow: {}", b(&sb));
        }
        return false;
    }
    true
}

pub fn diff_setup_done(options: &mut DiffOptions) {
    let has_multi_bits = |bits: u32| bits.count_ones() > 1;

    if let Some(set_default) = options.set_default.clone() {
        set_default(options);
    }

    let exclusive = DIFF_FORMAT_NAME | DIFF_FORMAT_NAME_STATUS | DIFF_FORMAT_CHECKDIFF | DIFF_FORMAT_NO_OUTPUT;
    if has_multi_bits(options.output_format & exclusive) {
        die!(
            "options '{}', '{}', '{}', and '{}' cannot be used together",
            "--name-only",
            "--name-status",
            "--check",
            "-s"
        );
    }
    if has_multi_bits(options.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK) {
        die!("options '{}', '{}', and '{}' cannot be used together", "-G", "-S", "--find-object");
    }
    if has_multi_bits(options.pickaxe_opts & DIFF_PICKAXE_KINDS_G_REGEX_MASK) {
        die!(
            "options '{}' and '{}' cannot be used together, use '{}' with '{}'",
            "-G",
            "--pickaxe-regex",
            "--pickaxe-regex",
            "-S"
        );
    }
    if has_multi_bits(options.pickaxe_opts & DIFF_PICKAXE_KINDS_ALL_OBJFIND_MASK) {
        die!(
            "options '{}' and '{}' cannot be used together, use '{}' with '{}' and '{}'",
            "--pickaxe-all",
            "--find-object",
            "--pickaxe-all",
            "-G",
            "-S"
        );
    }

    // Most of the time we can say "there are changes"
    // only by checking if there are changed paths, but
    // --ignore-whitespace* options force us to look
    // inside contents.
    options.flags.diff_from_contents = options.xdl_opts & XDF_WHITESPACE_FLAGS != 0 || !options.ignore_regex.is_empty();

    if options.flags.find_copies_harder {
        options.detect_rename = DIFF_DETECT_COPY;
    }

    if !options.flags.relative_name {
        options.prefix = None;
    }
    options.prefix_length = options.prefix.as_ref().map_or(0, Vec::len);

    // --name-only, --name-status, --checkdiff, and -s
    // turn other output format off.
    if options.output_format & exclusive != 0 {
        options.output_format &= !(DIFF_FORMAT_RAW
            | DIFF_FORMAT_NUMSTAT
            | DIFF_FORMAT_DIFFSTAT
            | DIFF_FORMAT_SHORTSTAT
            | DIFF_FORMAT_DIRSTAT
            | DIFF_FORMAT_SUMMARY
            | DIFF_FORMAT_PATCH);
    }

    // These cases always need recursive; we do not drop caller-supplied
    // recursive bits for other formats here.
    let needs_recursive = DIFF_FORMAT_PATCH
        | DIFF_FORMAT_NUMSTAT
        | DIFF_FORMAT_DIFFSTAT
        | DIFF_FORMAT_SHORTSTAT
        | DIFF_FORMAT_DIRSTAT
        | DIFF_FORMAT_SUMMARY
        | DIFF_FORMAT_CHECKDIFF;
    // Also pickaxe would not work very well if you do not say recursive
    if options.output_format & needs_recursive != 0 || options.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK != 0 {
        options.flags.recursive = true;
    }
    // When patches are generated, submodules diffed against the work tree
    // must be checked for dirtiness too so it can be shown in the output
    if options.output_format & DIFF_FORMAT_PATCH != 0 {
        options.flags.dirty_submodules = true;
    }

    if options.detect_rename != 0 && options.rename_limit < 0 {
        options.rename_limit = DIFF_RENAME_LIMIT_DEFAULT.get();
    }
    options.abbrev = options.abbrev.min(the_repository().hash_algo().hexsz() as i32); // full

    // It does not make sense to show the first hit we happened
    // to have found. It does not make sense not to return with
    // exit code in such a case either.
    if options.flags.quick {
        options.output_format = DIFF_FORMAT_NO_OUTPUT;
        options.flags.exit_with_status = true;
        options.detect_rename = 0;
        options.flags.find_copies_harder = false;
    }

    // External diffs could declare non-identical contents equal
    // (think diff --ignore-space-change).
    if options.flags.allow_external && options.flags.exit_with_status {
        options.flags.diff_from_contents = true;
    }

    options.diff_path_counter = 0;

    if options.flags.follow_renames {
        diff_check_follow_pathspec(&options.pathspec, true);
    }
    if options.flags.allow_external && external_diff().is_some() {
        options.color_moved = ColorMoved::No;
    }

    if options.filter_not != 0 {
        if options.filter == 0 {
            options.filter = !diff_filter_bit(DIFF_STATUS_FILTER_AON);
        }
        options.filter &= !options.filter_not;
    }

    if options.pathspec.has_wildcard && options.max_depth_valid {
        die!("max-depth cannot be used with wildcard pathspecs");
    }
}

/// Parses `--<opt>=<value>` or `--<opt> <value>`. Returns the value and the
/// number of arguments, or `None` if this is another option.
pub fn parse_long_opt<'a>(opt: &str, args: &'a [Vec<u8>]) -> Option<(&'a [u8], usize)> {
    match args[0].strip_prefix(b"--")?.strip_prefix(opt.as_bytes())? {
        // stuck form: --option=value
        [b'=', value @ ..] => Some((value, 1)),
        // separate form: --option value
        [] => match args.get(1) {
            Some(value) => Some((value, 2)),
            None => die!("Option '--{}' requires a value", opt),
        },
        _ => None,
    }
}

/// `strtoul()` of the whole value, cut to an `int`.
fn whole_number(value: &[u8]) -> Option<i32> {
    let (n, len) = strtoumax(value);
    (len == value.len()).then_some(n as i32)
}

fn enable_output(options: &mut DiffOptions, format: u32) {
    options.output_format &= !DIFF_FORMAT_NO_OUTPUT;
    options.output_format |= format;
}

fn diff_opt_stat(options: &mut DiffOptions, opt: &Opt<'_>, value: Option<&[u8]>) -> i32 {
    if opt.long() == b"stat" {
        if let Some(value) = value {
            let Some([width, name_width, count]) = parse_stat_widths(value) else {
                return error!("invalid --stat value: {}", b(value));
            };
            options.stat_width = width.unwrap_or(options.stat_width);
            options.stat_name_width = name_width.unwrap_or(options.stat_name_width);
            options.stat_count = count.unwrap_or(options.stat_count);
        }
    } else {
        let Some(n) = whole_number(value.unwrap_or(b"")) else {
            return error!("{} expects a numerical value", b(opt.long()));
        };
        match opt.long() {
            b"stat-width" => options.stat_width = n,
            b"stat-name-width" => options.stat_name_width = n,
            b"stat-graph-width" => options.stat_graph_width = n,
            b"stat-count" => options.stat_count = n,
            name => BUG!("{} should not get here", b(name)),
        }
    }
    enable_output(options, DIFF_FORMAT_DIFFSTAT);
    0
}

fn parse_dirstat_opt(options: &mut DiffOptions, params: &[u8]) {
    if let Some(errmsg) = parse_dirstat_params(&mut options.flags, &mut options.dirstat_permille, params) {
        die!("Failed to parse --dirstat/-X option parameter:\n{}", b(&errmsg));
    }
    enable_output(options, DIFF_FORMAT_DIRSTAT);
}

fn diff_opt_dirstat(options: &mut DiffOptions, opt: &Opt<'_>, arg: Option<&[u8]>) -> i32 {
    let mut arg = arg.unwrap_or(b"");
    match opt.long() {
        b"cumulative" => arg = b"cumulative",
        b"dirstat-by-file" => parse_dirstat_opt(options, b"files"),
        _ => {}
    }
    parse_dirstat_opt(options, arg);
    0
}

fn diff_opt_diff_filter(options: &mut DiffOptions, arg: &[u8]) -> i32 {
    for &optch in arg {
        let negate = optch.is_ascii_lowercase();
        let bit = diff_filter_bit(if negate { optch.to_ascii_uppercase() } else { optch });
        if bit == 0 {
            return error!("unknown change class '{}' in --diff-filter={}", b(&[optch]), b(arg));
        }
        if negate {
            options.filter_not |= bit;
        } else {
            options.filter |= bit;
        }
    }
    0
}

fn diff_opt_find_object(options: &mut DiffOptions, arg: &[u8]) -> i32 {
    if !crate::setup::have_repository() {
        return error!("--find-object requires a git repository");
    }
    let Some(oid) = repo_get_oid(the_repository(), arg) else {
        return error!("unable to resolve '{}'", b(arg));
    };
    options.pickaxe_opts |= DIFF_PICKAXE_KIND_OBJFIND;
    options.flags.recursive = true;
    options.flags.tree_in_recursive = true;
    Rc::make_mut(options.objfind.get_or_insert_default()).insert(oid);
    0
}

fn diff_opt_break_rewrites(options: &mut DiffOptions, opt: &Opt<'_>, arg: Option<&[u8]>) -> i32 {
    let (opt1, rest) = parse_rename_score(arg.unwrap_or(b""));
    let (opt2, rest) = match rest {
        [] => (0, rest),
        [b'/', rest @ ..] => parse_rename_score(rest),
        _ => (0, rest),
    };
    if !rest.is_empty() {
        return error!("{} expects <n>/<m> form", b(opt.long()));
    }
    options.break_opt = opt1 | opt2 << 16;
    0
}

fn diff_opt_output_indicator(options: &mut DiffOptions, which: usize, opt: &Opt<'_>, arg: &[u8]) -> i32 {
    options.output_indicators[which] = match arg {
        [] => 0,
        [c] => *c,
        _ => return error!("{} expects a character, got '{}'", b(opt.long()), b(arg)),
    };
    0
}

fn diff_opt_color_moved(options: &mut DiffOptions, arg: Option<&[u8]>, unset: bool) -> i32 {
    if unset {
        options.color_moved = ColorMoved::No;
    } else if let Some(arg) = arg {
        match parse_color_moved(Some(arg)) {
            Some(cm) => options.color_moved = cm,
            None => return error!("bad --color-moved argument: {}", b(arg)),
        }
    } else {
        let default = diff_color_moved_default();
        if default != ColorMoved::No {
            options.color_moved = default;
        }
        if options.color_moved == ColorMoved::No {
            options.color_moved = COLOR_MOVED_DEFAULT;
        }
    }
    0
}

fn diff_opt_color_moved_ws(options: &mut DiffOptions, arg: Option<&[u8]>, unset: bool) -> i32 {
    let mut cm = 0;
    if !unset {
        let arg = arg.unwrap_or(b"");
        cm = parse_color_moved_ws(arg);
        if cm & COLOR_MOVED_WS_ERROR != 0 {
            return error!("invalid mode '{}' in --color-moved-ws", b(arg));
        }
    }
    options.color_moved_ws_handling = cm;
    0
}

/// `--minimal` and `--histogram`
fn diff_opt_diff_algorithm_no_arg(options: &mut DiffOptions, opt: &Opt<'_>, _: Option<&[u8]>) -> i32 {
    if !set_diff_algorithm(options, opt.long()) {
        BUG!("available diff algorithms include \"myers\", \"minimal\", \"patience\" and \"histogram\"");
    }
    options.ignore_driver_algorithm = true;
    0
}

fn parse_similarity(options: &mut DiffOptions, opt: &Opt<'_>, arg: Option<&[u8]>) -> bool {
    let (score, rest) = parse_rename_score(arg.unwrap_or(b""));
    options.rename_score = score;
    if !rest.is_empty() {
        error!("invalid argument to {}", b(opt.long()));
        return false;
    }
    true
}

fn diff_opt_find_copies(options: &mut DiffOptions, opt: &Opt<'_>, arg: Option<&[u8]>) -> i32 {
    if !parse_similarity(options, opt, arg) {
        return -1;
    }
    if options.detect_rename == DIFF_DETECT_COPY {
        options.flags.find_copies_harder = true;
    } else {
        options.detect_rename = DIFF_DETECT_COPY;
    }
    0
}

fn diff_opt_find_renames(options: &mut DiffOptions, opt: &Opt<'_>, arg: Option<&[u8]>) -> i32 {
    if !parse_similarity(options, opt, arg) {
        return -1;
    }
    options.detect_rename = DIFF_DETECT_RENAME;
    0
}

fn diff_opt_follow(options: &mut DiffOptions, arg: Option<&[u8]>, unset: bool) -> i32 {
    let flags = &mut options.flags;
    if unset {
        flags.follow_renames = false;
        flags.follow_merges = false;
        flags.default_follow_renames = false;
        flags.default_follow_merges = false;
        return 0;
    }
    flags.follow_merges = match arg {
        None => false,
        Some(b"merges") => true,
        Some(arg) => return error!("invalid argument to --follow: '{}'", b(arg)),
    };
    flags.follow_renames = true;
    0
}

fn diff_opt_output(options: &mut DiffOptions, prefix: Option<&[u8]>, arg: &[u8]) {
    let path = prefix_filename(prefix, arg);
    options.file = DiffFile::Stream(Rc::new(RefCell::new(xfopen_write(&path, false))));
    options.close_file = true;
    if options.use_color != GitColorbool::Always {
        options.use_color = GitColorbool::Never;
    }
}

fn diff_opt_ignore_regex(options: &mut DiffOptions, arg: &[u8]) -> i32 {
    match Regex::new(arg, REG_EXTENDED | REG_NEWLINE) {
        Ok(regex) => options.ignore_regex.push(Rc::new(regex)),
        Err(_) => return error!("invalid regex given to -I: '{}'", b(arg)),
    }
    0
}

/// `-S` and `-G`
fn diff_opt_pickaxe(options: &mut DiffOptions, kind: u32, arg: Option<&[u8]>) -> i32 {
    options.pickaxe = arg.map(<[u8]>::to_vec);
    options.pickaxe_opts |= kind;
    if arg.is_some_and(<[u8]>::is_empty) {
        return if kind == DIFF_PICKAXE_KIND_G {
            error!("-G requires a non-empty argument")
        } else {
            error!("-S requires a non-empty argument")
        };
    }
    0
}

fn diff_opt_unified(options: &mut DiffOptions, arg: Option<&[u8]>) -> i32 {
    if let Some(arg) = arg {
        let (val, len) = strtol(arg);
        if len != arg.len() {
            return error!("{} expects a numerical value", "--unified");
        }
        if val < 0 {
            return error!("{} expects a non-negative integer", "--unified");
        }
        options.context = val as u32;
    }
    enable_output(options, DIFF_FORMAT_PATCH);
    0
}

fn diff_opt_word_diff(options: &mut DiffOptions, arg: Option<&[u8]>) -> i32 {
    options.word_diff = match arg {
        None if options.word_diff == DiffWordsType::None => DiffWordsType::Plain,
        None => options.word_diff,
        Some(b"plain") => DiffWordsType::Plain,
        Some(b"color") => {
            options.use_color = GitColorbool::Always;
            DiffWordsType::Color
        }
        Some(b"porcelain") => DiffWordsType::Porcelain,
        Some(b"none") => DiffWordsType::None,
        Some(arg) => return error!("bad --word-diff argument: {}", b(arg)),
    };
    0
}

fn diff_opt_max_depth(options: &mut DiffOptions, arg: &[u8]) -> i32 {
    let Some(max_depth) = crate::parse::git_parse_int(arg) else {
        return error!("invalid value for '{}': '{}'", "--max-depth", b(arg));
    };
    options.max_depth = max_depth;
    options.flags.recursive = true;
    options.max_depth_valid = max_depth >= 0;
    0
}

/// `graph_setup_line_prefix()`: set up an output prefix callback if necessary.
pub fn graph_setup_line_prefix(options: &mut DiffOptions) {
    options.output_prefix.get_or_insert_with(|| Rc::new(|opt| opt.line_prefix.clone().unwrap_or_default()));
}

/// The options shared by the commands that show differences.
pub fn add_diff_options(o: &RefCell<DiffOptions>) -> Vec<Opt<'_>> {
    macro_rules! field {
        ($($field:tt)+) => { Field { owner: o, get: |o: &mut DiffOptions| &mut o.$($field)+ } };
    }
    type Handler = fn(&mut DiffOptions, &Opt<'_>, Option<&[u8]>) -> i32;

    // An option that cannot be negated and always has an argument.
    let with_arg = |s, l: &'static str, a: &'static str, h: &'static str, f: Handler| {
        opt_callback(s, l, a, h, move |opt, arg, unset| {
            bug_on_opt_neg(unset);
            f(&mut o.borrow_mut(), opt, Some(arg.unwrap_or(b"")))
        })
        .flags(PARSE_OPT_NONEG)
    };
    // The same with an optional argument.
    let optarg = |s, l: &'static str, a: &'static str, h: &'static str, f: Handler| {
        opt_callback(s, l, a, h, move |opt, arg, unset| {
            bug_on_opt_neg(unset);
            f(&mut o.borrow_mut(), opt, arg)
        })
        .flags(PARSE_OPT_NONEG | PARSE_OPT_OPTARG)
    };
    // The same without an argument.
    let noarg = |l: &'static str, h: &'static str, f: Handler| {
        opt_callback(0, l, "", h, move |opt, arg, unset| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            f(&mut o.borrow_mut(), opt, arg)
        })
        .flags(PARSE_OPT_NONEG | PARSE_OPT_NOARG)
    };
    // An option that can be negated.
    let negatable =
        |s, l: &'static str, a: &'static str, h: &'static str, f: fn(&mut DiffOptions, Option<&[u8]>, bool) -> i32| {
            opt_callback(s, l, a, h, move |_, arg, unset| f(&mut o.borrow_mut(), arg, unset))
        };
    let format = |s, l: &'static str, h: &'static str, bits| {
        opt_bitop(s, l, field!(output_format), h, bits, DIFF_FORMAT_NO_OUTPUT)
    };
    let format_only =
        |l: &'static str, h: &'static str, bits| opt_bit(0, l, field!(output_format), h, bits).flags(PARSE_OPT_NONEG);
    let xdl = |s, l: &'static str, h: &'static str, bits| opt_bit(s, l, field!(xdl_opts), h, bits);

    vec![
        opt_group("Diff output format options"),
        format(b'p', "patch", "generate patch", DIFF_FORMAT_PATCH),
        opt_set_int(b's', "no-patch", field!(output_format), "suppress diff output", DIFF_FORMAT_NO_OUTPUT),
        format(b'u', "", "generate patch", DIFF_FORMAT_PATCH),
        optarg(b'U', "unified", "<n>", "generate diffs with <n> lines context", |o, _, arg| diff_opt_unified(o, arg)),
        opt_bool(b'W', "function-context", field!(flags.funccontext), "generate diffs with <n> lines context"),
        format(0, "raw", "generate the diff in raw format", DIFF_FORMAT_RAW),
        format(0, "patch-with-raw", "synonym for '-p --raw'", DIFF_FORMAT_PATCH | DIFF_FORMAT_RAW),
        format(0, "patch-with-stat", "synonym for '-p --stat'", DIFF_FORMAT_PATCH | DIFF_FORMAT_DIFFSTAT),
        format(0, "numstat", "machine friendly --stat", DIFF_FORMAT_NUMSTAT),
        format(0, "shortstat", "output only the last line of --stat", DIFF_FORMAT_SHORTSTAT),
        optarg(
            b'X',
            "dirstat",
            "<param1>,<param2>...",
            "output the distribution of relative amount of changes for each sub-directory",
            diff_opt_dirstat,
        ),
        noarg("cumulative", "synonym for --dirstat=cumulative", diff_opt_dirstat),
        optarg(
            0,
            "dirstat-by-file",
            "<param1>,<param2>...",
            "synonym for --dirstat=files,<param1>,<param2>...",
            diff_opt_dirstat,
        ),
        format_only("check", "warn if changes introduce conflict markers or whitespace errors", DIFF_FORMAT_CHECKDIFF),
        format(0, "summary", "condensed summary such as creations, renames and mode changes", DIFF_FORMAT_SUMMARY),
        format_only("name-only", "show only names of changed files", DIFF_FORMAT_NAME),
        format_only("name-status", "show only names and status of changed files", DIFF_FORMAT_NAME_STATUS),
        optarg(0, "stat", "<width>[,<name-width>[,<count>]]", "generate diffstat", diff_opt_stat),
        with_arg(0, "stat-width", "<width>", "generate diffstat with a given width", diff_opt_stat),
        with_arg(0, "stat-name-width", "<width>", "generate diffstat with a given name width", diff_opt_stat),
        with_arg(0, "stat-graph-width", "<width>", "generate diffstat with a given graph width", diff_opt_stat),
        with_arg(0, "stat-count", "<count>", "generate diffstat with limited lines", diff_opt_stat),
        negatable(0, "compact-summary", "", "generate compact summary in diffstat", |o, _, unset| {
            o.flags.stat_with_summary = !unset;
            if !unset {
                enable_output(o, DIFF_FORMAT_DIFFSTAT);
            }
            0
        })
        .flags(PARSE_OPT_NOARG),
        noarg("binary", "output a binary diff that can be applied", |o, _, _| {
            enable_output(o, DIFF_FORMAT_PATCH);
            o.flags.binary = true;
            0
        }),
        opt_bool(
            0,
            "full-index",
            field!(flags.full_index),
            "show full pre- and post-image object names on the \"index\" lines",
        ),
        opt_color_flag(0, "color", field!(use_color), "show colored diff", |arg| {
            Some(crate::color::git_config_colorbool(None, Some(arg), |_, _| false))
                .filter(|&color| color != GitColorbool::Unknown)
        }),
        with_arg(
            0,
            "ws-error-highlight",
            "<kind>",
            "highlight whitespace errors in the 'context', 'old' or 'new' lines in the diff",
            |o, _, arg| {
                let arg = arg.unwrap_or(b"");
                match parse_ws_error_highlight(arg) {
                    Ok(val) => o.ws_error_highlight = val,
                    Err(len) => return error!("unknown value after ws-error-highlight={}", b(&arg[..len])),
                }
                0
            },
        ),
        opt_set_int(
            b'z',
            "",
            field!(line_termination),
            "do not munge pathnames and use NULs as output field terminators in --raw or --numstat",
            0,
        ),
        opt_abbrev(field!(abbrev), || DEFAULT_ABBREV.get()),
        opt_string(0, "src-prefix", field!(a_prefix), "<prefix>", "show the given source prefix instead of \"a/\"")
            .flags(PARSE_OPT_NONEG),
        opt_string(
            0,
            "dst-prefix",
            field!(b_prefix),
            "<prefix>",
            "show the given destination prefix instead of \"b/\"",
        )
        .flags(PARSE_OPT_NONEG),
        with_arg(0, "line-prefix", "<prefix>", "prepend an additional prefix to every line of output", |o, _, arg| {
            o.line_prefix = arg.map(<[u8]>::to_vec);
            graph_setup_line_prefix(o);
            0
        }),
        noarg("no-prefix", "do not show any source or destination prefix", |o, _, _| {
            diff_set_noprefix(o);
            0
        }),
        noarg("default-prefix", "use default prefixes a/ and b/", |o, _, _| {
            diff_forget_configured_prefixes();
            diff_set_default_prefix(o);
            0
        }),
        opt_unsigned(
            0,
            "inter-hunk-context",
            field!(interhunkcontext),
            "show context between diff hunks up to the specified number of lines",
        ),
        with_arg(
            0,
            "output-indicator-new",
            "<char>",
            "specify the character to indicate a new line instead of '+'",
            |o, opt, arg| diff_opt_output_indicator(o, OUTPUT_INDICATOR_NEW, opt, arg.unwrap_or(b"")),
        ),
        with_arg(
            0,
            "output-indicator-old",
            "<char>",
            "specify the character to indicate an old line instead of '-'",
            |o, opt, arg| diff_opt_output_indicator(o, OUTPUT_INDICATOR_OLD, opt, arg.unwrap_or(b"")),
        ),
        with_arg(
            0,
            "output-indicator-context",
            "<char>",
            "specify the character to indicate a context instead of ' '",
            |o, opt, arg| diff_opt_output_indicator(o, OUTPUT_INDICATOR_CONTEXT, opt, arg.unwrap_or(b"")),
        ),
        opt_group("Diff rename options"),
        optarg(
            b'B',
            "break-rewrites",
            "<n>[/<m>]",
            "break complete rewrite changes into pairs of delete and create",
            diff_opt_break_rewrites,
        ),
        optarg(b'M', "find-renames", "<n>", "detect renames", diff_opt_find_renames),
        opt_set_int(b'D', "irreversible-delete", field!(irreversible_delete), "omit the preimage for deletes", true)
            .flags(PARSE_OPT_NONEG),
        optarg(b'C', "find-copies", "<n>", "detect copies", diff_opt_find_copies),
        opt_bool(
            0,
            "find-copies-harder",
            field!(flags.find_copies_harder),
            "use unmodified files as source to find copies",
        ),
        opt_set_int(0, "no-renames", field!(detect_rename), "disable rename detection", 0).flags(PARSE_OPT_NONEG),
        opt_bool(0, "rename-empty", field!(flags.rename_empty), "use empty blobs as rename source"),
        negatable(0, "follow", "merges", "continue listing the history of a file beyond renames", diff_opt_follow)
            .flags(PARSE_OPT_OPTARG),
        opt_integer(
            b'l',
            "",
            field!(rename_limit),
            "limit to cheap rename/copy detection if the number of rename/copy targets exceeds this value",
        ),
        opt_group("Diff algorithm options"),
        noarg("minimal", "produce the smallest possible diff", diff_opt_diff_algorithm_no_arg),
        xdl(b'w', "ignore-all-space", "ignore whitespace when comparing lines", XDF_IGNORE_WHITESPACE)
            .flags(PARSE_OPT_NONEG),
        xdl(b'b', "ignore-space-change", "ignore changes in amount of whitespace", XDF_IGNORE_WHITESPACE_CHANGE)
            .flags(PARSE_OPT_NONEG),
        xdl(0, "ignore-space-at-eol", "ignore changes in whitespace at EOL", XDF_IGNORE_WHITESPACE_AT_EOL)
            .flags(PARSE_OPT_NONEG),
        xdl(0, "ignore-cr-at-eol", "ignore carrier-return at the end of line", XDF_IGNORE_CR_AT_EOL)
            .flags(PARSE_OPT_NONEG),
        xdl(0, "ignore-blank-lines", "ignore changes whose lines are all blank", XDF_IGNORE_BLANK_LINES)
            .flags(PARSE_OPT_NONEG),
        negatable(
            b'I',
            "ignore-matching-lines",
            "<regex>",
            "ignore changes whose all lines match <regex>",
            |o, arg, unset| {
                bug_on_opt_neg(unset);
                diff_opt_ignore_regex(o, arg.unwrap_or(b""))
            },
        ),
        xdl(0, "indent-heuristic", "heuristic to shift diff hunk boundaries for easy reading", XDF_INDENT_HEURISTIC),
        noarg("patience", "generate diff using the \"patience diff\" algorithm", |o, opt, arg| {
            // Both --patience and --anchored use PATIENCE_DIFF
            // internally, so remove any anchors previously
            // specified.
            o.anchors.clear();
            diff_opt_diff_algorithm_no_arg(o, opt, arg)
        }),
        noarg("histogram", "generate diff using the \"histogram diff\" algorithm", diff_opt_diff_algorithm_no_arg),
        with_arg(0, "diff-algorithm", "<algorithm>", "choose a diff algorithm", |o, _, arg| {
            if !set_diff_algorithm(o, arg.unwrap_or(b"")) {
                return error!("option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"");
            }
            o.ignore_driver_algorithm = true;
            0
        }),
        with_arg(0, "anchored", "<text>", "generate diff using the \"anchored diff\" algorithm", |o, _, arg| {
            o.xdl_opts = o.xdl_opts & !XDF_DIFF_ALGORITHM_MASK | XDF_PATIENCE_DIFF;
            o.anchors.push(arg.unwrap_or(b"").to_vec());
            0
        }),
        optarg(0, "word-diff", "<mode>", "show word diff, using <mode> to delimit changed words", |o, _, arg| {
            diff_opt_word_diff(o, arg)
        }),
        with_arg(0, "word-diff-regex", "<regex>", "use <regex> to decide what a word is", |o, _, arg| {
            if o.word_diff == DiffWordsType::None {
                o.word_diff = DiffWordsType::Plain;
            }
            o.word_regex = arg.map(<[u8]>::to_vec);
            0
        }),
        optarg(
            0,
            "color-words",
            "<regex>",
            "equivalent to --word-diff=color --word-diff-regex=<regex>",
            |o, _, arg| {
                o.use_color = GitColorbool::Always;
                o.word_diff = DiffWordsType::Color;
                o.word_regex = arg.map(<[u8]>::to_vec);
                0
            },
        ),
        negatable(0, "color-moved", "<mode>", "moved lines of code are colored differently", diff_opt_color_moved)
            .flags(PARSE_OPT_OPTARG),
        negatable(
            0,
            "color-moved-ws",
            "<mode>",
            "how white spaces are ignored in --color-moved",
            diff_opt_color_moved_ws,
        ),
        opt_group("Other diff options"),
        negatable(
            0,
            "relative",
            "<prefix>",
            "when run from subdir, exclude changes outside and show relative paths",
            |o, arg, unset| {
                o.flags.relative_name = !unset;
                if let Some(arg) = arg {
                    o.prefix = Some(arg.to_vec());
                }
                0
            },
        )
        .flags(PARSE_OPT_OPTARG),
        opt_bool(b'a', "text", field!(flags.text), "treat all files as text"),
        opt_bool(b'R', "", field!(flags.reverse_diff), "swap two inputs, reverse the diff"),
        opt_bool(0, "exit-code", field!(flags.exit_with_status), "exit with 1 if there were differences, 0 otherwise"),
        opt_bool(0, "quiet", field!(flags.quick), "disable all output of the program"),
        opt_bool(0, "ext-diff", field!(flags.allow_external), "allow an external diff helper to be executed"),
        negatable(
            0,
            "textconv",
            "",
            "run external text conversion filters when comparing binary files",
            |o, _, unset| {
                o.flags.allow_textconv = !unset;
                if !unset {
                    o.flags.textconv_set_via_cmdline = true;
                }
                0
            },
        )
        .flags(PARSE_OPT_NOARG),
        optarg(0, "ignore-submodules", "<when>", "ignore changes to submodules in the diff generation", |o, _, arg| {
            o.flags.override_submodule_config = true;
            handle_ignore_submodules_arg(&mut o.flags, arg.unwrap_or(b"all"));
            0
        }),
        optarg(0, "submodule", "<format>", "specify how differences in submodules are shown", |o, _, arg| {
            let arg = arg.unwrap_or(b"log");
            match parse_submodule_params(arg) {
                Some(format) => o.submodule_format = format,
                None => return error!("failed to parse --submodule option parameter: '{}'", b(arg)),
            }
            0
        }),
        opt_set_int(
            0,
            "ita-invisible-in-index",
            field!(ita_invisible_in_index),
            "hide 'git add -N' entries from the index",
            true,
        )
        .flags(PARSE_OPT_NONEG),
        opt_set_int(
            0,
            "ita-visible-in-index",
            field!(ita_invisible_in_index),
            "treat 'git add -N' entries as real in the index",
            false,
        )
        .flags(PARSE_OPT_NONEG),
        negatable(
            b'S',
            "",
            "<string>",
            "look for differences that change the number of occurrences of the specified string",
            |o, arg, _| diff_opt_pickaxe(o, DIFF_PICKAXE_KIND_S, arg),
        ),
        negatable(
            b'G',
            "",
            "<regex>",
            "look for differences that change the number of occurrences of the specified regex",
            |o, arg, _| diff_opt_pickaxe(o, DIFF_PICKAXE_KIND_G, arg),
        ),
        opt_bit(
            0,
            "pickaxe-all",
            field!(pickaxe_opts),
            "show all changes in the changeset with -S or -G",
            DIFF_PICKAXE_ALL,
        )
        .flags(PARSE_OPT_NONEG),
        opt_bit(
            0,
            "pickaxe-regex",
            field!(pickaxe_opts),
            "treat <string> in -S as extended POSIX regular expression",
            DIFF_PICKAXE_REGEX,
        )
        .flags(PARSE_OPT_NONEG),
        opt_filename(b'O', "", field!(orderfile), "control the order in which files appear in the output"),
        with_arg(0, "rotate-to", "<path>", "show the change in the specified path first", |o, _, arg| {
            o.skip_instead_of_rotate = false;
            o.rotate_to = arg.map(<[u8]>::to_vec);
            0
        }),
        with_arg(0, "skip-to", "<path>", "skip the output to the specified path", |o, _, arg| {
            o.skip_instead_of_rotate = true;
            o.rotate_to = arg.map(<[u8]>::to_vec);
            0
        }),
        with_arg(
            0,
            "find-object",
            "<object-id>",
            "look for differences that change the number of occurrences of the specified object",
            |o, _, arg| diff_opt_find_object(o, arg.unwrap_or(b"")),
        ),
        with_arg(0, "diff-filter", "[(A|C|D|M|R|T|U|X|B)...[*]]", "select files by diff type", |o, _, arg| {
            diff_opt_diff_filter(o, arg.unwrap_or(b""))
        }),
        with_arg(0, "max-depth", "<depth>", "maximum tree depth to recurse", |o, _, arg| {
            diff_opt_max_depth(o, arg.unwrap_or(b""))
        }),
        opt_callback_ll(0, "output", "<file>", "output to a specific file", move |ctx, _, arg, unset| {
            bug_on_opt_neg(unset);
            diff_opt_output(&mut o.borrow_mut(), ctx.prefix.as_deref(), arg.unwrap_or(b""));
            ParseOptResult::Done
        })
        .flags(PARSE_OPT_NONEG),
    ]
}

/// Parses an option at `args[at]`. Returns the number of arguments consumed, 0
/// if it is not an option for differences.
pub fn diff_opt_parse(options: &mut DiffOptions, args: &mut Vec<Vec<u8>>, at: usize, prefix: Option<&[u8]>) -> usize {
    let repo = options.repo;
    let cell = RefCell::new(std::mem::replace(options, DiffOptions::new(repo)));
    let consumed = parse_options_one_shot(
        args,
        at,
        Some(prefix.unwrap_or(b"")),
        &add_diff_options(&cell),
        &[] as &[&str],
        PARSE_OPT_KEEP_DASHDASH
            | PARSE_OPT_KEEP_UNKNOWN_OPT
            | PARSE_OPT_NO_INTERNAL_HELP
            | PARSE_OPT_STOP_AT_NON_OPTION,
    );
    *options = cell.into_inner();
    consumed
}

/// Parses a similarity like `50%`, `0.5` or `5`, which are all the same. Returns
/// what is left of the argument as well.
pub fn parse_rename_score(cp: &[u8]) -> (i32, &[u8]) {
    let (mut num, mut scale, mut dot) = (0u64, 1u64, false);
    let mut used = 0;
    for &ch in cp {
        match ch {
            b'.' if !dot => {
                scale = 1;
                dot = true;
            }
            b'%' => {
                scale = if dot { scale * 100 } else { 100 };
                used += 1; // % is always at the end
                break;
            }
            b'0'..=b'9' => {
                if scale < 100_000 {
                    scale *= 10;
                    num = num * 10 + u64::from(ch - b'0');
                }
            }
            _ => break,
        }
        used += 1;
    }

    // user says num divided by scale and we say internally that
    // is MAX_SCORE * num / scale.
    let score = if num >= scale { MAX_SCORE } else { MAX_SCORE * num as f64 / scale as f64 };
    (score as i32, &cp[used..])
}
