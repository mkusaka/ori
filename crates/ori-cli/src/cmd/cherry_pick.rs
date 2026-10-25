use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};
use super::sequencer_cmd;

pub(super) const USAGE: &str = "usage: git cherry-pick [--edit] [-n] [-m <parent-number>] [-s] [-x] [--ff]\n                       [-S[<keyid>]] <commit>...\n   or: git cherry-pick (--continue | --skip | --abort | --quit)";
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
    Opt::new(
        Some('x'),
        None,
        OptionKind::Boolean,
        false,
        None,
        "append commit name",
    ),
    Opt::boolean(None, "ff", true, "allow fast-forward"),
    Opt::boolean(
        None,
        "allow-empty",
        true,
        "preserve initially empty commits",
    ),
    Opt::boolean(
        None,
        "allow-empty-message",
        true,
        "allow commits with empty messages",
    ),
    Opt::boolean(
        None,
        "keep-redundant-commits",
        true,
        "deprecated: use --empty=keep instead",
    ),
    Opt::string(
        None,
        "empty",
        "stop|drop|keep",
        false,
        "how to handle commits that become empty",
    ),
];

pub fn run(args: ParsedArgs) -> ori_core::Result<()> {
    sequencer_cmd::run_pick(args)
}
