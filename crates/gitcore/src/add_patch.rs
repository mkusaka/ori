//! Ported from add-patch.c.

use crate::color::{
    GIT_COLOR_BOLD, GIT_COLOR_BOLD_BLUE, GIT_COLOR_BOLD_RED, GIT_COLOR_RESET, GitColorbool, color_fprintf,
    color_fprintf_ln, color_parse, git_config_colorbool,
};
use crate::commit::lookup_commit_reference_by_name;
use crate::config::git_config_bool;
use crate::cstdlib::strtoumax;
use crate::diff::{ColorDiff, diff_get_color, want_color};
use crate::editor::strbuf_edit_interactively;
use crate::environment::comment_line_str;
use crate::gettext::{Translated, gettext};
use crate::object_name::repo_get_oid;
use crate::pager::{setup_pager, wait_for_pager};
use crate::pathspec::Pathspec;
use crate::prompt::git_read_line_interactively;
use crate::read_cache::{IndexState, REFRESH_QUIET};
use crate::regex::{REG_EXTENDED, REG_NEWLINE, Regex};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, capture_command, pipe_command};
use crate::sigchain;
use crate::stdio::{flush_stdout, stdin, stdout};
use crate::strbuf::{commented_addf, complete_line, getline, trim, trim_trailing_newline};
use crate::terminal::read_key_without_echo;
use crate::usage::{B, b};
use crate::wrapper::{getenv, setenv, unsetenv};
use std::fmt;
use std::rc::Rc;

#[derive(Clone, Copy)]
pub struct InteractiveOptions {
    /// -1 if not given.
    pub context: i32,
    pub interhunkcontext: i32,
    pub auto_advance: bool,
}

impl Default for InteractiveOptions {
    /// `INTERACTIVE_OPTIONS_INIT`
    fn default() -> InteractiveOptions {
        InteractiveOptions { context: -1, interhunkcontext: -1, auto_advance: true }
    }
}

pub struct InteractiveConfig {
    pub use_color_interactive: GitColorbool,
    pub use_color_diff: GitColorbool,
    pub header_color: Vec<u8>,
    pub help_color: Vec<u8>,
    pub prompt_color: Vec<u8>,
    pub error_color: Vec<u8>,
    pub reset_color_interactive: &'static [u8],

    pub fraginfo_color: Vec<u8>,
    pub context_color: Vec<u8>,
    pub file_old_color: Vec<u8>,
    pub file_new_color: Vec<u8>,
    pub reset_color_diff: &'static [u8],

    pub use_single_key: bool,
    pub interactive_diff_filter: Option<Vec<u8>>,
    pub interactive_diff_algorithm: Option<Vec<u8>>,
    pub context: i32,
    pub interhunkcontext: i32,
    pub auto_advance: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AddPMode {
    Add,
    Stash,
    Reset,
    Checkout,
    Worktree,
}

/// Disallow "editing" hunks.
pub const ADD_P_DISALLOW_EDIT: u32 = 1 << 0;

/// The texts of a `struct patch_mode`.
struct PatchTexts {
    /// With the previous decision and the available commands.
    prompt: fn(PromptMode, &str, B<'_>) -> Translated,
    edit_hunk_hint: fn() -> Translated,
    help_patch_text: fn() -> Translated,
}

#[derive(Clone, Copy)]
enum PromptMode {
    ModeChange,
    Deletion,
    Addition,
    Hunk,
}

macro_rules! texts {
    ($mode_change:literal, $deletion:literal, $addition:literal, $hunk:literal, $hint:literal, $help:literal) => {
        PatchTexts {
            prompt: |mode, decision, commands| match mode {
                PromptMode::ModeChange => tr!($mode_change, decision, commands),
                PromptMode::Deletion => tr!($deletion, decision, commands),
                PromptMode::Addition => tr!($addition, decision, commands),
                PromptMode::Hunk => tr!($hunk, decision, commands),
            },
            edit_hunk_hint: || tr!($hint),
            help_patch_text: || tr!($help),
        }
    };
}

static STAGE: PatchTexts = texts!(
    "Stage mode change{} [y,n,q,a,d{},?]? ",
    "Stage deletion{} [y,n,q,a,d{},?]? ",
    "Stage addition{} [y,n,q,a,d{},?]? ",
    "Stage this hunk{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for staging.",
    "y - stage this hunk\n\
         n - do not stage this hunk\n\
         q - quit; do not stage this hunk or any of the remaining ones\n\
         a - stage this hunk and all later hunks in the file\n\
         d - do not stage this hunk or any of the later hunks in the file\n"
);

static STASH: PatchTexts = texts!(
    "Stash mode change{} [y,n,q,a,d{},?]? ",
    "Stash deletion{} [y,n,q,a,d{},?]? ",
    "Stash addition{} [y,n,q,a,d{},?]? ",
    "Stash this hunk{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for stashing.",
    "y - stash this hunk\n\
         n - do not stash this hunk\n\
         q - quit; do not stash this hunk or any of the remaining ones\n\
         a - stash this hunk and all later hunks in the file\n\
         d - do not stash this hunk or any of the later hunks in the file\n"
);

static UNSTAGE: PatchTexts = texts!(
    "Unstage mode change{} [y,n,q,a,d{},?]? ",
    "Unstage deletion{} [y,n,q,a,d{},?]? ",
    "Unstage addition{} [y,n,q,a,d{},?]? ",
    "Unstage this hunk{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for unstaging.",
    "y - unstage this hunk\n\
         n - do not unstage this hunk\n\
         q - quit; do not unstage this hunk or any of the remaining ones\n\
         a - unstage this hunk and all later hunks in the file\n\
         d - do not unstage this hunk or any of the later hunks in the file\n"
);

static APPLY_TO_INDEX: PatchTexts = texts!(
    "Apply mode change to index{} [y,n,q,a,d{},?]? ",
    "Apply deletion to index{} [y,n,q,a,d{},?]? ",
    "Apply addition to index{} [y,n,q,a,d{},?]? ",
    "Apply this hunk to index{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for applying.",
    "y - apply this hunk to index\n\
         n - do not apply this hunk to index\n\
         q - quit; do not apply this hunk or any of the remaining ones\n\
         a - apply this hunk and all later hunks in the file\n\
         d - do not apply this hunk or any of the later hunks in the file\n"
);

static DISCARD_FROM_WORKTREE: PatchTexts = texts!(
    "Discard mode change from worktree{} [y,n,q,a,d{},?]? ",
    "Discard deletion from worktree{} [y,n,q,a,d{},?]? ",
    "Discard addition from worktree{} [y,n,q,a,d{},?]? ",
    "Discard this hunk from worktree{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for discarding.",
    "y - discard this hunk from worktree\n\
         n - do not discard this hunk from worktree\n\
         q - quit; do not discard this hunk or any of the remaining ones\n\
         a - discard this hunk and all later hunks in the file\n\
         d - do not discard this hunk or any of the later hunks in the file\n"
);

static DISCARD_FROM_BOTH: PatchTexts = texts!(
    "Discard mode change from index and worktree{} [y,n,q,a,d{},?]? ",
    "Discard deletion from index and worktree{} [y,n,q,a,d{},?]? ",
    "Discard addition from index and worktree{} [y,n,q,a,d{},?]? ",
    "Discard this hunk from index and worktree{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for discarding.",
    "y - discard this hunk from index and worktree\n\
         n - do not discard this hunk from index and worktree\n\
         q - quit; do not discard this hunk or any of the remaining ones\n\
         a - discard this hunk and all later hunks in the file\n\
         d - do not discard this hunk or any of the later hunks in the file\n"
);

static APPLY_TO_BOTH: PatchTexts = texts!(
    "Apply mode change to index and worktree{} [y,n,q,a,d{},?]? ",
    "Apply deletion to index and worktree{} [y,n,q,a,d{},?]? ",
    "Apply addition to index and worktree{} [y,n,q,a,d{},?]? ",
    "Apply this hunk to index and worktree{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for applying.",
    "y - apply this hunk to index and worktree\n\
         n - do not apply this hunk to index and worktree\n\
         q - quit; do not apply this hunk or any of the remaining ones\n\
         a - apply this hunk and all later hunks in the file\n\
         d - do not apply this hunk or any of the later hunks in the file\n"
);

static APPLY_TO_WORKTREE: PatchTexts = texts!(
    "Apply mode change to worktree{} [y,n,q,a,d{},?]? ",
    "Apply deletion to worktree{} [y,n,q,a,d{},?]? ",
    "Apply addition to worktree{} [y,n,q,a,d{},?]? ",
    "Apply this hunk to worktree{} [y,n,q,a,d{},?]? ",
    "If the patch applies cleanly, the edited hunk will immediately be marked for applying.",
    "y - apply this hunk to worktree\n\
         n - do not apply this hunk to worktree\n\
         q - quit; do not apply this hunk or any of the remaining ones\n\
         a - apply this hunk and all later hunks in the file\n\
         d - do not apply this hunk or any of the later hunks in the file\n"
);

/// The prompts of `run_add_p_index()` have no place for the previous decision,
/// which gets printed in place of the available commands.
static STAGE_INDEX: PatchTexts = PatchTexts {
    prompt: |mode, decision, _| match mode {
        PromptMode::ModeChange => tr!("Stage mode change [y,n,q,a,d{},?]? ", decision),
        PromptMode::Deletion => tr!("Stage deletion [y,n,q,a,d{},?]? ", decision),
        PromptMode::Addition => tr!("Stage addition [y,n,q,a,d{},?]? ", decision),
        PromptMode::Hunk => tr!("Stage this hunk [y,n,q,a,d{},?]? ", decision),
    },
    ..STAGE
};

struct PatchMode {
    diff_cmd: Vec<Vec<u8>>,
    apply_args: &'static [&'static str],
    apply_check_args: &'static [&'static str],
    is_reverse: bool,
    index_only: bool,
    apply_for_checkout: bool,
    texts: &'static PatchTexts,
}

