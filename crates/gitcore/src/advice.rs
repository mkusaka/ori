//! Hints for the user, controlled by `advice.*`. Ported from advice.c.

use crate::color::{GitColorbool, color_parse, git_config_colorbool, want_color_fd};
use crate::config::{config_error_nonbool, git_config_bool};
use crate::parse::git_env_bool;
use crate::strbuf;
use crate::usage::b;
use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// In the order of [`KEYS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Advice {
    AddEmbeddedRepo,
    AddEmptyPathspec,
    AddIgnoredFile,
    AmbiguousFetchRefspec,
    AmWorkDir,
    CheckoutAmbiguousRemoteBranchName,
    CommitBeforeMerge,
    DefaultBranchName,
    DetachedHead,
    Diverging,
    FetchSetHeadWarn,
    FetchShowForcedUpdates,
    ForceDeleteBranch,
    GraftFileDeprecated,
    HistoryUpdateRefs,
    IgnoredHook,
    ImplicitIdentity,
    MergeConflict,
    NestedTag,
    ObjectNameWarning,
    PushAlreadyExists,
    PushFetchFirst,
    PushNeedsForce,
    PushNonFfCurrent,
    PushNonFfMatching,
    PushRefNeedsUpdate,
    PushRepoLooksLikeRef,
    PushUnqualifiedRefName,
    PushUpdateRejected,
    PushUpdateRejectedAlias,
    RebaseTodoError,
    RefSyntax,
    ResetNoRefreshWarning,
    ResolveConflict,
    RmHints,
    SequencerInUse,
    SetUpstreamFailure,
    SkippedCherryPicks,
    SparseIndexExpanded,
    StatusAheadBehindWarning,
    StatusHints,
    StatusUOption,
    SubmodulesNotUpdated,
    SubmoduleAlternateErrorStrategyDie,
    SubmoduleMergeConflict,
    SuggestDetachingHead,
    UpdateSparsePath,
    WaitingForEditor,
    WorktreeAddOrphan,
}

const N: usize = 49;
/// Names below `advice.`.
pub const KEYS: [&str; N] = [
    "addEmbeddedRepo",
    "addEmptyPathspec",
    "addIgnoredFile",
    "ambiguousFetchRefspec",
    "amWorkDir",
    "checkoutAmbiguousRemoteBranchName",
    "commitBeforeMerge",
    "defaultBranchName",
    "detachedHead",
    "diverging",
    "fetchRemoteHEADWarn",
    "fetchShowForcedUpdates",
    "forceDeleteBranch",
    "graftFileDeprecated",
    "historyUpdateRefs",
    "ignoredHook",
    "implicitIdentity",
    "mergeConflict",
    "nestedTag",
    "objectNameWarning",
    "pushAlreadyExists",
    "pushFetchFirst",
    "pushNeedsForce",
    "pushNonFFCurrent",
    "pushNonFFMatching",
    "pushRefNeedsUpdate",
    "pushRepoLooksLikeRef",
    "pushUnqualifiedRefName",
    "pushUpdateRejected",
    "pushNonFastForward",
    "rebaseTodoError",
    "refSyntax",
    "resetNoRefresh",
    "resolveConflict",
    "rmHints",
    "sequencerInUse",
    "setUpstreamFailure",
    "skippedCherryPicks",
    "sparseIndexExpanded",
    "statusAheadBehindWarning",
    "statusHints",
    "statusUoption",
    "submodulesNotUpdated",
    "submoduleAlternateErrorStrategyDie",
    "submoduleMergeConflict",
    "suggestDetachingHead",
    "updateSparsePath",
    "waitingForEditor",
    "worktreeAddOrphan",
];

const LEVEL_NONE: u8 = 0;
const LEVEL_DISABLED: u8 = 1;
const LEVEL_ENABLED: u8 = 2;
static LEVELS: [AtomicU8; N] = [const { AtomicU8::new(LEVEL_NONE) }; N];

