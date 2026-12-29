//! Git builtin/pull.c:die_no_merge_candidates. A completed fetch with no
//! merge candidate is a pull failure (exit 1), not a transport error.
use super::{Context, Options};
use std::os::unix::ffi::OsStrExt;

pub(super) fn explain(ctx: &Context<'_>, opts: &Options, branch: Option<&[u8]>) {
    let mut parse = true;
    let mut words = opts.fetch.iter().map(|arg| arg.as_bytes()).filter(|arg| {
        if parse && *arg == b"--" {
            parse = false;
            false
        } else {
            !parse || !arg.starts_with(b"-")
        }
    });
    let repo = words.next();
    let rebase = opts.rebase == Some(true);
    let config = &ctx.repo.config;
    let field = |suffix: &[u8]| {
        let key = [b"branch.".as_slice(), branch?, suffix].concat();
        config.entries().find_map(|(_, k, v)| (k == key).then_some(v).flatten())
    };
    if words.next().is_some() {
        if rebase {
            eprintln!("There is no candidate for rebasing against among the refs that you just fetched.");
        } else {
            eprintln!("There are no candidates for merging among the refs that you just fetched.");
        }
        eprintln!("Generally this means that you provided a wildcard refspec which had no\nmatches on the remote end.");
    } else if let Some(repo) = repo
        && branch.is_some()
        && Some(repo) != field(b".remote")
    {
        eprintln!(
            "You asked to pull from the remote '{}', but did not specify\na branch. Because this is not the default configured remote\nfor your current branch, you must specify a branch on the command line.",
            String::from_utf8_lossy(repo)
        );
    } else if let Some(name) = field(b".merge") {
        eprintln!(
            "Your configuration specifies to merge with the ref '{}'\nfrom the remote, but no such ref was fetched.",
            String::from_utf8_lossy(name)
        );
    } else {
        if branch.is_some() {
            eprintln!("There is no tracking information for the current branch.");
        } else {
            eprintln!("You are not currently on a branch.");
        }
        let mode = if rebase { "rebase against" } else { "merge with" };
        eprintln!(
            "Please specify which branch you want to {mode}.\nSee git-pull(1) for details.\n\n    git pull <remote> <branch>\n"
        );
        if let Some(name) = branch {
            let mut remotes = crate::transfer::config::ordered_names(config);
            let remote = remotes.next().filter(|_| remotes.next().is_none()).unwrap_or(b"<remote>");
            eprintln!(
                "If you wish to set tracking information for this branch you can do so with:\n\n    git branch --set-upstream-to={}/<branch> {}\n",
                String::from_utf8_lossy(remote),
                String::from_utf8_lossy(name)
            );
        }
    }
}
