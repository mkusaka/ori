use super::options::{DeclarativeOption as Opt, ParsedArgs};
use super::sequencer_cmd;

pub(super) const USAGE: &str = "usage: git revert [--[no-]edit] [-n] [-m <parent-number>] [-s] [-S[<keyid>]] <commit>...\n   or: git revert (--continue | --skip | --abort | --quit)";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(None, "quit", false, "end revert or cherry-pick sequence"),
    Opt::boolean(
        None,
        "continue",
        false,
        "resume revert or cherry-pick sequence",
    ),
    Opt::boolean(
        None,
        "abort",
        false,
        "cancel revert or cherry-pick sequence",
    ),
    Opt::boolean(None, "skip", false, "skip current commit and continue"),
    Opt::string(
        None,
        "cleanup",
        "mode",
        true,
        "how to strip spaces and #comments from message",
    ),
    Opt::boolean(Some('n'), "no-commit", false, "don't automatically commit"),
    Opt::boolean(None, "commit", false, "opposite of --no-commit"),
    Opt::boolean(Some('e'), "edit", true, "edit the commit message"),
    Opt::boolean(Some('s'), "signoff", true, "add a Signed-off-by trailer"),
    Opt::integer(
        Some('m'),
        "mainline",
        "parent-number",
        true,
        "select mainline parent",
    ),
    Opt::boolean(
        None,
        "rerere-autoupdate",
        true,
        "update the index with reused conflict resolution if possible",
    ),
    Opt::string(None, "strategy", "strategy", true, "merge strategy"),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option",
        true,
        "option for merge strategy",
    ),
    Opt::optional(Some('S'), "gpg-sign", "key-id", true, "GPG sign commit"),
    Opt::boolean(
        None,
        "reference",
        true,
        "use the 'reference' format to refer to commits",
    ),
];

pub fn run(args: ParsedArgs) -> ori_core::Result<()> {
    sequencer_cmd::run_revert(args)
}