struct Colors {
    use_color: GitColorbool,
    reset: Vec<u8>,
    hint: Vec<u8>,
}
static COLORS: Mutex<Option<Colors>> = Mutex::new(None);

fn with_colors<T>(f: impl FnOnce(&mut Colors) -> T) -> T {
    let mut c = COLORS.lock().unwrap_or_else(|e| e.into_inner());
    f(c.get_or_insert_with(|| Colors {
        use_color: GitColorbool::Unknown,
        reset: b"\x1b[m".to_vec(),
        hint: b"\x1b[33m".to_vec(),
    }))
}

fn vadvise(args: fmt::Arguments<'_>, instructions_for: Option<&str>) {
    let mut buf = Vec::new();
    strbuf::addf(&mut buf, args);
    if let Some(key) = instructions_for {
        addf!(&mut buf, "\nDisable this message with \"git config set --global advice.{} false\"", key);
    }
    let (hint, reset) = with_colors(|c| {
        if want_color_fd(2, c.use_color, || false) {
            (c.hint.clone(), c.reset.clone())
        } else {
            (Vec::new(), Vec::new())
        }
    });
    let text = buf.strip_suffix(b"\n").unwrap_or(&buf);
    if buf.is_empty() {
        return;
    }
    for line in text.split(|&c| c == b'\n') {
        let blank = if line.is_empty() { "" } else { " " };
        eprintf!("{}", tr!("{}hint:{}{}{}\n", b(&hint), blank, b(line), b(&reset)));
    }
}

pub fn advise_fmt(args: fmt::Arguments<'_>) {
    vadvise(args, None);
}

pub fn advice_enabled(kind: Advice) -> bool {
    static GLOBALLY_ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = LEVELS[kind as usize].load(Relaxed) != LEVEL_DISABLED;
    if !*GLOBALLY_ENABLED.get_or_init(|| git_env_bool("GIT_ADVICE", true)) {
        return false;
    }
    if kind == Advice::PushUpdateRejected {
        return enabled && advice_enabled(Advice::PushUpdateRejectedAlias);
    }
    enabled
}

pub fn advise_if_enabled_fmt(kind: Advice, args: fmt::Arguments<'_>) {
    if advice_enabled(kind) {
        let unset = LEVELS[kind as usize].load(Relaxed) == LEVEL_NONE;
        vadvise(args, unset.then_some(KEYS[kind as usize]));
    }
}

#[macro_export]
macro_rules! advise {
    (raw $($a:tt)*) => { $crate::advice::advise_fmt(format_args!($($a)*)) };
    ($fmt:literal $($a:tt)*) => { $crate::advice::advise_fmt(format_args!("{}", $crate::tr!($fmt $($a)*))) };
    ($($a:tt)*) => { $crate::advice::advise_fmt(format_args!($($a)*)) };
}
#[macro_export]
macro_rules! advise_if_enabled {
    ($kind:expr, raw $($a:tt)*) => {
        $crate::advice::advise_if_enabled_fmt($kind, format_args!($($a)*))
    };
    ($kind:expr, $fmt:literal $($a:tt)*) => {
        $crate::advice::advise_if_enabled_fmt($kind, format_args!("{}", $crate::tr!($fmt $($a)*)))
    };
    ($kind:expr, $($a:tt)*) => { $crate::advice::advise_if_enabled_fmt($kind, format_args!($($a)*)) };
}

pub fn git_default_advice_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"color.advice" {
        let v = git_config_colorbool(Some(var), value, git_config_bool);
        with_colors(|c| c.use_color = v);
        return 0;
    }
    if let Some(slot) = var.strip_prefix(b"color.advice.") {
        let is_reset = slot.eq_ignore_ascii_case(b"reset");
        if !is_reset && !slot.eq_ignore_ascii_case(b"hint") {
            return 0;
        }
        let Some(value) = value else { return config_error_nonbool(var) };
        let Some(color) = color_parse(value) else { return -1 };
        with_colors(|c| *(if is_reset { &mut c.reset } else { &mut c.hint }) = color);
        return 0;
    }
    let Some(key) = var.strip_prefix(b"advice.") else { return 0 };
    if let Some(i) = KEYS.iter().position(|k| k.as_bytes().eq_ignore_ascii_case(key)) {
        LEVELS[i].store(if git_config_bool(var, value) { LEVEL_ENABLED } else { LEVEL_DISABLED }, Relaxed);
    }
    0
}

