use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::sequencer_cmd;

pub(super) const USAGE: &str =
    "usage: git cherry-pick [--edit] [-n] [-m parent-number] [-x] <commit>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('n'),
        "no-commit",
        false,
        "apply changes without making a commit",
    ),
    Opt::boolean(Some('e'), "edit", false, "edit the commit message"),
    Opt::boolean(
        None,
        "allow-empty",
        false,
        "preserve initially empty commits",
    ),
    Opt::boolean(
        None,
        "allow-empty-message",
        false,
        "allow an empty commit message",
    ),
    Opt::boolean(None, "ff", true, "fast-forward if possible"),
    Opt::boolean(
        None,
        "keep-redundant-commits",
        false,
        "allow redundant commits to be picked",
    ),
    Opt::string(
        None,
        "empty",
        "mode",
        false,
        "how to handle commits that become empty",
    ),
    Opt::boolean(
        Some('x'),
        "append-source",
        false,
        "append the source commit reference",
    ),
    Opt::integer(
        Some('m'),
        "mainline",
        "parent-number",
        false,
        "select the parent number",
    ),
    Opt::string(
        Some('s'),
        "strategy",
        "strategy",
        false,
        "use the given merge strategy",
    ),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option",
        false,
        "option for the merge strategy",
    ),
    Opt::boolean(None, "continue", false, "continue the current operation"),
    Opt::boolean(None, "skip", false, "skip the current commit"),
    Opt::boolean(
        None,
        "abort",
        false,
        "cancel the operation and return to the previous state",
    ),
    Opt::boolean(None, "quit", false, "forget the current operation"),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
];

pub fn run(args: ParsedArgs) -> ori_core::Result<()> {
    sequencer_cmd::run_pick(args)
}
