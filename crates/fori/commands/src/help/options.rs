//! Option spellings and related switches are grouped beside each parser.
use std::io::{self, Write};

fn table(name: &[u8]) -> Option<&'static str> {
    Some(match name {
        b"status" => include_str!("../status.options"),
        b"add" => include_str!("../add.options"),
        b"commit" => include_str!("../commit/message.options"),
        b"switch" => include_str!("../switch.options"),
        b"restore" => include_str!("../restore.options"),
        b"log" => include_str!("../log.options"),
        b"diff" => include_str!("../diff_tree/diff.options"),
        b"push" => include_str!("../push.options"),
        b"send-pack" => include_str!("../push/plumbing.options"),
        b"pull" => include_str!("../pull.options"),
        b"fetch" => include_str!("../fetch.options"),
        b"merge" => include_str!("../merge/merge.options"),
        b"rebase" => include_str!("../sequence/rebase.options"),
        b"stash" => include_str!("../stash.options"),
        b"branch" => include_str!("../branch.options"),
        b"tag" => include_str!("../tag.options"),
        b"clone" => include_str!("../clone.options"),
        _ => return None,
    })
}

pub(super) const REPOSITORY_DIFF: &str = include_str!("../diff_tree/usage.txt");
const NO_INDEX: &str = include_str!("../diff_tree/no-index-usage.txt");

pub(super) fn no_index(out: &mut dyn Write, all: bool) -> io::Result<()> {
    let (_, options) = NO_INDEX.split_once('\n').ok_or(io::ErrorKind::InvalidData)?;
    if all {
        writeln!(out, "\n    --no-index")?;
    }
    writeln!(out, "{options}")
}

pub(super) fn write(out: &mut dyn Write, name: &[u8]) -> io::Result<()> {
    match name {
        b"diff-tree" | b"diff-files" | b"diff-index" => {
            if name == b"diff-tree" {
                out.write_all(
                    b"
  -r            diff recursively
  -c            show combined diff for merge commits
  --cc          show combined diff for merge commits removing uninteresting hunks
  --combined-all-paths
                show name of file in all parents for combined diffs
  --root        include the initial commit as diff against /dev/null
",
                )?;
            }
            let (_, common) = REPOSITORY_DIFF.split_once("\n\n").ok_or(io::ErrorKind::InvalidData)?;
            return writeln!(out, "\n{common}");
        }
        b"diff-pairs" => return no_index(out, false),
        b"for-each-repo" => {
            return out.write_all(b"\n    --[no-]config <config>\n                          config key storing a list of repository paths\n    --[no-]keep-going     keep going even if command fails in a repository\n\n");
        }
        b"var" => {
            return out.write_all(b"\n    -l                    list all variables\n    -z                    terminate entries with NUL\n\n");
        }
        b"mv" => {
            return out.write_all(
                b"
    -v, --[no-]verbose    be verbose
    -n, --[no-]dry-run    dry run
    -f, --[no-]force      force move/rename even if target exists
    -k                    skip move/rename errors
    --[no-]sparse         allow updating entries outside of the sparse-checkout cone

",
            );
        }
        b"prune" => {
            return out.write_all(
                b"
    -n, --[no-]dry-run    do not remove, show only
    -v, --[no-]verbose    report pruned objects
    --[no-]progress       show progress
    --[no-]expire <expiry-date>
                          expire objects older than <time>
    --[no-]exclude-promisor-objects
                          limit traversal to objects outside promisor packfiles

",
            );
        }
        b"rm" => {
            return out.write_all(
                b"
    -n, --[no-]dry-run    dry run
    -q, --[no-]quiet      do not list removed files
    --[no-]cached         only remove from the index
    -f, --[no-]force      override the up-to-date check
    -r                    allow recursive removal
    --[no-]ignore-unmatch exit with a zero status even if nothing matched
    --[no-]sparse         allow updating entries outside of the sparse-checkout cone
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character

",
            );
        }
        _ => (),
    }
    let Some(rows) = table(name) else { return Ok(()) };
    writeln!(out, "\n    -h                              show command options")?;
    // Pull and stash show delegate to existing parsers with a few mode-specific exceptions.
    let (shared, skip): (&str, &[&str]) = match name {
        b"pull" => (
            include_str!("../fetch.options"),
            &[
                "-t",
                "--recurse-submodules",
                "--write-fetch-head",
                "--prefetch",
                "--porcelain",
                "--stdin",
                "--all",
                "--atomic",
                "-P",
                "-u",
                "--filter=<spec>",
                "--refetch",
                "--negotiate-only",
                "--submodule-prefix=<path>",
                "--recurse-submodules-default=<mode>",
                "--write-commit-graph",
                "--auto-maintenance",
                "--auto-gc",
            ],
        ),
        b"stash" => (
            include_str!("../diff_tree/diff.options"),
            &["--cached", "--no-index", "--merge-base", "-p", "-U", "--src-prefix", "-S", "-c"],
        ),
        _ => ("", &[]),
    };
    for row in rows
        .lines()
        .chain(shared.lines().filter(|line| !skip.contains(&line.split([' ', '|', '[']).next().unwrap_or_default())))
    {
        let (flags, description) = row.split_once('|').ok_or(io::ErrorKind::InvalidData)?;
        if flags.len() > 30 {
            writeln!(out, "    {flags}\n                                    {description}")?;
        } else {
            writeln!(out, "    {flags:32}{description}")?;
        }
    }
    Ok(())
}