/// `me` is the command that cannot run.
pub fn error_resolve_conflict(me: &str) -> i32 {
    match me {
        "cherry-pick" => error!("Cherry-picking is not possible because you have unmerged files."),
        "commit" => error!("Committing is not possible because you have unmerged files."),
        "merge" => error!("Merging is not possible because you have unmerged files."),
        "pull" => error!("Pulling is not possible because you have unmerged files."),
        "revert" => error!("Reverting is not possible because you have unmerged files."),
        "rebase" => error!("Rebasing is not possible because you have unmerged files."),
        _ => BUG!("Unhandled conflict reason '{}'", me),
    };
    if advice_enabled(Advice::ResolveConflict) {
        advise!(
            "Fix them up in the work tree, and then use 'git add/rm <file>'\nas appropriate to mark resolution and make a commit."
        );
    }
    -1
}

pub fn die_resolve_conflict(me: &str) -> ! {
    error_resolve_conflict(me);
    die!("Exiting because of an unresolved conflict.")
}

pub fn die_conclude_merge() -> ! {
    error!("You have not concluded your merge (MERGE_HEAD exists).");
    if advice_enabled(Advice::ResolveConflict) {
        advise!("Please, commit your changes before merging.");
    }
    die!("Exiting because of unfinished merge.")
}

pub fn die_ff_impossible() -> ! {
    advise_if_enabled!(
        Advice::Diverging,
        "Diverging branches can't be fast-forwarded, you need to either:\n\n\tgit merge --no-ff\n\nor:\n\n\tgit rebase\n"
    );
    die!("Not possible to fast-forward, aborting.")
}

pub fn advise_on_updating_sparse_paths(paths: &[Vec<u8>]) {
    if paths.is_empty() {
        return;
    }
    eprintf!(_(
        "The following paths and/or pathspecs matched paths that exist\noutside of your sparse-checkout definition, so will not be\nupdated in the index:\n"
    ));
    for p in paths {
        eprintf!("{}\n", b(p));
    }
    advise_if_enabled!(
        Advice::UpdateSparsePath,
        "If you intend to update such entries, try one of the following:\n* Use the --sparse option.\n* Disable or modify the sparsity rules."
    );
}

pub fn detach_advice(new_name: &[u8]) {
    eprintf!(
        _(
            "Note: switching to '{}'.\n\nYou are in 'detached HEAD' state. You can look around, make experimental\nchanges and commit them, and you can discard any commits you make in this\nstate without impacting any branches by switching back to a branch.\n\nIf you want to create a new branch to retain commits you create, you may\ndo so (now or later) by using -c with the switch command. Example:\n\n  git switch -c <new-branch-name>\n\nOr undo this operation with:\n\n  git switch -\n\nTurn off this advice by setting config variable advice.detachedHead to false\n\n"
        ),
        b(new_name)
    );
}

pub fn advise_on_moving_dirty_path(paths: &[Vec<u8>]) {
    if paths.is_empty() {
        return;
    }
    eprintf!(_(
        "The following paths have been moved outside the\nsparse-checkout definition but are not sparse due to local\nmodifications.\n"
    ));
    for p in paths {
        eprintf!("{}\n", b(p));
    }
    advise_if_enabled!(
        Advice::UpdateSparsePath,
        "To correct the sparsity of these paths, do the following:\n* Use \"git add --sparse <paths>\" to update the index\n* Use \"git sparse-checkout reapply\" to apply the sparsity rules"
    );
}