impl PatchMode {
    fn new(diff_cmd: &[&str], apply_args: &'static [&'static str], texts: &'static PatchTexts) -> PatchMode {
        PatchMode {
            diff_cmd: diff_cmd.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
            apply_args,
            apply_check_args: apply_args,
            is_reverse: apply_args.contains(&"-R"),
            index_only: false,
            apply_for_checkout: false,
            texts,
        }
    }

    fn select(mode: AddPMode, revision: Option<&[u8]>) -> PatchMode {
        match (mode, revision) {
            (AddPMode::Add, _) => PatchMode::new(&["diff-files"], &["--cached"], &STAGE),
            (AddPMode::Stash, _) => PatchMode::new(&["diff-index", "HEAD"], &["--cached"], &STASH),
            (AddPMode::Reset, None | Some(b"HEAD")) => PatchMode {
                index_only: true,
                ..PatchMode::new(&["diff-index", "--cached"], &["-R", "--cached"], &UNSTAGE)
            },
            (AddPMode::Reset, _) => PatchMode {
                index_only: true,
                ..PatchMode::new(&["diff-index", "-R", "--cached"], &["--cached"], &APPLY_TO_INDEX)
            },
            (AddPMode::Checkout | AddPMode::Worktree, None) => {
                PatchMode::new(&["diff-files"], &["-R"], &DISCARD_FROM_WORKTREE)
            }
            (AddPMode::Checkout, Some(b"HEAD")) => {
                PatchMode { apply_for_checkout: true, ..PatchMode::new(&["diff-index"], &["-R"], &DISCARD_FROM_BOTH) }
            }
            (AddPMode::Checkout, _) => {
                PatchMode { apply_for_checkout: true, ..PatchMode::new(&["diff-index", "-R"], &[], &APPLY_TO_BOTH) }
            }
            (AddPMode::Worktree, Some(b"HEAD")) => PatchMode::new(&["diff-index"], &["-R"], &DISCARD_FROM_WORKTREE),
            (AddPMode::Worktree, _) => PatchMode::new(&["diff-index", "-R"], &[], &APPLY_TO_WORKTREE),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct HunkHeader {
    old_offset: u64,
    old_count: u64,
    new_offset: u64,
    new_count: u64,
    /// Start/end offsets to the extra text after the second `@@` in the
    /// hunk header, e.g. the function signature. This is expected to
    /// include the newline.
    extra_start: usize,
    extra_end: usize,
    colored_extra_start: usize,
    colored_extra_end: usize,
    suppress_colored_line_range: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum HunkUse {
    #[default]
    Undecided,
    Skip,
    Use,
}

#[derive(Clone, Copy, Default)]
struct Hunk {
    start: usize,
    end: usize,
    colored_start: usize,
    colored_end: usize,
    splittable_into: usize,
    delta: i64,
    use_: HunkUse,
    header: HunkHeader,
}

impl Hunk {
    fn complete_file(&mut self, marker: u8) {
        if matches!(marker, b'-' | b'+') {
            // Last hunk ended in non-context line (i.e. it
            // appended lines to the file, so there are no
            // trailing context lines).
            self.splittable_into += 1;
        }
    }
}

#[derive(Default)]
struct FileDiff {
    head: Hunk,
    hunk: Vec<Hunk>,
    deleted: bool,
    added: bool,
    mode_change: bool,
    binary: bool,
}

impl FileDiff {
    /// The hunk at `index`, or the header if there are no hunks.
    fn hunk_or_head(&mut self, index: usize) -> &mut Hunk {
        if self.hunk.is_empty() { &mut self.head } else { &mut self.hunk[index] }
    }

    fn undecided(&self, index: usize) -> bool {
        self.hunk[index].use_ == HunkUse::Undecided
    }
}

struct AddPState {
    r: &'static Repository,
    index: Rc<IndexState>,
    index_file: Vec<u8>,
    cfg: InteractiveConfig,
    answer: Vec<u8>,

    /// parsed diff
    plain: Vec<u8>,
    colored: Vec<u8>,
    file_diff: Vec<FileDiff>,

    /// patch mode
    mode: PatchMode,
    revision: Option<Vec<u8>>,
}

fn init_color(r: &'static Repository, use_color: GitColorbool, section_and_slot: &str, default: &[u8]) -> Vec<u8> {
    if !want_color(use_color) {
        return Vec::new();
    }
    let value = r.config_get_string_tmp(format!("color.{section_and_slot}"));
    value.and_then(|value| color_parse(&value)).unwrap_or_else(|| default.to_vec())
}

fn check_color_config(r: &'static Repository, var: &str) -> GitColorbool {
    let get = |var: &str| {
        let value = r.config_get_value(var)?;
        Some(git_config_colorbool(Some(var.as_bytes()), value.as_deref(), git_config_bool))
    };
    // Do not rely on want_color() to fall back to color.ui for us. It uses
    // the value parsed by git_color_config(), which may not have been
    // called by the main command.
    get(var).filter(|&ret| ret != GitColorbool::Unknown).or_else(|| get("color.ui")).unwrap_or(GitColorbool::Unknown)
}

impl InteractiveConfig {
    /// `interactive_config_init()`
    pub fn new(r: &'static Repository, opts: &InteractiveOptions) -> InteractiveConfig {
        let interactive = check_color_config(r, "color.interactive");
        let slot = |name, default| init_color(r, interactive, name, default);
        let [header_color, help_color, prompt_color, error_color] = [
            slot("interactive.header", GIT_COLOR_BOLD),
            slot("interactive.help", GIT_COLOR_BOLD_RED),
            slot("interactive.prompt", GIT_COLOR_BOLD_BLUE),
            slot("interactive.error", GIT_COLOR_BOLD_RED),
        ];

        let diff = check_color_config(r, "color.diff");
        let slot = |name, default| init_color(r, diff, name, default);
        let fraginfo_color = slot("diff.frag", diff_get_color(diff, ColorDiff::Fraginfo));
        let mut context_color = slot("diff.context", b"fall back");
        if context_color == b"fall back" {
            context_color = slot("diff.plain", diff_get_color(diff, ColorDiff::Context));
        }
        let file_old_color = slot("diff.old", diff_get_color(diff, ColorDiff::FileOld));
        let file_new_color = slot("diff.new", diff_get_color(diff, ColorDiff::FileNew));
        let reset = |use_color| if want_color(use_color) { GIT_COLOR_RESET } else { b"" };

        let interactive_diff_filter = r.config_get_string("interactive.difffilter");
        let interactive_diff_algorithm = r.config_get_string("diff.algorithm");

        let configured = |key| r.config_get_int(key).inspect(|&n| check_not_negative(n, key)).unwrap_or(-1);
        let mut context = configured("diff.context");
        let mut interhunkcontext = configured("diff.interHunkContext");

        let use_single_key = r.config_get_bool("interactive.singlekey").unwrap_or(false);
        if use_single_key {
            stdin().set_unbuffered();
        }

        if opts.context != -1 {
            check_not_negative(opts.context, "--unified");
            context = opts.context;
        }
        if opts.interhunkcontext != -1 {
            check_not_negative(opts.interhunkcontext, "--inter-hunk-context");
            interhunkcontext = opts.interhunkcontext;
        }

        InteractiveConfig {
            use_color_interactive: interactive,
            use_color_diff: diff,
            header_color,
            help_color,
            prompt_color,
            error_color,
            reset_color_interactive: reset(interactive),
            fraginfo_color,
            context_color,
            file_old_color,
            file_new_color,
            reset_color_diff: reset(diff),
            use_single_key,
            interactive_diff_filter,
            interactive_diff_algorithm,
            context,
            interhunkcontext,
            auto_advance: opts.auto_advance,
        }
    }
}

fn check_not_negative(value: i32, name: &str) {
    if value < 0 {
        die!("{} cannot be negative", name);
    }
}

/// The part that C functions see, which take strings to end at a NUL.
fn c_str(buf: &[u8]) -> &[u8] {
    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// The offset of the end of the line at `start`, without the newline.
fn eol(buf: &[u8], start: usize) -> usize {
    buf[start..].iter().position(|&c| c == b'\n').map_or(buf.len(), |len| start + len)
}

/// Advances `pos` past the range.
fn parse_range(buf: &[u8], pos: &mut usize) -> Option<(u64, u64)> {
    let (offset, len) = strtoumax(&buf[*pos..]);
    if len == 0 {
        return None;
    }
    *pos += len;
    if buf.get(*pos) != Some(&b',') {
        return Some((offset, 1));
    }
    *pos += 1;
    let (count, len) = strtoumax(&buf[*pos..]);
    *pos += len;
    (len != 0).then_some((offset, count))
}

fn parse_hunk_header(plain: &[u8], colored: &[u8], hunk: &mut Hunk) -> i32 {
    let header = &mut hunk.header;
    let line = hunk.start;
    let end = eol(plain, line);

    let mut pos = line;
    let skip = |pos: &mut usize, prefix: &[u8]| {
        let found = plain[*pos..].starts_with(prefix);
        if found {
            *pos += prefix.len();
        }
        found.then_some(())
    };
    let mut parse = || {
        skip(&mut pos, b"@@ -")?;
        let old = parse_range(plain, &mut pos)?;
        skip(&mut pos, b" +")?;
        let new = parse_range(plain, &mut pos)?;
        skip(&mut pos, b" @@")?;
        Some((old, new))
    };
    let Some((old, new)) = parse() else {
        return error!("could not parse hunk header '{}'", b(&plain[line..end]));
    };
    (header.old_offset, header.old_count) = old;
    (header.new_offset, header.new_count) = new;

    hunk.start = end + usize::from(end < plain.len());
    header.extra_start = pos;
    header.extra_end = hunk.start;

    if colored.is_empty() {
        (header.colored_extra_start, header.colored_extra_end) = (0, 0);
        return 0;
    }

    // Now find the extra text in the colored diff
    let line = hunk.colored_start;
    let end = eol(colored, line);
    let extra = find(&colored[line..end], b"@@ -").and_then(|p| {
        let p = line + p + 4;
        Some(p + find(&colored[p..end], b" @@")? + 3)
    });
    if let Some(extra) = extra {
        header.colored_extra_start = extra;
    } else {
        // could not parse colored hunk header, leave as-is
        header.colored_extra_start = hunk.colored_start;
        header.suppress_colored_line_range = true;
    }
    hunk.colored_start = end + usize::from(end < colored.len());
    header.colored_extra_end = hunk.colored_start;

    0
}

fn is_octal(p: &[u8]) -> bool {
    !p.is_empty() && p.iter().all(|c| (b'0'..=b'7').contains(c))
}

/// Empty context lines may omit the leading ' '
fn normalize_marker(p: &[u8]) -> u8 {
    match p {
        [b'\n', ..] | [b'\r', b'\n', ..] => b' ',
        _ => p.first().copied().unwrap_or(0),
    }
}

fn find_next_line(sb: &[u8], offset: usize) -> usize {
    if offset >= sb.len() {
        BUG!("looking for next line beyond buffer ({} >= {})\n{}", offset, sb.len(), b(c_str(sb)));
    }
    let end = eol(sb, offset);
    end + usize::from(end < sb.len())
}

/// Adds a signed value in unsigned arithmetic.
fn shift(value: u64, delta: i64) -> u64 {
    value.wrapping_add_signed(delta)
}

fn dec_mod(a: usize, m: usize) -> usize {
    if a > 0 { a - 1 } else { m - 1 }
}

fn inc_mod(a: usize, m: usize) -> usize {
    if a + 1 < m { a + 1 } else { 0 }
}

const SUMMARY_HEADER_WIDTH: usize = 20;
const SUMMARY_LINE_WIDTH: usize = 80;
const DISPLAY_HUNKS_LINES: usize = 20;

const HELP_PATCH_REMAINDER: &str = "\
j - go to the next undecided hunk, roll over at the bottom
J - go to the next hunk, roll over at the bottom
k - go to the previous undecided hunk, roll over at the top
K - go to the previous hunk, roll over at the top
g - select a hunk to go to
/ - search for a hunk matching the given regex
s - split the current hunk into smaller hunks
e - manually edit the current hunk
p - print the current hunk
P - print the current hunk using the pager
> - go to the next file, roll over at the bottom
< - go to the previous file, roll over at the top
? - print help
HUNKS SUMMARY - Hunks: \x01, USE: \x01, SKIP: \x01
";

impl AddPState {
    fn err(&self, args: fmt::Arguments<'_>) {
        printf!("{}{}{}\n", b(&self.cfg.error_color), args, b(self.cfg.reset_color_interactive));
    }

    fn setup_child_process(&self, args: &[&str]) -> ChildProcess {
        let mut cp = ChildProcess::new();
        cp.args(args);
        cp.git_cmd = true;
        cp.env.push([b"GIT_INDEX_FILE=", self.index_file.as_slice()].concat());
        cp
    }

    /// Runs a command that reads the patch, and returns whether it succeeded.
    fn feed(&self, args: &[&str], more: &[&str], patch: &[u8]) -> bool {
        let mut cp = self.setup_child_process(args);
        cp.args(more);
        pipe_command(&mut cp, Some(patch), None, None) == 0
    }

    fn parse_diff(&mut self, ps: &Pathspec) -> i32 {
        let mut args = self.mode.diff_cmd.clone();
        if self.cfg.context != -1 {
            args.push(xstrfmt!("--unified={}", self.cfg.context));
        }
        if self.cfg.interhunkcontext != -1 {
            args.push(xstrfmt!("--inter-hunk-context={}", self.cfg.interhunkcontext));
        }
        if let Some(algorithm) = &self.cfg.interactive_diff_algorithm {
            args.push(xstrfmt!("--diff-algorithm={}", b(algorithm)));
        }
        if let Some(revision) = &self.revision {
            // could be on an unborn branch
            args.push(if revision == b"HEAD" && repo_get_oid(self.r, b"HEAD").is_none() {
                self.r.hash_algo().empty_tree().to_string().into_bytes()
            } else {
                revision.clone()
            });
        }
        let color_arg_index = args.len();
        // Use `--no-color` explicitly, just in case `diff.color = always`.
        args.extend(["--no-color", "--ignore-submodules=dirty", "-p", "--"].map(|arg| arg.as_bytes().to_vec()));
        args.extend(ps.items.iter().map(|item| item.original.clone()));

        let mut cp = self.setup_child_process(&[]);
        cp.args(&args);
        if capture_command(&mut cp, &mut self.plain, 0) != 0 {
            return error!("could not parse diff");
        }
        if self.plain.is_empty() {
            return 0;
        }
        complete_line(&mut self.plain);

        let is_colored = want_color(self.cfg.use_color_diff);
        if is_colored {
            args[color_arg_index] = b"--color".to_vec();
            let mut colored_cp = self.setup_child_process(&[]);
            colored_cp.args(&args);
            if capture_command(&mut colored_cp, &mut self.colored, 0) != 0 {
                return error!("could not parse colored diff");
            }

            if let Some(diff_filter) = &self.cfg.interactive_diff_filter {
                let mut filter_cp = self.setup_child_process(&[]);
                filter_cp.arg(diff_filter);
                filter_cp.git_cmd = false;
                filter_cp.use_shell = true;
                let mut buf = Vec::new();
                let hint = self.colored.len();
                if pipe_command(&mut filter_cp, Some(&self.colored), Some((&mut buf, hint)), None) < 0 {
                    return error!("failed to run '{}'", b(diff_filter));
                }
                self.colored = buf;
            }

            complete_line(&mut self.colored);
        }

        // parse files and hunks
        if self.parse_hunks(is_colored) { 0 } else { -1 }
    }

    fn parse_hunks(&mut self, is_colored: bool) -> bool {
        let AddPState { plain, colored, file_diff: files, .. } = self;
        let mismatched_output = || {
            error!("mismatched output from interactive.diffFilter");
            advise!("Your filter must maintain a one-to-one correspondence\nbetween its input and output lines.");
            false
        };
        let (mut p, mut colored_p, mut marker) = (0, 0, 0);
        // Whether the current hunk is the header of the file, not its last hunk.
        let mut in_head = true;
        while p != plain.len() {
            let line_end = eol(plain, p);
            let line = &plain[p..];
            let ch = normalize_marker(line);
            let mut mode_change = false;

            if line.starts_with(b"diff ") || line.starts_with(b"* Unmerged path ") {
                if let Some(file_diff) = files.last_mut() {
                    current(file_diff, in_head).complete_file(marker);
                }
                let head = Hunk { start: p, colored_start: colored_p, ..Hunk::default() };
                files.push(FileDiff { head, ..FileDiff::default() });
                in_head = true;
                marker = 0;
            }
            let Some(file_diff) = files.last_mut() else {
                BUG!("diff starts with unexpected line:\n{}\n", b(&plain[p..line_end]));
            };
            let is_mode = |prefix: &[u8]| in_head && plain[p..line_end].strip_prefix(prefix).is_some_and(is_octal);
            if p == file_diff.head.start || file_diff.deleted {
                // The start of the file, or keep the rest of the file in a single "hunk"
            } else if line.starts_with(b"@@ ") || in_head && line.starts_with(b"deleted file") {
                // Should not happen; previous hunk did not end
                // in a context line? Handle it anyway.
                current(file_diff, in_head).complete_file(marker);

                file_diff.deleted = in_head && line.starts_with(b"deleted file");
                file_diff.hunk.push(Hunk { start: p, colored_start: colored_p, ..Hunk::default() });
                in_head = false;
                if !file_diff.deleted && parse_hunk_header(plain, colored, current(file_diff, in_head)) < 0 {
                    return false;
                }

                // Start counting into how many hunks this one can be
                // split
                marker = ch;
            } else if in_head && line.starts_with(b"new file") {
                file_diff.added = true;
            } else if is_mode(b"old mode ") {
                if file_diff.mode_change {
                    BUG!("double mode change?\n\n{}", b(&plain[..line_end]));
                }
                if !file_diff.hunk.is_empty() {
                    BUG!("mode change in the middle?\n\n{}", b(&plain[..line_end]));
                }

                // Do *not* change `in_head`: the mode change pseudo-hunk
                // is _part of_ the header "hunk".
                mode_change = true;
                file_diff.mode_change = true;
                file_diff.hunk.push(Hunk { start: p, colored_start: colored_p, ..Hunk::default() });
            } else if is_mode(b"new mode ") {
                // Extend the "mode change" pseudo-hunk to include also
                // the "new mode" line.
                mode_change = true;
                if !file_diff.mode_change {
                    BUG!("'new mode' without 'old mode'?\n\n{}", b(&plain[..line_end]));
                }
                if file_diff.hunk.len() != 1 {
                    BUG!("mode change in the middle?\n\n{}", b(&plain[..line_end]));
                }
                if p != file_diff.hunk[0].end {
                    BUG!("'new mode' does not immediately follow 'old mode'?\n\n{}", b(&plain[..line_end]));
                }
            } else if in_head && line.starts_with(b"Binary files ") {
                file_diff.binary = true;
            }

            if [file_diff.deleted, file_diff.added, file_diff.mode_change].iter().filter(|&&is| is).count() > 1 {
                BUG!(
                    "diff can only contain delete *or* add *or* a mode change?!?\n{}",
                    b(&plain[file_diff.head.start..line_end])
                );
            }

            let hunk = current(file_diff, in_head);
            if matches!(marker, b'-' | b'+') && ch == b' ' {
                hunk.splittable_into += 1;
            }
            if marker != 0 && ch != b'\\' {
                marker = ch;
            }

            p = line_end + usize::from(line_end < plain.len());
            hunk.end = p;

            if is_colored {
                let colored_eol = eol(colored, colored_p);
                if colored_eol < colored.len() {
                    colored_p = colored_eol + 1;
                } else if p != plain.len() || colored_p == colored.len() {
                    // non-colored has more lines, or the last line has no matching colored one?
                    return mismatched_output();
                } else {
                    colored_p = colored.len();
                }
                hunk.colored_end = colored_p;
            }

            if mode_change {
                let (end, colored_end) = (hunk.end, hunk.colored_end);
                // Adjust the end of the "mode change" pseudo-hunk
                file_diff.hunk[0].end = end;
                file_diff.hunk[0].colored_end = colored_end;
            }
        }
        if let Some(file_diff) = files.last_mut() {
            current(file_diff, in_head).complete_file(marker);
        }

        // non-colored shorter than colored?
        colored_p == colored.len() || mismatched_output()
    }

    fn render_hunk(&self, hunk: &Hunk, delta: i64, colored: bool, out: &mut Vec<u8>) {
        let header = &hunk.header;
        let buf = if colored { &self.colored } else { &self.plain };
        let lines = if colored { hunk.colored_start..hunk.colored_end } else { hunk.start..hunk.end };

        if header.old_offset != 0 || header.new_offset != 0 {
            // Generate the hunk header dynamically, except for special
            // hunks (such as the diff header).
            let extra = if colored {
                header.colored_extra_start..header.colored_extra_end
            } else {
                header.extra_start..header.extra_end
            };
            if colored && header.suppress_colored_line_range {
                out.extend_from_slice(&buf[extra]);
                out.extend_from_slice(&buf[lines]);
                return;
            }
            if colored {
                out.extend_from_slice(&self.cfg.fraginfo_color);
            }

            let (mut old_offset, mut new_offset) = (header.old_offset, header.new_offset);
            if self.mode.is_reverse {
                old_offset = shift(old_offset, -delta);
            } else {
                new_offset = shift(new_offset, delta);
            }

            addf!(*out, "@@ -{}", old_offset);
            if header.old_count != 1 {
                addf!(*out, ",{}", header.old_count);
            }
            addf!(*out, " +{}", new_offset);
            if header.new_count != 1 {
                addf!(*out, ",{}", header.new_count);
            }
            out.extend_from_slice(b" @@");

            if !extra.is_empty() {
                out.extend_from_slice(&buf[extra]);
            } else {
                if colored {
                    out.extend_from_slice(self.cfg.reset_color_diff);
                }
                out.push(b'\n');
            }
        }

        out.extend_from_slice(&buf[lines]);
    }

    fn render_diff_header(&self, file_diff: &FileDiff, colored: bool, out: &mut Vec<u8>) {
        // If there was a mode change, the first hunk is a pseudo hunk that
        // corresponds to the mode line in the header. If the user did not want
        // to stage that "hunk", we actually have to cut it out from the header.
        let head = &file_diff.head;
        if !file_diff.mode_change || file_diff.hunk[0].use_ == HunkUse::Use {
            self.render_hunk(head, 0, colored, out);
            return;
        }
        let first = &file_diff.hunk[0];
        if colored {
            out.extend_from_slice(&self.colored[head.colored_start..first.colored_start]);
            out.extend_from_slice(&self.colored[first.colored_end..head.colored_end]);
        } else {
            out.extend_from_slice(&self.plain[head.start..first.start]);
            out.extend_from_slice(&self.plain[first.end..head.end]);
        }
    }

    /// Coalesce hunks again that were split
    fn merge_hunks(&mut self, file_diff: &FileDiff, hunk_index: &mut usize, use_all: bool, merged: &mut Hunk) -> i32 {
        let mut i = *hunk_index;
        let unused = |hunk: &Hunk| !use_all && hunk.use_ != HunkUse::Use;
        if unused(&file_diff.hunk[i]) {
            return 0;
        }

        *merged = file_diff.hunk[i];
        // We simply skip the colored part (if any) when merging hunks
        (merged.colored_start, merged.colored_end) = (0, 0);

        while let Some(hunk) = file_diff.hunk.get(i + 1) {
            let next = &hunk.header;
            let next_offset = shift(next.new_offset, merged.delta);

            // Stop merging hunks when:
            //
            // - the hunk is not selected for use, or
            // - the hunk does not overlap with the already-merged hunk(s)
            if unused(hunk)
                || merged.header.new_offset >= next_offset
                || merged.header.new_offset.wrapping_add(merged.header.new_count) < next_offset
            {
                break;
            }

            let delta;
            // If the hunks were not edited, and overlap, we can simply
            // extend the line range.
            if merged.start < hunk.start && merged.end > hunk.start {
                merged.end = hunk.end;
                merged.colored_end = hunk.colored_end;
                delta = 0;
            } else {
                let overlapping_line_count =
                    merged.header.new_offset.wrapping_add(merged.header.new_count).wrapping_sub(next_offset);
                let mut overlap_end = hunk.start;
                let mut overlap_start = overlap_end;

                // One of the hunks was edited: the modified hunk was
                // appended to `plain`.
                //
                // Let's ensure that at least the last context line of
                // the first hunk overlaps with the corresponding line
                // of the second hunk, and then merge.
                for j in 0..overlapping_line_count {
                    let overlap_next = find_next_line(&self.plain, overlap_end);
                    let text = &self.plain[hunk.start..hunk.end];
                    if overlap_next > hunk.end {
                        BUG!("failed to find {} context lines in:\n{}", overlapping_line_count, b(text));
                    }
                    if normalize_marker(&self.plain[overlap_end..]) != b' ' {
                        return error!("expected context line #{} in\n{}", j + 1, b(text));
                    }
                    overlap_start = overlap_end;
                    overlap_end = overlap_next;
                }

                let overlap = &self.plain[overlap_start..overlap_end];
                let text = &self.plain[merged.start..merged.end];
                if !text.ends_with(overlap) {
                    return error!("hunks do not overlap:\n{}\n\tdoes not end with:\n{}", b(text), b(overlap));
                }

                // Since the start-end ranges are not adjacent, we
                // cannot simply take the union of the ranges. To
                // address that, we temporarily append the union of the
                // lines to `plain`.
                if merged.end != self.plain.len() {
                    let start = self.plain.len();
                    self.plain.extend_from_within(merged.start..merged.end);
                    merged.start = start;
                }

                self.plain.extend_from_within(overlap_end..hunk.end);
                merged.end = self.plain.len();
                merged.splittable_into += hunk.splittable_into;
                delta = merged.delta;
                merged.delta += hunk.delta;
            }

            let header = &mut merged.header;
            header.old_count = next.old_offset.wrapping_add(next.old_count).wrapping_sub(header.old_offset);
            header.new_count =
                shift(next.new_offset, delta).wrapping_add(next.new_count).wrapping_sub(header.new_offset);
            i += 1;
        }

        if i == *hunk_index {
            return 0;
        }
        *hunk_index = i;
        1
    }

    fn reassemble_patch(&mut self, file_diff: &FileDiff, use_all: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let save_len = self.plain.len();
        let mut delta = 0i64;

        self.render_diff_header(file_diff, false, &mut out);

        let mut i = usize::from(file_diff.mode_change);
        while let Some(&(mut hunk)) = file_diff.hunk.get(i) {
            if !use_all && hunk.use_ != HunkUse::Use {
                delta += hunk.header.old_count.wrapping_sub(hunk.header.new_count) as i64;
            } else {
                // merge overlapping hunks into a temporary hunk
                let mut merged = Hunk::default();
                if self.merge_hunks(file_diff, &mut i, use_all, &mut merged) != 0 {
                    hunk = merged;
                }

                self.render_hunk(&hunk, delta, false, &mut out);

                // In case `merge_hunks()` used `plain` as a scratch
                // pad (this happens when an edited hunk had to be
                // coalesced with another hunk).
                self.plain.truncate(save_len);

                delta += hunk.delta;
            }
            i += 1;
        }
        out
    }

    fn split_hunk(&self, file_diff: &mut FileDiff, hunk_index: usize) {
        let colored = !self.colored.is_empty();
        let whole = file_diff.hunk[hunk_index];
        if whole.splittable_into < 2 {
            return;
        }
        let mut remaining = whole.header;
        let new_hunk = Hunk { splittable_into: 1, ..Hunk::default() };
        let after = hunk_index + 1;
        file_diff.hunk.splice(after..after, vec![new_hunk; whole.splittable_into - 1]);

        let mut h = hunk_index;
        let hunk = &mut file_diff.hunk[h];
        hunk.splittable_into = 1;
        hunk.use_ = HunkUse::Undecided;
        (hunk.header.old_count, hunk.header.new_count) = (0, 0);

        let (mut current, mut colored_current) = (whole.start, whole.colored_start);
        let mut marker = 0;
        let mut first = true;
        let mut context_line_count = 0;

        while h + 1 < hunk_index + whole.splittable_into {
            let mut ch = normalize_marker(&self.plain[current..]);
            if ch == 0 {
                BUG!("buffer overrun while splitting hunks");
            }
            let [hunk, next] = &mut file_diff.hunk[h..h + 2] else { unreachable!() };
            let header = &mut hunk.header;

            // Is this the first context line after a chain of +/- lines?
            // Then record the start of the next split hunk.
            if matches!(marker, b'-' | b'+') && ch == b' ' {
                first = false;
                next.start = current;
                if colored {
                    next.colored_start = colored_current;
                }
                context_line_count = 0;
            }

            // Did a context line precede this +/- line? Then we got us the
            // start of a new hunk!
            if marker == b' ' && matches!(ch, b'-' | b'+') {
                if !first {
                    // The context lines are shared with the previous hunk.
                    remaining.old_offset += header.old_count;
                    remaining.old_count -= header.old_count;
                    remaining.new_offset += header.new_count;
                    remaining.new_count -= header.new_count;

                    // initialize next hunk header's offsets
                    next.header.old_offset = header.old_offset + header.old_count;
                    next.header.new_offset = header.new_offset + header.new_count;

                    // add one split hunk
                    header.old_count += context_line_count;
                    header.new_count += context_line_count;

                    hunk.end = current;
                    if colored {
                        hunk.colored_end = colored_current;
                    }

                    next.header.old_count = context_line_count;
                    next.header.new_count = context_line_count;
                    context_line_count = 0;

                    h += 1;
                    marker = ch;
                    continue;
                }

                if header.old_count != 0 || header.new_count != 0 {
                    BUG!("counts are off: {}/{}", header.old_count, header.new_count);
                }
                header.old_count = context_line_count;
                header.new_count = context_line_count;
                context_line_count = 0;
                first = false;
            }

            // Comment lines are attached to the previous line
            if ch == b'\\' {
                ch = if marker != 0 { marker } else { b' ' };
            }

            // current hunk not done yet
            match ch {
                b' ' => context_line_count += 1,
                b'-' => header.old_count += 1,
                b'+' => header.new_count += 1,
                _ => BUG!("unhandled diff marker: '{}'", b(&[ch])),
            }
            marker = ch;
            current = find_next_line(&self.plain, current);
            if colored {
                colored_current = find_next_line(&self.colored, colored_current);
            }
        }

        // last hunk simply gets the rest
        let hunk = &mut file_diff.hunk[h];
        let header = &mut hunk.header;
        if header.old_offset != remaining.old_offset {
            BUG!("miscounted old_offset: {} != {}", header.old_offset, remaining.old_offset);
        }
        if header.new_offset != remaining.new_offset {
            BUG!("miscounted new_offset: {} != {}", header.new_offset, remaining.new_offset);
        }
        header.old_count = remaining.old_count;
        header.new_count = remaining.new_count;
        hunk.end = whole.end;
        if colored {
            hunk.colored_end = whole.colored_end;
        }
    }

    fn recolor_hunk(&mut self, hunk: &mut Hunk) {
        let AddPState { plain, colored, cfg, .. } = self;
        if colored.is_empty() {
            return;
        }

        hunk.colored_start = colored.len();
        for line in plain[hunk.start..hunk.end].split_inclusive(|&c| c == b'\n') {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            let text = text.strip_suffix(b"\r").unwrap_or(text);
            colored.extend_from_slice(match line[0] {
                b'-' => &cfg.file_old_color,
                b'+' => &cfg.file_new_color,
                _ => &cfg.context_color,
            });
            colored.extend_from_slice(text);
            colored.extend_from_slice(cfg.reset_color_diff);
            colored.extend_from_slice(&line[text.len()..]);
        }
        hunk.colored_end = colored.len();
    }

    /// Returns 0 if the user aborted editing.
    fn edit_hunk_manually(&mut self, hunk: &mut Hunk) -> i32 {
        let comment = comment_line_str();
        let mut buf = Vec::new();
        commented_addf(&mut buf, &comment, fmt!(_("Manual hunk edit mode -- see bottom for a quick guide.\n")));
        self.render_hunk(hunk, 0, false, &mut buf);
        let (removed, added) = if self.mode.is_reverse { ('+', '-') } else { ('-', '+') };
        commented_addf(
            &mut buf,
            &comment,
            fmt!(
                _("---\nTo remove '{removed}' lines, make them ' ' lines (context).\n\
                 To remove '{added}' lines, delete them.\n\
                 Lines starting with {} will be removed.\n"),
                b(&comment)
            ),
        );
        commented_addf(&mut buf, &comment, format_args!("{}", (self.mode.texts.edit_hunk_hint)()));
        commented_addf(
            &mut buf,
            &comment,
            fmt!(_("If it does not apply cleanly, you will be given an opportunity to\n\
                 edit again.  If all lines of the hunk are removed, then the edit is\n\
                 aborted and the hunk is left unchanged.\n")),
        );

        if strbuf_edit_interactively(self.r, &mut buf, b"addp-hunk-edit.diff", &[]) < 0 {
            return -1;
        }

        // strip out commented lines
        hunk.start = self.plain.len();
        for line in buf.split_inclusive(|&c| c == b'\n') {
            if !line.starts_with(&comment) {
                self.plain.extend_from_slice(line);
            }
        }
        hunk.end = self.plain.len();
        if hunk.end == hunk.start {
            // The user aborted editing by deleting everything
            return 0;
        }

        self.recolor_hunk(hunk);

        // If the hunk header is intact, parse it, otherwise simply use the
        // hunk header prior to editing (which will adjust `hunk->start` to
        // skip the hunk header).
        if self.plain[hunk.start] == b'@' && parse_hunk_header(&self.plain, &self.colored, hunk) < 0 {
            return error!("could not parse hunk header");
        }

        1
    }

    /// Returns the change of the number of lines that the edit made.
    fn recount_edited_hunk(&self, hunk: &mut Hunk, orig: &HunkHeader) -> i64 {
        let header = &mut hunk.header;
        hunk.splittable_into = 0;
        (header.old_count, header.new_count) = (0, 0);
        let mut marker = b' ';
        for line in self.plain[hunk.start..hunk.end].split_inclusive(|&c| c == b'\n') {
            let ch = normalize_marker(line);
            match ch {
                b'-' => header.old_count += 1,
                b'+' => header.new_count += 1,
                b' ' => {
                    header.old_count += 1;
                    header.new_count += 1;
                }
                _ => continue,
            }
            if ch != b' ' && marker == b' ' {
                hunk.splittable_into += 1;
            }
            marker = ch;
        }

        let old = orig.old_count.wrapping_sub(orig.new_count);
        old.wrapping_sub(header.old_count).wrapping_add(header.new_count) as i64
    }

    fn run_apply_check(&mut self, file_diff: &FileDiff) -> i32 {
        let patch = self.reassemble_patch(file_diff, true);
        if !self.feed(&["apply", "--check"], self.mode.apply_check_args, &patch) {
            return error!("'git apply --cached' failed");
        }
        0
    }

    /// Returns false at the end of the input.
    fn read_single_character(&mut self) -> bool {
        if self.cfg.use_single_key {
            let found = read_key_without_echo(&mut self.answer);
            printf!("{}\n", b(if found { c_str(&self.answer) } else { b"" }));
            return found;
        }
        git_read_line_interactively(&mut self.answer)
    }

    fn first_letter(&self) -> u8 {
        self.answer.first().map_or(0, u8::to_ascii_lowercase)
    }

    /// Returns `None` at the end of the input.
    fn prompt_yesno(&mut self, prompt: Translated) -> Option<bool> {
        loop {
            color_fprintf(&mut stdout(), &self.cfg.prompt_color, format_args!("{prompt}"));
            flush_stdout();
            if !self.read_single_character() {
                return None;
            }
            // do not limit to 1-byte input to allow 'no' etc.
            match self.first_letter() {
                b'n' => return Some(false),
                b'y' => return Some(true),
                _ => {}
            }
        }
    }

    /// Returns whether the hunk was edited.
    fn edit_hunk_loop(&mut self, file_diff: &mut FileDiff, hunk_index: usize) -> bool {
        let (plain_len, colored_len) = (self.plain.len(), self.colored.len());
        let backup = file_diff.hunk[hunk_index];

        loop {
            let hunk = &mut file_diff.hunk[hunk_index];
            let res = self.edit_hunk_manually(hunk);
            if res == 0 {
                // abandoned
                *hunk = backup;
                return false;
            }

            if res > 0 {
                hunk.delta += self.recount_edited_hunk(hunk, &backup.header);
                if self.run_apply_check(file_diff) == 0 {
                    return true;
                }
            }

            // Drop edits (they were appended to s->plain)
            self.plain.truncate(plain_len);
            self.colored.truncate(colored_len);
            file_diff.hunk[hunk_index] = backup;

            // The program will only accept [y/n] at this point.
            let prompt = tr!("Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ");
            if self.prompt_yesno(prompt) != Some(true) {
                return false;
            }
        }
    }

    fn apply_for_checkout(&mut self, diff: &[u8]) {
        let reverse: &[&str] = if self.mode.is_reverse { &["-R"] } else { &[] };
        let applies_index = self.feed(&["apply", "--cached", "--check"], reverse, diff);
        let applies_worktree = self.feed(&["apply", "--check"], reverse, diff);

        if applies_worktree && applies_index {
            self.feed(&["apply", "--cached"], reverse, diff);
            self.feed(&["apply"], reverse, diff);
        } else if !applies_index {
            self.err(fmt!(_("The selected hunks do not apply to the index!")));
            if self.prompt_yesno(tr!("Apply them to the worktree anyway? ")) == Some(true) {
                self.feed(&["apply"], reverse, diff);
                return;
            }
            self.err(fmt!(_("Nothing was applied.\n")));
        } else {
            // As a last resort, show the diff to the user
            stdout().write(diff);
        }
    }

    fn summarize_hunk(&self, hunk: &Hunk, out: &mut Vec<u8>) {
        let header = &hunk.header;
        let mut summary =
            xstrfmt!(" -{},{} +{},{} ", header.old_offset, header.old_count, header.new_offset, header.new_count);
        if summary.len() < SUMMARY_HEADER_WIDTH {
            summary.resize(SUMMARY_HEADER_WIDTH, b' ');
        }
        let mut lines = self.plain[hunk.start..hunk.end].split_inclusive(|&c| c == b'\n');
        summary.extend_from_slice(lines.find(|line| line[0] != b' ').unwrap_or_default());
        summary.truncate(SUMMARY_LINE_WIDTH);
        out.extend_from_slice(&summary);
        complete_line(out);
    }

    fn display_hunks(&self, file_diff: &FileDiff, start_index: usize) -> usize {
        let end_index = (start_index + DISPLAY_HUNKS_LINES).min(file_diff.hunk.len());
        for (i, hunk) in file_diff.hunk.iter().enumerate().take(end_index).skip(start_index) {
            let mark = match hunk.use_ {
                HunkUse::Use => '+',
                HunkUse::Skip => '-',
                HunkUse::Undecided => ' ',
            };
            let mut buf = xstrfmt!("{}{:2}: ", mark, i + 1);
            self.summarize_hunk(hunk, &mut buf);
            stdout().write(c_str(&buf));
        }
        end_index
    }

    fn apply_patch(&mut self, file_diff: &FileDiff) {
        // Any hunk to be used?
        let is_used = |hunk: &Hunk| hunk.use_ == HunkUse::Use;
        if !file_diff.hunk.iter().any(is_used) && !(file_diff.hunk.is_empty() && is_used(&file_diff.head)) {
            return;
        }

        // At least one hunk selected: apply
        let patch = self.reassemble_patch(file_diff, false);

        self.index.discard();
        if self.mode.apply_for_checkout {
            self.apply_for_checkout(&patch);
        } else if !self.feed(&["apply"], self.mode.apply_args, &patch) {
            error!("'git apply' failed");
        }
        self.index.read_from(&self.index_file, self.r.git_dir());
        if Rc::ptr_eq(&self.index, &self.r.index()) {
            self.r.refresh_and_write_index(REFRESH_QUIET, 0, true, None, None, None);
        }
    }

    fn goto_hunk(&mut self, file_diff: &FileDiff, hunk_index: &mut usize) {
        self.answer.remove(0);
        trim(&mut self.answer);
        let mut i = hunk_index.saturating_sub(DISPLAY_HUNKS_LINES / 2).max(usize::from(file_diff.mode_change));
        let nr = file_diff.hunk.len();
        while self.answer.is_empty() {
            i = self.display_hunks(file_diff, i);
            if i < nr {
                printf!(_("go to which hunk (<ret> to see more)? "));
            } else {
                printf!(_("go to which hunk? "));
            }
            flush_stdout();
            if !getline(&mut self.answer, &mut stdin()) {
                break;
            }
            trim_trailing_newline(&mut self.answer);
        }

        trim(&mut self.answer);
        let answer = c_str(&self.answer);
        let (response, len) = strtoumax(answer);
        if len == 0 || len != answer.len() {
            self.err(fmt!(_("Invalid number: '{}'"), b(answer)));
        } else if 0 < response && response <= nr as u64 {
            *hunk_index = response as usize - 1;
        } else {
            let msg = trn!(nr as u64, "Sorry, only {} hunk available.", "Sorry, only {} hunks available.", nr);
            self.err(format_args!("{msg}"));
        }
    }

    fn print_help(&self, file_diff: &FileDiff, all_decided: bool, commands: &[u8]) {
        let help_color = &self.cfg.help_color;
        color_fprintf(&mut stdout(), help_color, format_args!("{}", (self.mode.texts.help_patch_text)()));

        // Show only those lines of the remainder that are
        // actually applicable with the current hunk.
        let remainder = gettext(HELP_PATCH_REMAINDER.as_bytes());
        for line in remainder.split_inclusive(|&c| c == b'\n') {
            if all_decided && line.starts_with(b"HUNKS SUMMARY") {
                // The last line, with three numbers.
                let count = |use_| file_diff.hunk.iter().filter(|hunk| hunk.use_ == use_).count();
                let numbers = [file_diff.hunk.len(), count(HunkUse::Use), count(HunkUse::Skip)];
                let mut summary = b(line).to_string().replace("%d", "\x01");
                for number in numbers {
                    summary = summary.replacen('\x01', &number.to_string(), 1);
                }
                color_fprintf_ln(&mut stdout(), help_color, format_args!("{summary}"));
            }
            if line[0] == b'?' || commands.contains(&line[0]) {
                let line = line.strip_suffix(b"\n").unwrap_or(line);
                color_fprintf_ln(&mut stdout(), help_color, format_args!("{}", b(line)));
            }
        }
    }

    /// Returns the index of the file to continue with.
    fn patch_update_file(&mut self, idx: usize, flags: u32) -> usize {
        let mut file_diff = std::mem::take(&mut self.file_diff[idx]);
        let next = self.patch_update_file_1(&mut file_diff, idx, flags);
        self.file_diff[idx] = file_diff;
        next
    }

    fn patch_update_file_1(&mut self, file_diff: &mut FileDiff, idx: usize, flags: u32) -> usize {
        // Empty added files have no hunks
        if file_diff.hunk.is_empty() && !file_diff.added {
            return idx + 1;
        }

        let colored = !self.colored.is_empty();
        let auto_advance = self.cfg.auto_advance;
        let file_diff_nr = self.file_diff.len();
        let mut patch_update_resp = idx;
        let mut hunk_index = 0;
        let mut rendered_hunk_index = None;
        let (mut use_pager, mut all_decided) = (false, false);

        let mut buf = Vec::new();
        self.render_diff_header(file_diff, colored, &mut buf);
        stdout().write(c_str(&buf));
        loop {
            let nr = file_diff.hunk.len();
            if hunk_index >= nr {
                hunk_index = 0;
            }
            // All the other hunks, starting before or after this one.
            let others = |step: fn(usize, usize) -> usize| {
                std::iter::successors(Some(hunk_index), move |&i| Some(step(i, nr))).skip(1).take(nr.saturating_sub(1))
            };
            let undecided_previous = others(dec_mod).find(|&i| file_diff.undecided(i));
            let undecided_next = others(inc_mod).find(|&i| file_diff.undecided(i));
            let hunk = *file_diff.hunk_or_head(hunk_index);

            // Everything decided?
            if undecided_previous.is_none() && undecided_next.is_none() && hunk.use_ != HunkUse::Undecided {
                if auto_advance {
                    patch_update_resp += 1;
                    break;
                }
                all_decided = true;
            }

            // The commands that are not always available.
            buf.clear();
            let allow_goto = nr > 1;
            let allow_split = nr != 0 && hunk.splittable_into > 1;
            let allow_edit = nr != 0
                && flags & ADD_P_DISALLOW_EDIT == 0
                && hunk_index + 1 > usize::from(file_diff.mode_change)
                && !file_diff.deleted;
            let allow_goto_file = nr != 0 && !auto_advance && file_diff_nr > 1;
            if nr != 0 {
                if rendered_hunk_index != Some(hunk_index) {
                    if use_pager {
                        setup_pager(self.r);
                        sigchain::push_ignore(libc::SIGPIPE);
                    }
                    self.render_hunk(&hunk, 0, colored, &mut buf);
                    stdout().write(c_str(&buf));
                    rendered_hunk_index = Some(hunk_index);
                    if use_pager {
                        sigchain::pop(libc::SIGPIPE);
                        wait_for_pager();
                        use_pager = false;
                    }
                }

                buf.clear();
                for (allowed, command) in [
                    (undecided_previous.is_some(), ",k"),
                    (allow_goto, ",K"),
                    (undecided_next.is_some(), ",j"),
                    (allow_goto, ",J"),
                    (allow_goto, ",g,/"),
                    (allow_split, ",s"),
                    (allow_edit, ",e"),
                    (allow_goto_file, ",>"),
                    (allow_goto_file, ",<"),
                    (true, ",p,P"),
                ] {
                    if allowed {
                        buf.extend_from_slice(command.as_bytes());
                    }
                }
            }
            let what = if file_diff.deleted {
                PromptMode::Deletion
            } else if file_diff.added {
                PromptMode::Addition
            } else if file_diff.mode_change && hunk_index == 0 {
                PromptMode::ModeChange
            } else {
                PromptMode::Hunk
            };

            let decision = match hunk.use_ {
                HunkUse::Undecided => String::new(),
                HunkUse::Use => tr!(" (was: y)").to_string(),
                HunkUse::Skip => tr!(" (was: n)").to_string(),
            };
            printf!(
                "{}({}/{}) {}{}",
                b(&self.cfg.prompt_color),
                hunk_index + 1,
                nr.max(1),
                (self.mode.texts.prompt)(what, &decision, b(&buf)),
                b(self.cfg.reset_color_interactive)
            );
            flush_stdout();
            if !self.read_single_character() {
                patch_update_resp = file_diff_nr;
                break;
            }

            let Some(&answer) = self.answer.first() else { continue };
            let ch = self.first_letter();

            // 'g' takes a hunk number and '/' takes a regexp
            if self.answer.len() != 1 && ch != b'g' && ch != b'/' {
                self.err(fmt!(_("Only one letter is expected, got '{}'"), b(c_str(&self.answer))));
                continue;
            }
            let after_decision = undecided_next.unwrap_or(nr);
            match (ch, answer) {
                (b'y' | b'n', _) => {
                    file_diff.hunk_or_head(hunk_index).use_ = if ch == b'y' { HunkUse::Use } else { HunkUse::Skip };
                    hunk_index = after_decision;
                }
                (b'a' | b'd', _) => {
                    let use_ = if ch == b'a' { HunkUse::Use } else { HunkUse::Skip };
                    let rest = if nr != 0 {
                        &mut file_diff.hunk[hunk_index..]
                    } else {
                        std::slice::from_mut(&mut file_diff.head)
                    };
                    rest.iter_mut().filter(|hunk| hunk.use_ == HunkUse::Undecided).for_each(|hunk| hunk.use_ = use_);
                    hunk_index = (0..nr).find(|&i| file_diff.undecided(i)).unwrap_or(0);
                }
                (b'q', _) => {
                    patch_update_resp = file_diff_nr;
                    break;
                }
                (_, b'>') if !auto_advance => {
                    if allow_goto_file {
                        patch_update_resp = inc_mod(patch_update_resp, file_diff_nr);
                        break;
                    }
                    self.err(fmt!(_("No next file")));
                }
                (_, b'<') if !auto_advance => {
                    if allow_goto_file {
                        patch_update_resp = dec_mod(patch_update_resp, file_diff_nr);
                        break;
                    }
                    self.err(fmt!(_("No previous file")));
                }
                (_, b'K') if allow_goto => hunk_index = dec_mod(hunk_index, nr),
                (_, b'J') if allow_goto => hunk_index += 1,
                (_, b'K' | b'J') => self.err(fmt!(_("No other hunk"))),
                (_, b'k' | b'j') => match if answer == b'k' { undecided_previous } else { undecided_next } {
                    Some(i) => hunk_index = i,
                    None => self.err(fmt!(_("No other undecided hunk"))),
                },
                (_, b'g') if allow_goto => self.goto_hunk(file_diff, &mut hunk_index),
                (_, b'g') => self.err(fmt!(_("No other hunks to goto"))),
                (_, b'/') if allow_goto => {
                    self.answer.remove(0);
                    trim_trailing_newline(&mut self.answer);
                    if self.answer.is_empty() {
                        printf!(_("search for regex? "));
                        flush_stdout();
                        if !getline(&mut self.answer, &mut stdin()) {
                            break;
                        }
                        trim_trailing_newline(&mut self.answer);
                        if self.answer.is_empty() {
                            continue;
                        }
                    }
                    let pattern = c_str(&self.answer);
                    let regex = match Regex::new(pattern, REG_EXTENDED | REG_NEWLINE) {
                        Ok(regex) => regex,
                        Err(message) => {
                            self.err(fmt!(_("Malformed search regexp {}: {}"), b(pattern), message));
                            continue;
                        }
                    };
                    let mut i = hunk_index;
                    loop {
                        // Upstream does not clear the buffer: the commands and
                        // the hunks before are searched as well.
                        self.render_hunk(&file_diff.hunk[i], 0, false, &mut buf);
                        if regex.try_exec_buf(c_str(&buf), &mut [None], 0) != Ok(false) {
                            break;
                        }
                        i = inc_mod(i, nr);
                        if i == hunk_index {
                            self.err(fmt!(_("No hunk matches the given pattern")));
                            break;
                        }
                    }
                    hunk_index = i;
                }
                (_, b'/') => self.err(fmt!(_("No other hunks to search"))),
                (_, b's') if allow_split => {
                    self.split_hunk(file_diff, hunk_index);
                    color_fprintf_ln(
                        &mut stdout(),
                        &self.cfg.header_color,
                        fmt!(_("Split into {} hunks."), hunk.splittable_into),
                    );
                    rendered_hunk_index = None;
                }
                (_, b's') => self.err(fmt!(_("Sorry, cannot split this hunk"))),
                (_, b'e') if allow_edit => {
                    if self.edit_hunk_loop(file_diff, hunk_index) {
                        file_diff.hunk[hunk_index].use_ = HunkUse::Use;
                        hunk_index = after_decision;
                    }
                }
                (_, b'e') => self.err(fmt!(_("Sorry, cannot edit this hunk"))),
                (b'p', _) => {
                    rendered_hunk_index = None;
                    use_pager = answer == b'P';
                }
                (_, b'?') => self.print_help(file_diff, all_decided, &buf),
                _ => self.err(fmt!(_("Unknown command '{}' (use '?' for help)"), b(c_str(&self.answer)))),
            }
        }

        if auto_advance {
            self.apply_patch(file_diff);
        }

        printf!("\n");
        patch_update_resp
    }

    /// `run_add_p_common()`
    fn run(&mut self, ps: &Pathspec, flags: u32) -> i32 {
        if self.parse_diff(ps) < 0 {
            return -1;
        }

        let nr = self.file_diff.len();
        let mut binary_count = 0;
        let mut i = 0;
        while i < nr {
            let file_diff = &self.file_diff[i];
            if file_diff.binary && file_diff.hunk.is_empty() {
                binary_count += 1;
                i += 1;
            } else {
                i = self.patch_update_file(i, flags);
            }
        }

        if !self.cfg.auto_advance {
            for i in 0..nr {
                let file_diff = std::mem::take(&mut self.file_diff[i]);
                self.apply_patch(&file_diff);
            }
        }

        if nr == 0 {
            self.err(fmt!(_("No changes.")));
        } else if binary_count == nr {
            self.err(fmt!(_("Only binary files changed.")));
        }
        0
    }
}

/// The hunk that is being parsed.
fn current(file_diff: &mut FileDiff, in_head: bool) -> &mut Hunk {
    match file_diff.hunk.last_mut() {
        Some(hunk) if !in_head => hunk,
        _ => &mut file_diff.head,
    }
}

/// Lets the user choose hunks of the difference that the mode is about, and
/// applies them. Returns -1 on failure.
/// Runs `f`, in which this and all other processes use the index file `path`.
pub fn with_index_file<T>(r: &'static Repository, path: &'static [u8], f: impl FnOnce() -> T) -> T {
    const INDEX_ENVIRONMENT: &str = "GIT_INDEX_FILE";
    let old_repo_index_file = r.index_file.replace(Some(path));
    let old_index_env = getenv(INDEX_ENVIRONMENT);
    setenv(INDEX_ENVIRONMENT, path);

    let ret = f();

    r.index_file.set(old_repo_index_file);
    match old_index_env {
        Some(old) if !old.is_empty() => setenv(INDEX_ENVIRONMENT, &old),
        _ => unsetenv(INDEX_ENVIRONMENT),
    }
    ret
}

pub fn run_add_p(
    r: &'static Repository,
    mode: AddPMode,
    opts: &InteractiveOptions,
    revision: Option<&[u8]>,
    ps: &Pathspec,
    flags: u32,
) -> i32 {
    let mut s = AddPState {
        r,
        index: r.index(),
        index_file: r.index_file().to_vec(),
        cfg: InteractiveConfig::new(r, opts),
        answer: Vec::new(),
        plain: Vec::new(),
        colored: Vec::new(),
        file_diff: Vec::new(),
        mode: PatchMode::select(mode, revision),
        revision: revision.map(<[u8]>::to_vec),
    };

    r.index().discard();
    r.read_index();
    if !s.mode.index_only && r.refresh_and_write_index(REFRESH_QUIET, 0, true, None, None, None) < 0 {
        return -1;
    }

    s.run(ps, flags)
}

/// Like [`run_add_p`], for the changes of the commit `revision` and with
/// another index.
pub fn run_add_p_index(
    r: &'static Repository,
    index: Rc<IndexState>,
    index_file: &[u8],
    opts: &InteractiveOptions,
    revision: &[u8],
    ps: &Pathspec,
    flags: u32,
) -> i32 {
    let mode = PatchMode { index_only: true, ..PatchMode::new(&["diff-tree", "-r"], &["--cached"], &STAGE_INDEX) };
    let mut s = AddPState {
        r,
        index,
        index_file: index_file.to_vec(),
        cfg: InteractiveConfig::new(r, opts),
        answer: Vec::new(),
        plain: Vec::new(),
        colored: Vec::new(),
        file_diff: Vec::new(),
        mode,
        revision: Some(revision.to_vec()),
    };

    let Some(commit) = lookup_commit_reference_by_name(revision) else {
        s.err(fmt!(_("Revision does not refer to a commit")));
        return -1;
    };
    let parent = commit.parents().and_then(|parent| parent.item.get().tree_oid(r));
    let parent_tree_oid = parent.unwrap_or_else(|| *r.hash_algo().empty_tree());
    s.mode.diff_cmd.push(parent_tree_oid.to_string().into_bytes());

    s.run(ps, flags)
}
