use super::{Prune, edit_error};
use crate::{Context, ExitStatus};
use fori_core::Result;
use std::io::Write;

const EDIT: &str = "    -n, --[no-]dry-run    do not actually prune any entries
    --[no-]rewrite        rewrite the old SHA1 with the new SHA1 of the entry that now precedes it
    --[no-]updateref      update the reference to the value of the top reflog entry
    --[no-]verbose        print extra information on screen
";

impl Prune {
    fn usage(self) -> String {
        match self {
            Self::Expire | Self::CheckExpiry => format!(
                "usage: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]
                         [--rewrite] [--updateref] [--stale-fix]
                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]

{EDIT}    --expire <timestamp>  prune entries older than the specified time
    --expire-unreachable <timestamp>
                          prune entries older than <time> that are not reachable from the current tip of the branch
    --[no-]stale-fix      prune any reflog entries that point to broken commits
    --[no-]all            process the reflogs of all references
    --[no-]single-worktree
                          limits processing to reflogs from the current worktree only
"
            ),
            Self::Delete => format!(
                "usage: git reflog delete [--rewrite] [--updateref]
                         [--dry-run | -n] [--verbose] <ref>@{{<specifier>}}...

{EDIT}"
            ),
            Self::Drop => "usage: git reflog drop [--all [--single-worktree] | <refs>...]

    --[no-]all            drop the reflogs of all references
    --[no-]single-worktree
                          drop reflogs from the current worktree only
"
            .into(),
        }
    }

    pub(super) fn unparsed(self, ctx: &mut Context<'_>, flag: &[u8]) -> Result<ExitStatus> {
        if matches!(flag, b"h" | b"--help" | b"--help-all") {
            ctx.line(self.usage().as_bytes())?;
            return Ok(ExitStatus::Success);
        }
        if let Some(option) = flag.strip_prefix(b"--") {
            let name = String::from_utf8_lossy(option).replace(char::is_control, "?");
            let _ = edit_error(format_args!("unknown option `{name}'"));
        } else {
            let switch = if flag[0].is_ascii_graphic() { char::from(flag[0]) } else { '?' };
            let _ = edit_error(format_args!("unknown switch `{switch}'"));
        }
        let _ = writeln!(std::io::stderr().lock(), "{}", self.usage());
        Ok(ExitStatus::Usage)
    }
}
