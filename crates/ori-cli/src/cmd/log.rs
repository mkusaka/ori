//! Porcelain entry points for history display commands.
//!
//! Shared revision selection and commit rendering live alongside the other
//! revision walkers in `history_commands`; this module owns the log-family
//! command wiring and the historical `whatchanged` default.

use ori_core::Result;

use super::history_commands::{self, LOG_OPTIONS};
use super::options::{ParsedArgs, ParsedOption, ParsedToken};

pub(super) const OPTIONS: &[super::options::DeclarativeOption] = LOG_OPTIONS;
pub(super) const USAGE: &str = history_commands::LOG_USAGE;

pub fn run(parsed: ParsedArgs) -> Result<()> {
    history_commands::log(parsed, false)
}

pub fn show(parsed: ParsedArgs) -> Result<()> {
    history_commands::log(parsed, true)
}

pub fn whatchanged(mut parsed: ParsedArgs) -> Result<()> {
    if !parsed.is_set("i-still-use-this") {
        return Err(ori_core::Error::Exit(128, "'git whatchanged' will be removed soon.\n\nhint: You can replace 'git whatchanged <opts>' with:\nhint:\tgit log <opts> --raw --no-merges\nhint: Or make an alias:\nhint:\tgit config set --global alias.whatchanged 'log --raw --no-merges'\n\nIf you need a replacement:\n\n- Read https://git-scm.com/docs/BreakingChanges.html.\n\n- Check what others on the mailing list suggest as a replacement:\n  https://lore.kernel.org/git/?q=git%20whatchanged\n\n- Send an email to <git@vger.kernel.org> asking for help, only if\n  suggestions by others do not work for you.\n\nfatal: refusing to run without --i-still-use-this".into()));
    }
    for name in ["raw", "no-merges"] {
        let option = ParsedOption {
            name: name.to_owned(),
            value: None,
            negated: false,
        };
        parsed.options.push(option.clone());
        parsed.ordered.push(ParsedToken::Option(option));
    }
    history_commands::log(parsed, false)
}
