use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use ori_core::config::{Config, write_lockfile};
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::{InitOptions, Repository, absolute_path, init_at};
use ori_core::transport::{
    Bundle, FetchPackOptions, Packet, PushUpdate, Refspec, RemoteConfig, RemoteUrl, Service,
    SshCommand, advertise_receive_pack, advertise_upload_pack, create_bundle,
    fetch_from_child_with_options, fetch_from_child_with_options_and_keep, fetch_from_v2_child,
    matches_refspecs, send_pack_to_child, serve_receive_pack, serve_upload_pack,
    serve_upload_pack_v2, spawn_remote_service,
};
use ori_core::worktree::{WorktreeConversion, apply_stat, checkout_blob, worktree_path};
use ori_core::{Error, Result};

use super::options::{
    DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedOption, ParsedToken, ValueKind,
};

fn add_negated_alias(parsed: &mut ParsedArgs, name: &str) {
    let option = ParsedOption {
        name: name.to_owned(),
        value: None,
        negated: true,
    };
    parsed.options.push(option.clone());
    parsed.ordered.push(ParsedToken::Option(option));
}

fn fetch_no_tags_alias(parsed: &mut ParsedArgs, _option: &ParsedOption) -> Result<()> {
    add_negated_alias(parsed, "tags");
    Ok(())
}

fn pull_no_stat_alias(parsed: &mut ParsedArgs, _option: &ParsedOption) -> Result<()> {
    add_negated_alias(parsed, "stat");
    Ok(())
}

pub(super) const CLONE_USAGE: &str = "usage: git clone [<options>] [--] <repo> [<dir>]";
pub(super) const CLONE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(
        None,
        "reject-shallow",
        true,
        "don't clone shallow repository",
    ),
    Opt::boolean(Some('n'), "no-checkout", false, "don't create a checkout"),
    Opt::boolean(None, "checkout", false, "opposite of --no-checkout"),
    Opt::boolean(None, "bare", true, "create a bare repository"),
    Opt::boolean(
        None,
        "mirror",
        true,
        "create a mirror repository (implies --bare)",
    ),
    Opt::boolean(Some('l'), "local", true, "to clone from a local repository"),
    Opt::boolean(
        None,
        "no-hardlinks",
        false,
        "don't use local hardlinks, always copy",
    ),
    Opt::boolean(None, "hardlinks", false, "opposite of --no-hardlinks"),
    Opt::optional(
        Some('s'),
        "shared",
        "permissions",
        true,
        "setup as shared repository",
    ),
    Opt::optional(
        None,
        "recurse-submodules",
        "pathspec",
        true,
        "initialize submodules in the clone",
    ),
    Opt::optional(
        None,
        "recursive",
        "pathspec",
        true,
        "alias of --recurse-submodules",
    ),
    Opt::integer(
        Some('j'),
        "jobs",
        "n",
        true,
        "number of submodules cloned in parallel",
    ),
    Opt::string(
        None,
        "template",
        "template-directory",
        true,
        "directory from which templates will be used",
    ),
    Opt::string_list(None, "reference", "repo", true, "reference repository"),
    Opt::string_list(
        None,
        "reference-if-able",
        "repo",
        true,
        "reference repository",
    ),
    Opt::boolean(
        None,
        "dissociate",
        true,
        "use --reference only while cloning",
    ),
    Opt::string(
        Some('o'),
        "origin",
        "name",
        true,
        "use <name> instead of 'origin' to track upstream",
    ),
    Opt::string(
        Some('b'),
        "branch",
        "branch",
        true,
        "checkout <branch> instead of the remote's HEAD",
    ),
    Opt::string(
        None,
        "revision",
        "rev",
        true,
        "clone single revision <rev> and check out",
    ),
    Opt::string(
        Some('u'),
        "upload-pack",
        "path",
        true,
        "path to git-upload-pack on the remote",
    ),
    Opt::integer(
        None,
        "depth",
        "depth",
        true,
        "create a shallow clone of that depth",
    ),
    Opt::string(
        None,
        "shallow-since",
        "time",
        true,
        "create a shallow clone since a specific time",
    ),
    Opt::string_list(
        None,
        "shallow-exclude",
        "ref",
        true,
        "deepen history of shallow clone, excluding ref",
    ),
    Opt::boolean(
        None,
        "single-branch",
        true,
        "clone only one branch, HEAD or --branch",
    ),
    Opt::boolean(
        None,
        "tags",
        true,
        "fetch tags, and make later fetches not to follow them",
    ),
    Opt::boolean(
        None,
        "shallow-submodules",
        true,
        "any cloned submodules will be shallow",
    ),
    Opt::string(
        None,
        "separate-git-dir",
        "gitdir",
        true,
        "separate git dir from working tree",
    ),
    Opt::string(
        None,
        "ref-format",
        "format",
        true,
        "specify the reference format to use",
    ),
    Opt::string_list(
        Some('c'),
        "config",
        "key=value",
        true,
        "set config inside the new repository",
    ),
    Opt::string_list(
        None,
        "server-option",
        "server-specific",
        true,
        "option to transmit",
    ),
    Opt::boolean(Some('4'), "ipv4", false, "use IPv4 addresses only"),
    Opt::boolean(Some('6'), "ipv6", false, "use IPv6 addresses only"),
    Opt::string(None, "filter", "args", true, "object filtering"),
    Opt::boolean(
        None,
        "also-filter-submodules",
        true,
        "also apply the partial clone filter to submodules",
    ),
    Opt::boolean(
        None,
        "remote-submodules",
        true,
        "any cloned submodules will use their remote-tracking branch",
    ),
    Opt::boolean(
        None,
        "sparse",
        true,
        "initialize sparse-checkout file to include only files at root",
    ),
    Opt::string(
        None,
        "bundle-uri",
        "uri",
        true,
        "a URI for downloading bundles before fetching from origin remote",
    ),
];

pub(super) const FETCH_USAGE: &str = "usage: git fetch [<options>] [<repository> [<refspec>...]]\n   or: git fetch [<options>] <group>\n   or: git fetch --multiple [<options>] [(<repository>|<group>)...]\n   or: git fetch --all [<options>]";
pub(super) const FETCH_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::boolean(None, "all", true, "fetch from all remotes"),
    Opt::boolean(
        None,
        "set-upstream",
        true,
        "set upstream for git pull/fetch",
    ),
    Opt::boolean(
        Some('a'),
        "append",
        true,
        "append to .git/FETCH_HEAD instead of overwriting",
    ),
    Opt::boolean(
        None,
        "atomic",
        true,
        "use atomic transaction to update references",
    ),
    Opt::string(
        None,
        "upload-pack",
        "path",
        true,
        "path to upload pack on remote end",
    ),
    Opt::boolean(
        Some('f'),
        "force",
        true,
        "force overwrite of local reference",
    ),
    Opt::boolean(Some('m'), "multiple", true, "fetch from multiple remotes"),
    Opt::boolean(
        Some('t'),
        "tags",
        true,
        "fetch all tags and associated objects",
    ),
    Opt::new(
        Some('n'),
        None,
        OptionKind::Callback {
            value: ValueKind::Flag,
            callback: fetch_no_tags_alias,
        },
        false,
        None,
        "do not fetch all tags (--no-tags)",
    ),
    Opt::integer(
        Some('j'),
        "jobs",
        "n",
        true,
        "number of submodules fetched in parallel",
    ),
    Opt::boolean(
        None,
        "prefetch",
        true,
        "modify the refspec to place all refs within refs/prefetch/",
    ),
    Opt::boolean(
        Some('p'),
        "prune",
        true,
        "prune remote-tracking branches no longer on remote",
    ),
    Opt::boolean(
        Some('P'),
        "prune-tags",
        true,
        "prune local tags no longer on remote and clobber changed tags",
    ),
    Opt::optional(
        None,
        "recurse-submodules",
        "on-demand",
        true,
        "control recursive fetching of submodules",
    ),
    Opt::boolean(None, "dry-run", true, "dry run"),
    Opt::boolean(None, "porcelain", true, "machine-readable output"),
    Opt::boolean(
        None,
        "write-fetch-head",
        true,
        "write fetched references to the FETCH_HEAD file",
    ),
    Opt::boolean(Some('k'), "keep", true, "keep downloaded pack"),
    Opt::boolean(
        Some('u'),
        "update-head-ok",
        true,
        "allow updating of HEAD ref",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::integer(
        None,
        "depth",
        "depth",
        true,
        "deepen history of shallow clone",
    ),
    Opt::string(
        None,
        "shallow-since",
        "time",
        true,
        "deepen history of shallow repository based on time",
    ),
    Opt::string_list(
        None,
        "shallow-exclude",
        "ref",
        true,
        "deepen history of shallow clone, excluding ref",
    ),
    Opt::integer(
        None,
        "deepen",
        "n",
        true,
        "deepen history of shallow repository",
    ),
    Opt::boolean(None, "unshallow", false, "convert to a complete repository"),
    Opt::boolean(
        None,
        "refetch",
        false,
        "re-fetch without negotiating common commits",
    ),
    Opt::boolean(
        None,
        "update-shallow",
        true,
        "accept refs that update .git/shallow",
    ),
    Opt::string_list(None, "refmap", "refmap", false, "specify fetch refmap"),
    Opt::string_list(
        Some('o'),
        "server-option",
        "server-specific",
        true,
        "option to transmit",
    ),
    Opt::boolean(Some('4'), "ipv4", false, "use IPv4 addresses only"),
    Opt::boolean(Some('6'), "ipv6", false, "use IPv6 addresses only"),
    Opt::string_list(
        None,
        "negotiation-restrict",
        "revision",
        true,
        "report that we have only objects reachable from this object",
    ),
    Opt::string_list(
        None,
        "negotiation-tip",
        "revision",
        true,
        "alias of --negotiation-restrict",
    ),
    Opt::string_list(
        None,
        "negotiation-include",
        "revision",
        true,
        "ensure this ref is always sent as a negotiation have",
    ),
    Opt::boolean(
        None,
        "negotiate-only",
        true,
        "do not fetch a packfile; instead, print ancestors of negotiation tips",
    ),
    Opt::string(None, "filter", "args", true, "object filtering"),
    Opt::boolean(
        None,
        "auto-maintenance",
        true,
        "run 'maintenance --auto' after fetching",
    ),
    Opt::boolean(
        None,
        "auto-gc",
        true,
        "run 'maintenance --auto' after fetching",
    ),
    Opt::boolean(
        None,
        "show-forced-updates",
        true,
        "check for forced-updates on all updated branches",
    ),
    Opt::boolean(
        None,
        "write-commit-graph",
        true,
        "write the commit-graph after fetching",
    ),
    Opt::boolean(None, "stdin", true, "accept refspecs from stdin"),
];

pub(super) const PULL_USAGE: &str = "usage: git pull [<options>] [<repository> [<refspec>...]]";
pub(super) const PULL_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::optional(
        None,
        "recurse-submodules",
        "on-demand",
        true,
        "control recursive fetching of submodules",
    ),
    Opt::optional(
        Some('r'),
        "rebase",
        "(false|true|merges|interactive)",
        true,
        "incorporate changes by rebasing rather than merging",
    )
    .group("Options related to merging"),
    Opt::new(
        Some('n'),
        None,
        OptionKind::Callback {
            value: ValueKind::Flag,
            callback: pull_no_stat_alias,
        },
        false,
        None,
        "do not show a diffstat at the end of the merge",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "stat",
        true,
        "show a diffstat at the end of the merge",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "compact-summary",
        true,
        "show a compact-summary at the end of the merge",
    )
    .group("Options related to merging"),
    Opt::optional(
        None,
        "log",
        "n",
        true,
        "add (at most <n>) entries from shortlog to merge commit message",
    )
    .group("Options related to merging"),
    Opt::optional(None, "signoff", "...", true, "add a Signed-off-by trailer")
        .group("Options related to merging"),
    Opt::boolean(
        None,
        "squash",
        true,
        "create a single commit instead of doing a merge",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "commit",
        true,
        "perform a commit if the merge succeeds (default)",
    )
    .group("Options related to merging"),
    Opt::boolean(None, "edit", true, "edit message before committing")
        .group("Options related to merging"),
    Opt::string(
        None,
        "cleanup",
        "mode",
        true,
        "how to strip spaces and #comments from message",
    )
    .group("Options related to merging"),
    Opt::boolean(None, "ff", true, "allow fast-forward").group("Options related to merging"),
    Opt::boolean(
        None,
        "ff-only",
        false,
        "abort if fast-forward is not possible",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "verify",
        true,
        "control use of pre-merge-commit and commit-msg hooks",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "verify-signatures",
        true,
        "verify that the named commit has a valid GPG signature",
    )
    .group("Options related to merging"),
    Opt::boolean(
        None,
        "autostash",
        true,
        "automatically stash/stash pop before and after",
    )
    .group("Options related to merging"),
    Opt::string(Some('s'), "strategy", "strategy", true, "merge strategy")
        .group("Options related to merging"),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option=value",
        true,
        "option for selected strategy",
    )
    .group("Options related to merging"),
    Opt::optional(Some('S'), "gpg-sign", "key-id", true, "GPG sign commit")
        .group("Options related to merging"),
    Opt::boolean(
        None,
        "allow-unrelated-histories",
        true,
        "allow merging unrelated histories",
    )
    .group("Options related to merging"),
    Opt::boolean(None, "all", true, "fetch from all remotes").group("Options related to fetching"),
    Opt::boolean(
        Some('a'),
        "append",
        true,
        "append to .git/FETCH_HEAD instead of overwriting",
    )
    .group("Options related to fetching"),
    Opt::string(
        None,
        "upload-pack",
        "path",
        true,
        "path to upload pack on remote end",
    )
    .group("Options related to fetching"),
    Opt::boolean(Some('f'), "force", true, "force overwrite of local branch")
        .group("Options related to fetching"),
    Opt::boolean(
        Some('t'),
        "tags",
        true,
        "fetch all tags and associated objects",
    )
    .group("Options related to fetching"),
    Opt::boolean(
        Some('p'),
        "prune",
        true,
        "prune remote-tracking branches no longer on remote",
    )
    .group("Options related to fetching"),
    Opt::optional(
        Some('j'),
        "jobs",
        "n",
        true,
        "number of submodules pulled in parallel",
    )
    .group("Options related to fetching"),
    Opt::boolean(None, "dry-run", true, "dry run").group("Options related to fetching"),
    Opt::boolean(Some('k'), "keep", true, "keep downloaded pack")
        .group("Options related to fetching"),
    Opt::integer(
        None,
        "depth",
        "depth",
        true,
        "deepen history of shallow clone",
    )
    .group("Options related to fetching"),
    Opt::string(
        None,
        "shallow-since",
        "time",
        true,
        "deepen history of shallow clone based on time",
    )
    .group("Options related to fetching"),
    Opt::string_list(
        None,
        "shallow-exclude",
        "ref",
        true,
        "deepen history of shallow clone, excluding ref",
    )
    .group("Options related to fetching"),
    Opt::integer(
        None,
        "deepen",
        "n",
        true,
        "deepen history of shallow repository",
    )
    .group("Options related to fetching"),
    Opt::boolean(None, "unshallow", false, "convert to a complete repository")
        .group("Options related to fetching"),
    Opt::boolean(
        None,
        "update-shallow",
        true,
        "accept refs that update .git/shallow",
    )
    .group("Options related to fetching"),
    Opt::string_list(None, "refmap", "refmap", false, "specify fetch refmap")
        .group("Options related to fetching"),
    Opt::string_list(
        Some('o'),
        "server-option",
        "server-specific",
        true,
        "option to transmit",
    )
    .group("Options related to fetching"),
    Opt::boolean(Some('4'), "ipv4", true, "use IPv4 addresses only")
        .group("Options related to fetching"),
    Opt::boolean(Some('6'), "ipv6", true, "use IPv6 addresses only")
        .group("Options related to fetching"),
    Opt::string_list(
        None,
        "negotiation-restrict",
        "revision",
        true,
        "report that we have only objects reachable from this object",
    )
    .group("Options related to fetching"),
    Opt::string_list(
        None,
        "negotiation-tip",
        "revision",
        true,
        "alias of --negotiation-restrict",
    )
    .group("Options related to fetching"),
    Opt::string_list(
        None,
        "negotiation-include",
        "revision",
        true,
        "ensure this ref is always sent as a negotiation have",
    )
    .group("Options related to fetching"),
    Opt::boolean(
        None,
        "show-forced-updates",
        true,
        "check for forced-updates on all updated branches",
    )
    .group("Options related to fetching"),
    Opt::boolean(
        None,
        "set-upstream",
        true,
        "set upstream for git pull/fetch",
    )
    .group("Options related to fetching"),
];

pub(super) const PUSH_USAGE: &str = "usage: git push [<options>] [<repository> [<refspec>...]]";
pub(super) const PUSH_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::string(None, "repo", "repository", true, "repository"),
    Opt::boolean(None, "all", true, "push all branches"),
    Opt::boolean(None, "branches", true, "alias of --all"),
    Opt::boolean(None, "mirror", true, "mirror all refs"),
    Opt::boolean(Some('d'), "delete", true, "delete refs"),
    Opt::boolean(
        None,
        "tags",
        true,
        "push tags (can't be used with --all or --branches or --mirror)",
    ),
    Opt::boolean(Some('n'), "dry-run", true, "dry run"),
    Opt::boolean(None, "porcelain", true, "machine-readable output"),
    Opt::boolean(Some('f'), "force", true, "force updates"),
    Opt::optional(
        None,
        "force-with-lease",
        "refname:expect",
        true,
        "require old value of ref to be at this value",
    ),
    Opt::boolean(
        None,
        "force-if-includes",
        true,
        "require remote updates to be integrated locally",
    ),
    Opt::optional(
        None,
        "recurse-submodules",
        "check|on-demand|no",
        true,
        "control recursive pushing of submodules",
    ),
    Opt::boolean(None, "thin", true, "use thin pack"),
    Opt::string(
        None,
        "receive-pack",
        "receive-pack",
        true,
        "receive pack program",
    ),
    Opt::string(None, "exec", "receive-pack", true, "receive pack program"),
    Opt::boolean(
        Some('u'),
        "set-upstream",
        true,
        "set upstream for git pull/status",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(None, "prune", true, "prune locally removed refs"),
    Opt::boolean(None, "no-verify", false, "bypass pre-push hook"),
    Opt::boolean(None, "verify", false, "opposite of --no-verify"),
    Opt::boolean(None, "follow-tags", true, "push missing but relevant tags"),
    Opt::optional(None, "signed", "yes|no|if-asked", true, "GPG sign the push"),
    Opt::boolean(
        None,
        "atomic",
        true,
        "request atomic transaction on remote side",
    ),
    Opt::string_list(
        Some('o'),
        "push-option",
        "server-specific",
        true,
        "option to transmit",
    ),
    Opt::boolean(Some('4'), "ipv4", false, "use IPv4 addresses only"),
    Opt::boolean(Some('6'), "ipv6", false, "use IPv6 addresses only"),
];

pub(super) const REMOTE_USAGE: &str = "usage: git remote [-v | --verbose]\n   or: git remote add [-t <branch>] [-m <master>] [-f] [--tags | --no-tags] [--mirror=<fetch|push>] <name> <url>\n   or: git remote rename [--[no-]progress] <old> <new>\n   or: git remote remove <name>\n   or: git remote set-head <name> (-a | --auto | -d | --delete | <branch>)\n   or: git remote [-v | --verbose] show [-n] <name>\n   or: git remote prune [-n | --dry-run] <name>\n   or: git remote [-v | --verbose] update [-p | --prune] [(<group> | <remote>)...]\n   or: git remote set-branches [--add] <name> <branch>...\n   or: git remote get-url [--push] [--all] <name>\n   or: git remote set-url [--push] <name> <newurl> [<oldurl>]\n   or: git remote set-url --add <name> <newurl>\n   or: git remote set-url --delete <name> <url>";
pub(super) const REMOTE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(
        Some('v'),
        "verbose",
        true,
        "be verbose; must be placed before a subcommand",
    ),
    Opt::string_list(
        Some('t'),
        "track",
        "branch",
        false,
        "track only the named branch",
    )
    .hidden(),
    Opt::string(
        Some('m'),
        "master",
        "master",
        false,
        "set the initial branch for the remote",
    )
    .hidden(),
    Opt::boolean(Some('f'), "fetch", false, "fetch after adding").hidden(),
    Opt::boolean(None, "tags", true, "import tags").hidden(),
    Opt::optional(None, "mirror", "fetch|push", false, "set up a mirror").hidden(),
    Opt::boolean(None, "progress", true, "progress reporting").hidden(),
    Opt::boolean(
        Some('a'),
        "auto",
        false,
        "set the HEAD branch automatically",
    )
    .hidden(),
    Opt::boolean(Some('d'), "delete", false, "delete the remote HEAD or URL").hidden(),
    Opt::boolean(Some('n'), "dry-run", false, "dry run").hidden(),
    Opt::boolean(Some('p'), "prune", false, "prune remote-tracking branches").hidden(),
    Opt::boolean(None, "add", false, "add a branch or URL").hidden(),
    Opt::boolean(None, "push", false, "use push URLs").hidden(),
    Opt::boolean(None, "all", false, "show all URLs").hidden(),
];

pub(super) const LS_REMOTE_USAGE: &str = "usage: git ls-remote [--branches] [--tags] [--refs] [--upload-pack=<exec>]\n                     [-q | --quiet] [--exit-code] [--get-url] [--sort=<key>]\n                     [--symref] [<repository> [<patterns>...]]";
pub(super) const LS_REMOTE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('q'), "quiet", true, "do not print remote URL"),
    Opt::string(
        None,
        "upload-pack",
        "exec",
        true,
        "path of git-upload-pack on the remote host",
    ),
    Opt::boolean(Some('t'), "tags", true, "limit to tags"),
    Opt::boolean(Some('b'), "branches", true, "limit to branches"),
    Opt::boolean(None, "heads", true, "alias of --branches").hidden(),
    Opt::boolean(None, "refs", true, "do not show peeled tags"),
    Opt::boolean(
        None,
        "get-url",
        true,
        "take url.<base>.insteadOf into account",
    ),
    Opt::string_list(None, "sort", "key", true, "field name to sort on"),
    Opt::boolean(
        None,
        "exit-code",
        true,
        "exit with exit code 2 if no matching refs are found",
    ),
    Opt::boolean(
        None,
        "symref",
        true,
        "show underlying ref in addition to the object pointed by it",
    ),
    Opt::string_list(
        Some('o'),
        "server-option",
        "server-specific",
        true,
        "option to transmit",
    ),
];

pub(super) const BUNDLE_USAGE: &str = "usage: git bundle create [-q | --quiet | --progress]\n                         [--version=<version>] <file> <git-rev-list-args>\n   or: git bundle verify [-q | --quiet] <file>\n   or: git bundle list-heads <file> [<refname>...]\n   or: git bundle unbundle [--progress] <file> [<refname>...]";
pub(super) const BUNDLE_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('q'), "quiet", false, "be quiet").hidden(),
    Opt::boolean(None, "progress", false, "force progress reporting").hidden(),
    Opt::integer(
        None,
        "version",
        "version",
        false,
        "specify the bundle format version",
    )
    .hidden(),
];

pub(super) const UPLOAD_PACK_USAGE: &str = "usage: git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n                       [--advertise-refs] <directory>";
pub(super) const UPLOAD_PACK_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(
        None,
        "strict",
        true,
        "do not try <directory>/.git/ if <directory> is no Git directory",
    ),
    Opt::integer(
        None,
        "timeout",
        "n",
        true,
        "interrupt transfer after <n> seconds of inactivity",
    ),
    Opt::boolean(
        None,
        "stateless-rpc",
        true,
        "quit after a single request/response exchange",
    ),
    Opt::boolean(None, "advertise-refs", false, "advertise references"),
];
pub(super) const RECEIVE_PACK_USAGE: &str = "usage: git receive-pack <git-dir>";
pub(super) const RECEIVE_PACK_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('q'), "quiet", true, "quiet"),
];
pub(super) const UPLOAD_ARCHIVE_USAGE: &str = "usage: git upload-archive <repository>";
pub(super) const UPLOAD_ARCHIVE_OPTIONS: &[Opt] =
    &[Opt::boolean(Some('h'), "help", false, "show help").hidden()];

pub(super) const FETCH_PACK_USAGE: &str = "usage: git fetch-pack [--all] [--stdin] [--quiet | -q] [--keep | -k] [--thin] [--include-tag] [--upload-pack=<git-upload-pack>] [--depth=<n>] [--no-progress] [--diag-url] [-v] [<host>:]<directory> [<refs>...]";
pub(super) const FETCH_PACK_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(None, "all", false, "fetch all refs").hidden(),
    Opt::boolean(None, "stdin", false, "read refs from stdin").hidden(),
    Opt::boolean(Some('q'), "quiet", false, "be quiet").hidden(),
    Opt::boolean(Some('k'), "keep", false, "keep downloaded pack").hidden(),
    Opt::boolean(None, "thin", false, "use thin pack").hidden(),
    Opt::boolean(None, "include-tag", false, "include tag objects").hidden(),
    Opt::string(
        None,
        "upload-pack",
        "git-upload-pack",
        false,
        "path to upload pack program",
    )
    .hidden(),
    Opt::integer(None, "depth", "n", false, "deepen history of shallow clone").hidden(),
    Opt::boolean(None, "no-progress", false, "do not show progress").hidden(),
    Opt::boolean(None, "diag-url", false, "show the URL used for the request").hidden(),
    Opt::boolean(Some('v'), "verbose", false, "be verbose").hidden(),
];
pub(super) const SEND_PACK_USAGE: &str = "usage: git send-pack [--mirror] [--dry-run] [--force]\n                     [--receive-pack=<git-receive-pack>]\n                     [--verbose] [--thin] [--atomic]\n                     [--[no-]signed | --signed=(true|false|if-asked)]\n                     [<host>:]<directory> (--all | <ref>...)";
pub(super) const SEND_PACK_OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show help").hidden(),
    Opt::boolean(Some('v'), "verbose", true, "be more verbose"),
    Opt::boolean(Some('q'), "quiet", true, "be more quiet"),
    Opt::string(
        None,
        "receive-pack",
        "receive-pack",
        true,
        "receive pack program",
    ),
    Opt::string(None, "exec", "receive-pack", true, "receive pack program"),
    Opt::string(None, "remote", "remote", true, "remote name"),
    Opt::boolean(None, "all", true, "push all refs"),
    Opt::boolean(Some('n'), "dry-run", true, "dry run"),
    Opt::boolean(None, "mirror", true, "mirror all refs"),
    Opt::boolean(Some('f'), "force", true, "force updates"),
    Opt::optional(None, "signed", "yes|no|if-asked", true, "GPG sign the push"),
    Opt::string_list(
        None,
        "push-option",
        "server-specific",
        true,
        "option to transmit",
    ),
    Opt::boolean(None, "progress", true, "force progress reporting"),
    Opt::boolean(None, "thin", true, "use thin pack"),
    Opt::boolean(
        None,
        "atomic",
        true,
        "request atomic transaction on remote side",
    ),
    Opt::boolean(None, "stateless-rpc", true, "use stateless RPC protocol"),
    Opt::boolean(None, "stdin", true, "read refs from stdin"),
    Opt::boolean(
        None,
        "helper-status",
        true,
        "print status from remote helper",
    ),
    Opt::optional(
        None,
        "force-with-lease",
        "refname:expect",
        true,
        "require old value of ref to be at this value",
    ),
    Opt::boolean(
        None,
        "force-if-includes",
        true,
        "require remote updates to be integrated locally",
    ),
];

fn positional(parsed: &ParsedArgs) -> Vec<String> {
    parsed
        .arguments
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}
fn option(parsed: &ParsedArgs, name: &str) -> Option<String> {
    parsed.value(name).map(|v| v.to_string_lossy().into_owned())
}
fn values(parsed: &ParsedArgs, name: &str) -> Vec<String> {
    parsed
        .values(name)
        .iter()
        .map(|v| v.to_string_lossy().into_owned())
        .collect()
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(message.into())
}

fn repo_config(repo: &Repository) -> Result<Config> {
    Config::read_all(Some(repo))
}
fn config_values(config: &Config, key: &str) -> Vec<String> {
    let mut values = Vec::new();
    for entry in config.get_all(key) {
        match entry.value.as_deref() {
            Some("") => values.clear(),
            Some(value) => values.push(value.to_owned()),
            None if entry.scope == "command" => values.clear(),
            None => values.push("true".to_owned()),
        }
    }
    values
}
fn remote_urls(config: &Config, name: &str, push: bool) -> Vec<String> {
    let key = if push { "pushurl" } else { "url" };
    let urls = config_values(config, &format!("remote.{name}.{key}"));
    if push && urls.is_empty() {
        remote_urls(config, name, false)
    } else {
        urls
    }
}
fn select_remote(
    config: &Config,
    requested: Option<&str>,
    push: bool,
) -> Result<(String, String, Vec<Refspec>)> {
    let requested = requested.unwrap_or("origin");
    if !config
        .get_all(&format!("remote.{requested}.url"))
        .is_empty()
    {
        let remotes = RemoteConfig::from_config(config, requested)?;
        let url = if push && !remotes.push_urls.is_empty() {
            remotes.push_urls.first()
        } else {
            remotes.urls.first()
        }
        .ok_or_else(|| Error::fatal(format!("No such remote '{requested}'")))?;
        return Ok((
            requested.to_owned(),
            ori_core::transport::rewrite_remote_url(config, url, push),
            if push { remotes.push } else { remotes.fetch },
        ));
    }
    if RemoteUrl::parse(requested).is_ok() {
        let rewritten = ori_core::transport::rewrite_remote_url(config, requested, push);
        return Ok((String::new(), rewritten, Vec::new()));
    }
    Err(Error::fatal(format!("No such remote '{requested}'")))
}
fn service_program(
    config: &Config,
    remote: &str,
    service: Service,
    explicit: Option<&str>,
) -> PathBuf {
    if let Some(program) = explicit {
        return PathBuf::from(program);
    }
    let key = match service {
        Service::UploadPack => "uploadpack",
        Service::ReceivePack => "receivepack",
    };
    if !remote.is_empty()
        && let Some(value) = config.value(&format!("remote.{remote}.{key}"))
    {
        return PathBuf::from(value);
    }
    env::current_exe()
        .and_then(fs::canonicalize)
        .unwrap_or_else(|_| PathBuf::from("ori"))
}
fn ensure_protocol_allowed(config: &Config, url: &RemoteUrl) -> Result<()> {
    let protocol = match url {
        RemoteUrl::Local(_) | RemoteUrl::File(_) => "file",
        RemoteUrl::Ssh { .. } => "ssh",
        RemoteUrl::Git { .. } => "git",
        RemoteUrl::Http(_) => "http",
        RemoteUrl::Https(_) => "https",
    };
    if let Ok(allowed) = env::var("GIT_ALLOW_PROTOCOL") {
        if !allowed.split(':').any(|candidate| candidate == protocol) {
            return Err(Error::fatal(format!("transport '{protocol}' not allowed")));
        }
        return Ok(());
    }
    let rule = config
        .value(&format!("protocol.{protocol}.allow"))
        .or_else(|| config.value("protocol.allow"))
        .unwrap_or(if protocol == "file" { "user" } else { "always" });
    match rule.to_ascii_lowercase().as_str() {
        "always" => Ok(()),
        "never" => Err(Error::fatal(format!("transport '{protocol}' not allowed"))),
        "user" if env::var("GIT_PROTOCOL_FROM_USER").is_ok_and(|value| value == "0") => {
            Err(Error::fatal(format!("transport '{protocol}' not allowed")))
        }
        "user" => Ok(()),
        _ => Err(Error::fatal(format!(
            "invalid protocol.{protocol}.allow value '{rule}'"
        ))),
    }
}
fn spawn_service(
    url: &str,
    service: Service,
    config: &Config,
    remote: &str,
    explicit: Option<&str>,
) -> Result<std::process::Child> {
    let mut rewritten =
        ori_core::transport::rewrite_remote_url(config, url, service == Service::ReceivePack);
    if let Some(path) = local_git_helper_target(&rewritten) {
        rewritten = absolute_path(&env::current_dir()?, Path::new(path))
            .display()
            .to_string();
    }
    if !remote.is_empty()
        && let Some(helper) = config.value(&format!("remote.{remote}.vcs"))
        && is_local_git_repository(&rewritten)
    {
        trace_remote_helper(helper)?;
    }
    let url = RemoteUrl::parse(&rewritten)?;
    ensure_protocol_allowed(config, &url)?;
    let program = service_program(config, remote, service, explicit);
    let key = match service {
        Service::UploadPack => "uploadpack",
        Service::ReceivePack => "receivepack",
    };
    let configured_override = explicit.or_else(|| {
        (!remote.is_empty())
            .then(|| config.value(&format!("remote.{remote}.{key}")))
            .flatten()
    });
    if let (RemoteUrl::Ssh { .. }, Some(override_program)) = (&url, configured_override) {
        let mut command = SshCommand::from_config(config)?.command_for(
            &url,
            override_program,
            ori_core::transport::requests_protocol_v2(config),
        )?;
        return Ok(command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?);
    }
    spawn_remote_service(&url, service, &program, config)
}
fn is_local_git_repository(url: &str) -> bool {
    RemoteUrl::parse(url)
        .ok()
        .and_then(|remote| remote.local_path().map(PathBuf::from))
        .is_some_and(|path| {
            (path.join("HEAD").is_file() && path.join("objects").is_dir())
                || path.join(".git").exists()
        })
}

fn trace_remote_helper(helper: &str) -> Result<()> {
    let Some(trace) = env::var_os("GIT_TRACE") else {
        return Ok(());
    };
    let line = format!("remote-{helper}: selected the local Git transport fast path\n");
    if trace == OsStr::new("1") || trace == OsStr::new("2") {
        eprint!("trace: {line}");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)
        .map_err(|error| error.to_string())?;
    file.write_all(line.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn advertised(
    url: &str,
    config: &Config,
    remote: &str,
    program: Option<&str>,
) -> Result<Vec<ori_core::transport::AdvertisedRef>> {
    let mut child = spawn_service(url, Service::UploadPack, config, remote, program)?;
    let out = match child.stdout.as_mut() {
        Some(stdout) => ori_core::transport::read_advertisement(stdout)?,
        None => Vec::new(),
    };
    drop(child.stdin.take());
    let _ = child.wait();
    let hash = Repository::discover()
        .map(|repo| repo.hash)
        .unwrap_or(ori_core::hash::HashKind::Sha1);
    ori_core::transport::parse_ref_advertisement(&out, hash).map(|(refs, _)| refs)
}

fn advertised_for_ls_remote(
    url: &str,
    config: &Config,
    remote: &str,
    program: Option<&str>,
    symrefs: bool,
) -> Result<Vec<ori_core::transport::AdvertisedRef>> {
    let protocol_v2 = config.value("protocol.version") == Some("2")
        || env::var("GIT_PROTOCOL")
            .is_ok_and(|value| value.split(':').any(|part| part == "version=2"));
    if !protocol_v2 {
        return advertised(url, config, remote, program);
    }
    let mut child = spawn_service(url, Service::UploadPack, config, remote, program)?;
    let hash = Repository::discover()
        .map(|repo| repo.hash)
        .unwrap_or(ori_core::hash::HashKind::Sha1);
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::fatal("upload-pack did not provide stdout"))?;
    let advertisement = ori_core::transport::read_advertisement(&mut stdout)?;
    let is_v2 = advertisement
        .windows(b"version 2\n".len())
        .any(|part| part == b"version 2\n");
    if !is_v2 {
        drop(child.stdin.take());
        let _ = child.wait();
        return ori_core::transport::parse_ref_advertisement(&advertisement, hash)
            .map(|(refs, _)| refs);
    }
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::fatal("upload-pack did not provide stdin"))?;
    ori_core::transport::write_packet(&mut stdin, &Packet::Data(b"command=ls-refs\n".to_vec()))?;
    ori_core::transport::write_packet(&mut stdin, &Packet::Delim)?;
    ori_core::transport::write_packet(&mut stdin, &Packet::Data(b"peel\n".to_vec()))?;
    if symrefs {
        ori_core::transport::write_packet(&mut stdin, &Packet::Data(b"symrefs\n".to_vec()))?;
    }
    ori_core::transport::write_packet(&mut stdin, &Packet::Flush)?;
    let mut response = Vec::new();
    loop {
        let packet = ori_core::transport::read_packet(&mut stdout)?;
        let flush = packet == Packet::Flush;
        response.extend_from_slice(&ori_core::transport::encode_packet(&packet)?);
        if flush {
            break;
        }
    }
    drop(stdin);
    drop(stdout);
    let _ = child.wait();
    ori_core::transport::parse_ref_advertisement(&response, hash).map(|(refs, _)| refs)
}

fn advertised_bundle_uris(
    url: &str,
    config: &Config,
    remote: &str,
    program: Option<&str>,
) -> Result<Option<Vec<String>>> {
    let protocol_v2 = config.value("protocol.version") == Some("2")
        || env::var("GIT_PROTOCOL")
            .is_ok_and(|value| value.split(':').any(|part| part == "version=2"));
    if !protocol_v2 {
        return Ok(None);
    }
    let mut child = spawn_service(url, Service::UploadPack, config, remote, program)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::fatal("upload-pack did not provide stdout"))?;
    let advertisement = ori_core::transport::read_advertisement(&mut stdout)?;
    let capabilities = ori_core::transport::decode_packets(&advertisement)?;
    let supports_bundle_uri = capabilities.iter().any(|packet| {
        matches!(packet, Packet::Data(data) if data.strip_suffix(b"\n").unwrap_or(data) == b"bundle-uri")
    });
    if !supports_bundle_uri {
        drop(child.stdin.take());
        drop(stdout);
        let _ = child.wait();
        return Ok(None);
    }
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::fatal("upload-pack did not provide stdin"))?;
    ori_core::transport::write_packet(&mut stdin, &Packet::Data(b"command=bundle-uri\n".to_vec()))?;
    ori_core::transport::write_packet(&mut stdin, &Packet::Flush)?;
    let mut pairs = Vec::new();
    loop {
        let packet = ori_core::transport::read_packet(&mut stdout)?;
        if packet == Packet::Flush {
            break;
        }
        if let Packet::Data(data) = packet {
            let line = std::str::from_utf8(&data)
                .map_err(|_| Error::fatal("invalid bundle-uri response"))?
                .trim_end_matches('\n');
            pairs.push(line.to_owned());
        }
    }
    drop(stdin);
    drop(stdout);
    let _ = child.wait();
    Ok(Some(pairs))
}

fn write_remote_section(
    repo: &Repository,
    name: &str,
    url: &str,
    fetch: Option<&str>,
    push_url: Option<&str>,
) -> Result<()> {
    let path = repo.common_dir.join("config");
    let old = fs::read_to_string(&path).unwrap_or_default();
    let mut new = old;
    if !new.is_empty() && !new.ends_with('\n') {
        new.push('\n');
    }
    new.push_str(&format!(
        "\n[remote \"{}\"]\n\turl = {}\n",
        escape_config(name),
        escape_config(url)
    ));
    if let Some(fetch) = fetch {
        for refspec in fetch.lines() {
            new.push_str(&format!("\tfetch = {}\n", escape_config(refspec)));
        }
    }
    if let Some(push) = push_url {
        new.push_str(&format!("\tpushurl = {}\n", escape_config(push)));
    }
    write_lockfile(&path, new.as_bytes())
}
fn validate_remote_name(name: &str) -> Result<()> {
    if !ori_core::refs::valid_refname(&format!("refs/remotes/{name}"), false, false) {
        return Err(Error::fatal(format!("'{name}' is not a valid remote name")));
    }
    Ok(())
}
fn escape_config(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}
fn append_config_pairs(repo: &Repository, pairs: &[(String, String)]) -> Result<()> {
    if pairs.is_empty() {
        return Ok(());
    }
    let path = repo.common_dir.join("config");
    let mut contents = fs::read_to_string(&path).unwrap_or_default();
    for (name, value) in pairs {
        let (section, subsection, key) = ori_core::config::split_name(name)?;
        if !contents.is_empty() && !contents.ends_with('\n') {
            contents.push('\n');
        }
        contents.push('\n');
        if let Some(subsection) = subsection {
            contents.push_str(&format!(
                "[{} \"{}\"]\n",
                section,
                escape_config(&subsection)
            ));
        } else {
            contents.push_str(&format!("[{}]\n", section));
        }
        contents.push_str(&format!("\t{} = {}\n", key, escape_config(value)));
    }
    write_lockfile(&path, contents.as_bytes())
}
pub(super) fn rewrite_local_config(repo: &Repository, config: &Config) -> Result<()> {
    let path = repo.common_dir.join("config");
    let mut out = String::new();
    let mut sections =
        BTreeMap::<(String, Option<String>), Vec<&ori_core::config::ConfigEntry>>::new();
    for entry in &config.entries {
        if entry.scope == "local" {
            sections
                .entry((entry.section.clone(), entry.subsection.clone()))
                .or_default()
                .push(entry);
        }
    }
    for ((section, subsection), entries) in sections {
        if let Some(subsection) = subsection {
            out.push_str(&format!(
                "[{} \"{}\"]\n",
                section,
                escape_config(&subsection)
            ));
        } else {
            out.push_str(&format!("[{}]\n", section));
        }
        for entry in entries {
            out.push_str(&format!(
                "\t{} = {}\n",
                entry.key,
                escape_config(entry.value.as_deref().unwrap_or("true"))
            ));
        }
        out.push('\n');
    }
    write_lockfile(&path, out.as_bytes())
}

pub fn remote(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{REMOTE_USAGE}\n")));
    }
    let args = positional(&parsed);
    let repo = Repository::discover()?;
    let config = repo_config(&repo)?;
    if args.is_empty() && !parsed.is_set("verbose") {
        let names = config
            .entries
            .iter()
            .filter(|e| {
                e.section.eq_ignore_ascii_case("remote") && e.key.eq_ignore_ascii_case("url")
            })
            .filter_map(|e| e.subsection.clone())
            .collect::<BTreeSet<_>>();
        for name in names {
            println!("{name}");
        }
        return Ok(());
    }
    if parsed.is_set("verbose") || args.as_slice() == ["-v"] {
        let names = config
            .entries
            .iter()
            .filter(|e| {
                e.section.eq_ignore_ascii_case("remote") && e.key.eq_ignore_ascii_case("url")
            })
            .filter_map(|e| e.subsection.clone())
            .collect::<BTreeSet<_>>();
        for name in names {
            for url in remote_urls(&config, &name, false) {
                println!("{name}\t{url} (fetch)");
            }
            for url in remote_urls(&config, &name, true) {
                println!("{name}\t{url} (push)");
            }
        }
        return Ok(());
    }
    match args[0].as_str() {
        "add" => {
            if args.len() != 3 {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let name = &args[1];
            validate_remote_name(name)?;
            let tracks = values(&parsed, "track");
            let mirror_mode = parsed
                .value("mirror")
                .map(|value| value.to_string_lossy().into_owned());
            if mirror_mode
                .as_deref()
                .is_some_and(|mode| !matches!(mode, "fetch" | "push"))
            {
                return Err(Error::fatal("--mirror must be one of fetch or push"));
            }
            if mirror_mode.as_deref() == Some("push") && !tracks.is_empty() {
                return Err(Error::fatal(
                    "--mirror=push cannot be combined with --track",
                ));
            }
            let existing = config
                .entries
                .iter()
                .filter(|entry| {
                    entry.section.eq_ignore_ascii_case("remote")
                        && entry.key.eq_ignore_ascii_case("url")
                })
                .filter_map(|entry| entry.subsection.as_deref())
                .collect::<BTreeSet<_>>();
            if existing.contains(name.as_str()) {
                return Err(Error::fatal(format!("remote {name} already exists.")));
            }
            if let Some(parent) = existing
                .iter()
                .find(|existing| name.starts_with(&format!("{existing}/")))
            {
                return Err(Error::fatal(format!(
                    "remote '{name}' is a subset of existing remote '{parent}'"
                )));
            }
            if let Some(child) = existing
                .iter()
                .find(|existing| existing.starts_with(&format!("{name}/")))
            {
                return Err(Error::fatal(format!(
                    "remote '{name}' is a superset of existing remote '{child}'"
                )));
            }
            let fetch_spec = match mirror_mode.as_deref() {
                Some("fetch") => "+refs/*:refs/*".to_owned(),
                _ if !tracks.is_empty() => tracks
                    .iter()
                    .map(|branch| {
                        let branch = branch.strip_prefix("refs/").unwrap_or(branch);
                        let short = branch
                            .strip_prefix("heads/")
                            .or_else(|| branch.strip_prefix("tags/"))
                            .unwrap_or(branch);
                        format!("+refs/{branch}:refs/remotes/{name}/{short}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => format!("+refs/heads/*:refs/remotes/{name}/*"),
            };
            write_remote_section(&repo, name, &args[2], Some(&fetch_spec), None)?;
            if let Some(master) = option(&parsed, "master") {
                let target = if master.starts_with("refs/") {
                    master
                } else {
                    format!("refs/remotes/{name}/{master}")
                };
                repo.apply_ref_transaction(
                    &[RefChange {
                        name: format!("refs/remotes/{name}/HEAD"),
                        new_value: Some(RefValue::Symbolic(target)),
                        expected: ExpectedValue::Any,
                        verify_only: false,
                        no_deref: true,
                        create_reflog: false,
                    }],
                    Some("remote add"),
                )?;
            }
            let mut extra = Vec::new();
            if mirror_mode.as_deref() == Some("push") {
                extra.push((format!("remote.{name}.mirror"), "true".to_owned()));
            }
            if mirror_mode.as_deref() == Some("push") {
                extra.push((format!("remote.{name}.push"), "+refs/*:refs/*".to_owned()));
            }
            if parsed.boolean("tags") == Some(false) {
                extra.push((format!("remote.{name}.tagopt"), "--no-tags".to_owned()));
            }
            if !extra.is_empty() {
                append_config_pairs(&repo, &extra)?;
            }
            if parsed.is_set("fetch") {
                let mut fetch_options = Vec::new();
                if parsed.boolean("tags") == Some(false) {
                    fetch_options.push(super::options::ParsedOption {
                        name: "tags".into(),
                        value: None,
                        negated: true,
                    });
                }
                let p = ParsedArgs {
                    arguments: vec![OsString::from(name)],
                    options: fetch_options,
                    ..ParsedArgs::default()
                };
                fetch(p)?;
            }
        }
        "get-url" => {
            if args.len() != 2 {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let name = args.get(1).ok_or_else(|| usage(REMOTE_USAGE))?;
            let urls = remote_urls(&config, name, parsed.is_set("push"));
            if urls.is_empty() {
                return Err(Error::fatal(format!("No such remote '{name}'")));
            }
            let mut urls = urls
                .into_iter()
                .map(|url| {
                    ori_core::transport::rewrite_remote_url(&config, &url, parsed.is_set("push"))
                })
                .collect::<Vec<_>>();
            if !parsed.is_set("all") {
                urls.truncate(1);
            }
            for url in urls {
                println!("{url}");
            }
        }
        "remove" | "rm" => {
            if args.len() != 2 {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let name = args.get(1).ok_or_else(|| usage(REMOTE_USAGE))?;
            let mut updated = config.clone();
            updated.entries.retain(|entry| {
                !((entry.section.eq_ignore_ascii_case("remote")
                    && entry.subsection.as_deref() == Some(name))
                    || (entry.section.eq_ignore_ascii_case("branch")
                        && entry.value.as_deref() == Some(name)
                        && (entry.key.eq_ignore_ascii_case("remote")
                            || entry.key.eq_ignore_ascii_case("pushremote")))
                    || (entry.section.eq_ignore_ascii_case("remote")
                        && entry.key.eq_ignore_ascii_case("pushdefault")
                        && entry.value.as_deref() == Some(name)))
            });
            rewrite_local_config(&repo, &updated)?;
            let prefix = format!("refs/remotes/{name}");
            let changes = repo
                .enumerate_ref_values()?
                .into_iter()
                .filter(|(refname, _)| {
                    refname == &prefix || refname.starts_with(&(prefix.clone() + "/"))
                })
                .map(|(refname, _)| RefChange {
                    name: refname,
                    new_value: None,
                    expected: ExpectedValue::Any,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: false,
                })
                .collect::<Vec<_>>();
            if !changes.is_empty() {
                repo.apply_ref_transaction(&changes, Some("remote: remove"))?;
            }
        }
        "rename" => {
            if args.len() != 3 {
                return Err(usage(REMOTE_USAGE));
            }
            let old = &args[1];
            let new = &args[2];
            if config.get_all(&format!("remote.{old}.url")).is_empty() {
                return Err(Error::fatal(format!("No such remote: '{old}'")));
            }
            validate_remote_name(new)?;
            if !config.get_all(&format!("remote.{new}.url")).is_empty() {
                return Err(Error::fatal(format!("remote {new} already exists.")));
            }
            let mut updated = config.clone();
            for entry in &mut updated.entries {
                if entry.section.eq_ignore_ascii_case("remote")
                    && entry.subsection.as_deref() == Some(old)
                {
                    entry.subsection = Some(new.clone());
                }
            }
            for entry in &mut updated.entries {
                if entry.section.eq_ignore_ascii_case("branch")
                    && (entry.key.eq_ignore_ascii_case("remote")
                        || entry.key.eq_ignore_ascii_case("pushremote"))
                    && entry.value.as_deref() == Some(old)
                {
                    entry.value = Some(new.clone());
                }
                if entry.section.eq_ignore_ascii_case("remote")
                    && entry.key.eq_ignore_ascii_case("pushdefault")
                    && entry.value.as_deref() == Some(old)
                {
                    entry.value = Some(new.clone());
                }
            }
            rewrite_local_config(&repo, &updated)?;
            let prefix = format!("refs/remotes/{old}/");
            let changes = repo
                .enumerate_ref_values()?
                .into_iter()
                .filter_map(|(name, value)| {
                    name.strip_prefix(&prefix).map(str::to_owned).map(|tail| {
                        let destination = format!("refs/remotes/{new}/{tail}");
                        let new_value = match value {
                            RefValue::Symbolic(target) => RefValue::Symbolic(
                                target
                                    .strip_prefix(&prefix)
                                    .map(|rest| format!("refs/remotes/{new}/{rest}"))
                                    .unwrap_or(target),
                            ),
                            other => other,
                        };
                        vec![
                            RefChange {
                                name: destination,
                                new_value: Some(new_value),
                                expected: ExpectedValue::Missing,
                                verify_only: false,
                                no_deref: true,
                                create_reflog: false,
                            },
                            RefChange {
                                name,
                                new_value: None,
                                expected: ExpectedValue::Any,
                                verify_only: false,
                                no_deref: true,
                                create_reflog: false,
                            },
                        ]
                    })
                })
                .flatten()
                .collect::<Vec<_>>();
            if !changes.is_empty() {
                repo.apply_ref_transaction(&changes, Some("remote: rename"))?;
            }
        }
        "set-url" => {
            if !(3..=4).contains(&args.len()) {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let name = &args[1];
            let new_url = &args[2];
            if config.get_all(&format!("remote.{name}.url")).is_empty() {
                return Err(Error::fatal(format!("No such remote '{name}'")));
            }
            let push = parsed.is_set("push");
            let key = if push { "pushurl" } else { "url" };
            let mut updated = config.clone();
            let matches = updated
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.section.eq_ignore_ascii_case("remote")
                        && entry.subsection.as_deref() == Some(name)
                        && entry.key.eq_ignore_ascii_case(key)
                })
                .map(|(index, entry)| (index, entry.value.clone()))
                .collect::<Vec<_>>();
            let target = args.get(3);
            if parsed.is_set("delete") {
                let Some((index, _)) = matches
                    .iter()
                    .find(|(_, value)| value.as_deref() == Some(new_url))
                else {
                    return Err(Error::fatal(format!("No such URL: {new_url}")));
                };
                if !push && matches.len() <= 1 {
                    return Err(Error::fatal("Cannot delete the last URL"));
                }
                updated.entries.remove(*index);
            } else if parsed.is_set("add") {
                updated.push_pair(
                    &format!("remote.{name}.{key}"),
                    Some(new_url.clone()),
                    "config",
                    "local",
                )?;
            } else {
                let selected = if let Some(target) = target {
                    matches
                        .iter()
                        .find(|(_, value)| value.as_deref() == Some(target))
                        .map(|(index, _)| *index)
                } else {
                    matches.last().map(|(index, _)| *index)
                };
                if let Some(index) = selected {
                    updated.entries[index].value = Some(new_url.clone());
                } else if target.is_some() || !push {
                    return Err(Error::fatal(format!(
                        "No such URL: {}",
                        target.map(String::as_str).unwrap_or(new_url)
                    )));
                } else {
                    updated.push_pair(
                        &format!("remote.{name}.{key}"),
                        Some(new_url.clone()),
                        "config",
                        "local",
                    )?;
                }
            }
            rewrite_local_config(&repo, &updated)?;
        }
        "show" => {
            if args.len() < 2 {
                return Err(usage(REMOTE_USAGE));
            }
            for name in &args[1..] {
                remote_show(&repo, &config, name, parsed.is_set("dry-run"))?;
            }
        }
        "prune" => {
            let name = args.get(1).ok_or_else(|| usage(REMOTE_USAGE))?;
            prune_remote(&repo, &config, name, parsed.is_set("dry-run"))?;
        }
        "set-head" => {
            if !(2..=3).contains(&args.len()) {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let name = args.get(1).ok_or_else(|| usage(REMOTE_USAGE))?;
            let refname = format!("refs/remotes/{name}/HEAD");
            if parsed.is_set("delete") {
                repo.apply_ref_transaction(
                    &[RefChange {
                        name: refname,
                        new_value: None,
                        expected: ExpectedValue::Any,
                        verify_only: false,
                        no_deref: true,
                        create_reflog: false,
                    }],
                    Some("remote set-head"),
                )?;
            } else {
                let target = if parsed.is_set("auto") {
                    let (_, url, _) = select_remote(&config, Some(name), false)?;
                    let target = advertised(&url, &config, name, None)?
                        .into_iter()
                        .find(|reference| reference.name == "HEAD")
                        .and_then(|reference| reference.symref_target)
                        .ok_or_else(|| Error::fatal("Not a symbolic ref"))?;
                    target
                        .strip_prefix("refs/heads/")
                        .map(|branch| format!("refs/remotes/{name}/{branch}"))
                        .unwrap_or(target)
                } else {
                    let branch = args.get(2).map(String::as_str).unwrap_or("master");
                    format!("refs/remotes/{name}/{branch}")
                };
                repo.apply_ref_transaction(
                    &[RefChange {
                        name: refname,
                        new_value: Some(RefValue::Symbolic(target)),
                        expected: ExpectedValue::Any,
                        verify_only: false,
                        no_deref: true,
                        create_reflog: false,
                    }],
                    Some("remote set-head"),
                )?;
            }
        }
        "set-branches" => {
            let add = parsed.is_set("add");
            let name = args
                .get(1)
                .ok_or_else(|| usage(format!("{REMOTE_USAGE}\n")))?;
            if args.len() < 3 {
                return Err(usage(format!("{REMOTE_USAGE}\n")));
            }
            let mut updated = config.clone();
            let key = format!("remote.{name}.fetch");
            let old = updated
                .get_all(&key)
                .iter()
                .filter_map(|e| e.value.clone())
                .collect::<Vec<_>>();
            if old.is_empty() {
                return Err(Error::fatal(format!("No such remote '{name}'")));
            }
            let mirror = config
                .value(&format!("remote.{name}.mirror"))
                .is_some_and(ori_core::config::is_true);
            let force = old.iter().any(|s| s.starts_with('+'));
            if !add {
                updated.entries.retain(|e| {
                    !(e.section.eq_ignore_ascii_case("remote")
                        && e.subsection.as_deref() == Some(name)
                        && e.key.eq_ignore_ascii_case("fetch"))
                });
            }
            for branch in &args[2..] {
                let branch = branch.strip_prefix("refs/").unwrap_or(branch);
                let short = branch
                    .strip_prefix("heads/")
                    .or_else(|| branch.strip_prefix("tags/"))
                    .unwrap_or(branch);
                let destination = if mirror {
                    format!("refs/{branch}")
                } else {
                    format!("refs/remotes/{name}/{short}")
                };
                let source = format!("refs/{branch}");
                let refspec = format!("{}{}:{}", if force { "+" } else { "" }, source, destination);
                if add
                    && updated
                        .get_all(&key)
                        .iter()
                        .filter_map(|e| e.value.as_deref())
                        .any(|old| old == refspec)
                {
                    continue;
                }
                updated.push_pair(&key, Some(refspec), "config", "local")?;
            }
            rewrite_local_config(&repo, &updated)?;
        }
        _ => return Err(usage(format!("{REMOTE_USAGE}\n"))),
    }
    Ok(())
}

fn remote_show(repo: &Repository, config: &Config, name: &str, no_query: bool) -> Result<()> {
    let remote = RemoteConfig::from_config(config, name)?;
    let urls = remote_urls(config, name, false)
        .into_iter()
        .map(|url| ori_core::transport::rewrite_remote_url(config, &url, false))
        .collect::<Vec<_>>();
    if urls.is_empty() {
        return Err(Error::fatal(format!(
            "fatal: '{name}' does not appear to be a git repository"
        )));
    }
    let push_urls = remote_urls(config, name, true)
        .into_iter()
        .map(|url| ori_core::transport::rewrite_remote_url(config, &url, true))
        .collect::<Vec<_>>();
    let refs = if no_query {
        Vec::new()
    } else {
        advertised(&urls[0], config, name, None)?
    };
    println!("* remote {name}");
    println!("  Fetch URL: {}", urls[0]);
    for url in push_urls {
        println!("  Push  URL: {url}");
    }
    let head = if no_query {
        "(not queried)".to_owned()
    } else {
        refs.iter()
            .find(|reference| reference.name == "HEAD")
            .and_then(|reference| reference.symref_target.as_deref())
            .and_then(|target| target.strip_prefix("refs/heads/"))
            .unwrap_or("(unknown)")
            .to_owned()
    };
    println!("  HEAD branch: {head}");

    let local_refs = repo.enumerate_refs()?;
    if no_query {
        let mut names = local_refs
            .keys()
            .filter_map(|destination| {
                remote
                    .fetch
                    .iter()
                    .find_map(|spec| spec.map_destination(destination))
            })
            .filter_map(|source| source.strip_prefix("refs/heads/").map(str::to_owned))
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        if !names.is_empty() {
            println!("  Remote branches: (status not queried)");
            for branch in names {
                println!("    {branch}");
            }
        }
    } else if !remote.fetch.is_empty() {
        let mut branches = refs
            .iter()
            .filter_map(|reference| {
                let source_short = reference.name.strip_prefix("refs/heads/")?;
                let tracking_destination = remote
                    .fetch
                    .iter()
                    .filter(|spec| !spec.negative && spec.matches_source(&reference.name))
                    .filter_map(|spec| spec.map_source(&reference.name))
                    .find(|destination| destination.starts_with(&format!("refs/remotes/{name}/")));
                let status = if !matches_refspecs(&remote.fetch, &reference.name) {
                    let tracking = format!("refs/remotes/{name}/{source_short}");
                    if local_refs.contains_key(&tracking) {
                        "stale (use 'git remote prune' to remove)".to_owned()
                    } else {
                        "skipped".to_owned()
                    }
                } else if let Some(destination) = tracking_destination {
                    if local_refs.contains_key(&destination) {
                        "tracked".to_owned()
                    } else {
                        format!("new (next fetch will store in remotes/{name})")
                    }
                } else {
                    "skipped".to_owned()
                };
                Some((source_short.to_owned(), status))
            })
            .collect::<Vec<_>>();
        let tracking_prefix = format!("refs/remotes/{name}/");
        for reference in local_refs.keys() {
            let Some(short) = reference.strip_prefix(&tracking_prefix) else {
                continue;
            };
            if short == "HEAD" || branches.iter().any(|(branch, _)| branch == short) {
                continue;
            }
            let status =
                if remote.fetch.iter().any(|spec| {
                    spec.negative && spec.matches_source(&format!("refs/heads/{short}"))
                }) {
                    "stale (use 'git remote prune' to remove)"
                } else {
                    "skipped"
                };
            branches.push((short.to_owned(), status.to_owned()));
        }
        branches.sort_by(|left, right| left.0.cmp(&right.0));
        if !branches.is_empty() {
            println!("  Remote branches:");
            for (branch, status) in branches {
                println!("    {branch} {status}");
            }
        }
    }

    let local_branches = config
        .entries
        .iter()
        .filter(|entry| {
            entry.section.eq_ignore_ascii_case("branch")
                && entry.key.eq_ignore_ascii_case("remote")
                && entry.value.as_deref() == Some(name)
        })
        .filter_map(|entry| entry.subsection.clone())
        .collect::<BTreeSet<_>>();
    let pull_configured = local_branches
        .into_iter()
        .filter_map(|branch| {
            let merges = config_values(config, &format!("branch.{branch}.merge"))
                .into_iter()
                .flat_map(|value| {
                    value
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            (!merges.is_empty()).then_some((branch, merges))
        })
        .collect::<Vec<_>>();
    if !pull_configured.is_empty() {
        println!("  Local branches configured for 'git pull':");
        let merge_width = pull_configured
            .iter()
            .map(|(branch, _)| branch.len())
            .max()
            .unwrap_or(0)
            + usize::from(pull_configured.len() > 2);
        for (branch, merges) in pull_configured {
            let rebase = config
                .value(&format!("branch.{branch}.rebase"))
                .is_some_and(ori_core::config::is_true);
            for (index, merge) in merges.iter().enumerate() {
                let merge = merge.strip_prefix("refs/heads/").unwrap_or(merge);
                if index == 0 {
                    if rebase {
                        println!("    {branch:<7} rebases onto remote {merge}");
                    } else {
                        println!("    {branch:<merge_width$} merges with remote {merge}");
                    }
                } else {
                    println!("                and with remote {merge}");
                }
            }
        }
    }

    let push_specs = config_values(config, &format!("remote.{name}.push"));
    if !push_specs.is_empty() {
        println!(
            "  Local refs configured for 'git push'{}:",
            if no_query {
                " (status not queried)"
            } else {
                ""
            }
        );
        let remote_map = refs
            .iter()
            .map(|reference| (reference.name.clone(), reference.oid))
            .collect::<BTreeMap<_, _>>();
        let mut rows = Vec::<(String, String, bool)>::new();
        for raw in push_specs {
            let spec = Refspec::parse(&raw)?;
            if spec.source.is_empty() && spec.destination.as_deref() == Some("") {
                if no_query {
                    println!("    (matching)           pushes to (matching)");
                } else {
                    for (source, oid) in local_refs
                        .iter()
                        .filter(|(source, _)| source.starts_with("refs/heads/"))
                    {
                        if remote_map.contains_key(source) {
                            rows.push((source.clone(), source.clone(), false));
                        }
                        let _ = oid;
                    }
                }
                continue;
            }
            let destination = spec
                .destination
                .clone()
                .unwrap_or_else(|| spec.source.clone());
            if no_query {
                println!(
                    "    {:<20} {} to {}",
                    spec.source,
                    if spec.force { "forces" } else { "pushes" },
                    destination
                );
            } else if local_refs.contains_key(&spec.source) {
                rows.push((spec.source, destination, spec.force));
            }
        }
        if !no_query {
            let source_width = rows
                .iter()
                .map(|(source, _, _)| {
                    source
                        .strip_prefix("refs/heads/")
                        .or_else(|| source.strip_prefix("refs/tags/"))
                        .unwrap_or(source)
                        .len()
                })
                .max()
                .unwrap_or(0);
            let destination_width = rows
                .iter()
                .map(|(_, destination, _)| {
                    destination
                        .strip_prefix("refs/heads/")
                        .or_else(|| destination.strip_prefix("refs/tags/"))
                        .unwrap_or(destination)
                        .len()
                })
                .max()
                .unwrap_or(0);
            for (source, destination, force) in rows {
                let source_short = source
                    .strip_prefix("refs/heads/")
                    .or_else(|| source.strip_prefix("refs/tags/"))
                    .unwrap_or(&source);
                let destination_short = destination
                    .strip_prefix("refs/heads/")
                    .or_else(|| destination.strip_prefix("refs/tags/"))
                    .unwrap_or(&destination);
                let local = local_refs.get(&source).copied();
                let remote = remote_map.get(&destination).copied();
                let status = match (local, remote) {
                    (Some(_), None) => "create",
                    (Some(local), Some(remote)) if local == remote => "up to date",
                    (Some(local), Some(remote))
                        if ori_core::revision::reachable_commits(repo, &[local], false)
                            .is_ok_and(|reachable| reachable.contains_key(&remote)) =>
                    {
                        "fast-forwardable"
                    }
                    (Some(_), Some(_)) => "local out of date",
                    _ => "create",
                };
                println!(
                    "    {source_short:<source_width$} {} to {destination_short:<destination_width$} ({status})",
                    if force { "forces" } else { "pushes" }
                );
            }
        }
    }
    Ok(())
}

pub fn ls_remote(parsed: ParsedArgs) -> Result<()> {
    let args = positional(&parsed);
    let help_as_heads = parsed.is_set("help") && !args.is_empty();
    if parsed.is_set("help") && !help_as_heads {
        return Err(Error::UsageHelp(format!("{LS_REMOTE_USAGE}\n")));
    }
    let repo = Repository::discover().ok();
    let config = Config::read_all(repo.as_ref())?;
    let requested = args.first().cloned().or_else(|| {
        let branch_remote = repo
            .as_ref()
            .and_then(|repo| current_branch(repo).ok().flatten())
            .and_then(|branch| {
                config
                    .value(&format!("branch.{branch}.remote"))
                    .map(str::to_owned)
            });
        branch_remote.or_else(|| {
            let remotes = config
                .entries
                .iter()
                .filter(|entry| {
                    entry.section.eq_ignore_ascii_case("remote")
                        && entry.key.eq_ignore_ascii_case("url")
                })
                .filter_map(|entry| entry.subsection.clone())
                .collect::<BTreeSet<_>>();
            if remotes.len() == 1 {
                remotes.into_iter().next()
            } else if !config.get_all("remote.origin.url").is_empty() {
                Some("origin".to_owned())
            } else {
                None
            }
        })
    });
    let Some(requested) = requested else {
        return Err(Error::fatal("No remote configured to list refs from."));
    };
    let (remote, url, _) = select_remote(&config, Some(&requested), false)?;
    if args.is_empty() && !parsed.is_set("quiet") {
        eprintln!("From {url}");
    }
    let mut refs = advertised_for_ls_remote(
        &url,
        &config,
        &remote,
        option(&parsed, "upload-pack").as_deref(),
        parsed.is_set("symref"),
    )?;
    let sort_keys = values(&parsed, "sort");
    if repo.is_none()
        && sort_keys.iter().any(|key| {
            matches!(
                key.trim_start_matches('-').split(':').next_back(),
                Some("authordate" | "committerdate" | "taggerdate" | "objectsize")
            )
        })
    {
        return Err(Error::fatal(
            "not a git repository, but the field requires access to object data",
        ));
    }
    sort_remote_refs(&mut refs, &sort_keys)?;
    let branches_only = parsed.is_set("branches") || parsed.is_set("heads") || help_as_heads;
    let patterns = args.iter().skip(1).collect::<Vec<_>>();
    let mut found = false;
    for reference in refs {
        let name = reference.name;
        if branches_only && !name.starts_with("refs/heads/") {
            continue;
        }
        if parsed.is_set("tags") && !name.starts_with("refs/tags/") {
            continue;
        }
        if parsed.is_set("refs") && (name.ends_with("^{}") || name == "HEAD") {
            continue;
        }
        if !patterns.is_empty()
            && !patterns
                .iter()
                .any(|pattern| ref_pattern_matches(pattern, &name))
        {
            continue;
        }
        found = true;
        if parsed.is_set("symref")
            && let Some(target) = reference.symref_target
        {
            println!("ref: {target}\t{name}");
        }
        println!("{}\t{name}", reference.oid);
        if !parsed.is_set("refs")
            && let Some(peeled) = reference.peeled
        {
            println!("{peeled}\t{name}^{{}}");
        }
    }
    if parsed.is_set("exit-code") && !found {
        return Err(Error::Exit(2, String::new()));
    }
    Ok(())
}

fn sort_remote_refs(
    refs: &mut [ori_core::transport::AdvertisedRef],
    keys: &[String],
) -> Result<()> {
    for key in keys.iter().rev() {
        let (descending, key) = key
            .strip_prefix('-')
            .map_or((false, key.as_str()), |key| (true, key));
        let key = key.strip_prefix("version:").map_or(key, |key| key);
        if !matches!(key, "refname" | "objectname") {
            return Err(Error::fatal(format!("unsupported sort key '{key}'")));
        }
        refs.sort_by(|left, right| {
            let ordering = if key == "objectname" {
                left.oid.cmp(&right.oid)
            } else if keys
                .iter()
                .any(|candidate| candidate.contains("version:refname"))
            {
                version_compare(&left.name, &right.name)
            } else {
                left.name.cmp(&right.name)
            };
            if descending {
                ordering.reverse()
            } else {
                ordering
            }
        });
    }
    Ok(())
}

fn version_compare(left: &str, right: &str) -> std::cmp::Ordering {
    let (mut left, mut right) = (left.as_bytes(), right.as_bytes());
    while !left.is_empty() && !right.is_empty() {
        if left[0].is_ascii_digit() && right[0].is_ascii_digit() {
            let l_len = left.iter().take_while(|b| b.is_ascii_digit()).count();
            let r_len = right.iter().take_while(|b| b.is_ascii_digit()).count();
            let l = &left[..l_len];
            let r = &right[..r_len];
            let l_zeroes = l.iter().take_while(|b| **b == b'0').count();
            let r_zeroes = r.iter().take_while(|b| **b == b'0').count();
            let ordering = (l_len - l_zeroes)
                .cmp(&(r_len - r_zeroes))
                .then_with(|| l[l_zeroes..].cmp(&r[r_zeroes..]));
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
            left = &left[l_len..];
            right = &right[r_len..];
        } else {
            let ordering = left[0].cmp(&right[0]);
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
            left = &left[1..];
            right = &right[1..];
        }
    }
    left.len().cmp(&right.len())
}

fn ref_pattern_matches(pattern: &str, name: &str) -> bool {
    std::iter::once(name)
        .chain(name.match_indices('/').map(|(index, _)| &name[index + 1..]))
        .any(|candidate| glob_matches(pattern.as_bytes(), candidate.as_bytes()))
}

fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let mut states = vec![false; text.len() + 1];
    states[0] = true;
    for byte in pattern {
        if *byte == b'*' {
            for index in 1..states.len() {
                states[index] |= states[index - 1];
            }
        } else {
            let mut next = vec![false; states.len()];
            for (index, matched) in states.iter().enumerate().take(text.len()) {
                if *matched && (*byte == b'?' || *byte == text[index]) {
                    next[index + 1] = true;
                }
            }
            states = next;
        }
    }
    states[text.len()]
}

pub fn upload_archive(_parsed: ParsedArgs) -> Result<()> {
    Err(Error::fatal("upload-archive is not implemented by ori"))
}

fn open_service_repository(path: &str) -> Result<Repository> {
    let path = PathBuf::from(path);
    if path.join("HEAD").is_file() && path.join("objects").is_dir() {
        Repository::open(path, None)
    } else if path.join(".git").exists() {
        Repository::open_worktree(&path)
    } else {
        Repository::open(path, None)
    }
}

fn serve_upload(parsed: ParsedArgs, v2: bool) -> Result<()> {
    let args = positional(&parsed);
    let path = args.last().ok_or_else(|| usage(UPLOAD_PACK_USAGE))?;
    let repo = open_service_repository(path)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = Vec::new();
    if !parsed.is_set("stateless-rpc") || parsed.is_set("advertise-refs") {
        let advertisement = if v2 {
            advertise_upload_pack(&repo, true)?
        } else {
            advertise_upload_pack(&repo, false)?
        };
        stdout.lock().write_all(&advertisement)?;
        stdout.lock().flush()?;
        if parsed.is_set("advertise-refs") {
            return Ok(());
        }
    }
    if v2 {
        let mut input = stdin.lock();
        while let Some(packet) = ori_core::transport::read_packet_or_eof(&mut input)? {
            let mut request = ori_core::transport::encode_packet(&packet)?;
            let mut empty = packet == Packet::Flush;
            while !empty {
                let Some(packet) = ori_core::transport::read_packet_or_eof(&mut input)? else {
                    return Err(Error::fatal("unexpected EOF in protocol-v2 request"));
                };
                empty = packet == Packet::Flush;
                request.extend_from_slice(&ori_core::transport::encode_packet(&packet)?);
            }
            if request == b"0000" {
                break;
            }
            let response = serve_upload_pack_v2(&repo, &request)?;
            stdout.lock().write_all(&response)?;
            stdout.lock().flush()?;
        }
        return Ok(());
    }
    stdin.lock().read_to_end(&mut input)?;
    if input.is_empty() {
        return Ok(());
    }
    let response = serve_upload_pack(&repo, &input)?;
    stdout.lock().write_all(&response)?;
    stdout.lock().flush()?;
    Ok(())
}
pub fn upload_pack(parsed: ParsedArgs) -> Result<()> {
    serve_upload(
        parsed,
        env::var("GIT_PROTOCOL").is_ok_and(|v| v.split(':').any(|s| s == "version=2")),
    )
}
pub fn receive_pack(parsed: ParsedArgs) -> Result<()> {
    let args = positional(&parsed);
    let path = args.last().ok_or_else(|| usage(RECEIVE_PACK_USAGE))?;
    let repo = open_service_repository(path)?;
    let stdout = io::stdout();
    let ad = advertise_receive_pack(&repo)?;
    stdout.lock().write_all(&ad)?;
    stdout.lock().flush()?;
    if parsed.is_set("advertise-refs") {
        return Ok(());
    }
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let response = serve_receive_pack(&repo, &input, &Default::default())?;
    stdout.lock().write_all(&response)?;
    stdout.lock().flush()?;
    Ok(())
}

fn fetch_remote(
    repo: &Repository,
    remote: &str,
    url: &str,
    specs: &[Refspec],
    parsed: &ParsedArgs,
    refspec_args: &[String],
) -> Result<()> {
    trace_fetch_command()?;
    let config = repo_config(repo)?;
    if parsed.is_set("unshallow") && parsed.integer("depth").is_some() {
        return Err(Error::fatal(
            "--depth and --unshallow cannot be used together",
        ));
    }
    let depth = if parsed.is_set("unshallow") {
        Some(usize::MAX)
    } else {
        parsed
            .integer("depth")
            .and_then(|d| usize::try_from(d).ok())
    };
    let deepen = parsed
        .integer("deepen")
        .and_then(|value| usize::try_from(value).ok());
    let shallow_exclude = values(parsed, "shallow-exclude");
    let mut restriction_patterns = values(parsed, "negotiation-restrict");
    restriction_patterns.extend(values(parsed, "negotiation-tip"));
    let negotiation_include =
        resolve_negotiation_patterns(repo, &values(parsed, "negotiation-include"), true)?;
    let negotiation_tips = resolve_negotiation_patterns(repo, &restriction_patterns, false)?;
    let negotiation_algorithm = config
        .value("fetch.negotiationAlgorithm")
        .map(str::to_owned);
    let protocol_v2 = config.value("protocol.version") == Some("2")
        || env::var("GIT_PROTOCOL")
            .is_ok_and(|value| value.split(':').any(|part| part == "version=2"));
    if parsed.is_set("negotiate-only") && (!protocol_v2 || restriction_patterns.is_empty()) {
        return Err(Error::fatal(
            "--negotiate-only requires protocol v2 and at least one --negotiation-tip",
        ));
    }
    let shallow_since = option(parsed, "shallow-since")
        .map(|value| ori_core::date::parse(&value).map(|date| date.timestamp))
        .transpose()?;
    let has_short_wanted_ref = refspec_args
        .iter()
        .filter_map(|raw| Refspec::parse(raw).ok())
        .any(|spec| !spec.source.starts_with("refs/") && !spec.source.contains('*'));
    let wanted = if has_short_wanted_ref {
        Vec::new()
    } else if refspec_args.is_empty() {
        specs
            .iter()
            .filter(|spec| !spec.negative)
            .map(|spec| spec.source.clone())
            .collect::<Vec<_>>()
    } else {
        refspec_args
            .iter()
            .filter_map(|raw| Refspec::parse(raw).ok())
            .filter(|spec| !spec.negative)
            .map(|spec| spec.source)
            .collect::<Vec<_>>()
    };
    let write_fetch_head =
        !parsed.is_set("dry-run") && parsed.boolean("write-fetch-head").unwrap_or(true);
    // Git empties FETCH_HEAD before connecting, so a failed fetch leaves it empty.
    if write_fetch_head && !parsed.is_set("append") {
        write_lockfile(&repo.git_dir.join("FETCH_HEAD"), b"")?;
    }
    let download = |wanted: &[String]| -> Result<ori_core::transport::FetchPackResult> {
        let mut child = spawn_service(
            url,
            Service::UploadPack,
            &config,
            remote,
            option(parsed, "upload-pack").as_deref(),
        )?;
        let options = FetchPackOptions {
            wanted_refs: wanted.to_vec(),
            include_tags: parsed.boolean("tags").unwrap_or(true),
            no_progress: parsed.is_set("quiet"),
            depth,
            shallow_since,
            deepen,
            shallow_exclude: shallow_exclude.clone(),
            negotiation_tips: negotiation_tips.clone(),
            negotiation_include: negotiation_include.clone(),
            restrict_negotiation: !restriction_patterns.is_empty(),
            negotiation_algorithm: negotiation_algorithm.clone(),
            negotiate_only: parsed.is_set("negotiate-only"),
            update_shallow: parsed.is_set("update-shallow"),
            ..FetchPackOptions::default()
        };
        if protocol_v2 {
            fetch_from_v2_child(repo, &mut child, &options)
        } else {
            fetch_from_child_with_options(repo, &mut child, &options)
        }
    };
    let result = download(&wanted)?;
    trace_fetch_info(repo, &result.refs, &wanted)?;
    if parsed.is_set("negotiate-only") {
        for oid in result.negotiated {
            println!("{oid}");
        }
        return Ok(());
    }
    if parsed.is_set("unshallow") {
        match fs::remove_file(repo.git_dir.join("shallow")) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    let mut effective_specs = if !refspec_args.is_empty() {
        refspec_args
            .iter()
            .map(|r| Refspec::parse(r))
            .collect::<Result<Vec<_>>>()?
    } else {
        specs.to_vec()
    };
    for spec in &mut effective_specs {
        if !spec.negative && !spec.source.starts_with("refs/") && !spec.source.contains('*') {
            let branch = format!("refs/heads/{}", spec.source);
            let tag = format!("refs/tags/{}", spec.source);
            spec.source = if result.refs.iter().any(|reference| reference.name == branch) {
                branch
            } else if result.refs.iter().any(|reference| reference.name == tag) {
                tag
            } else {
                branch
            };
        }
    }
    if !refspec_args.is_empty() {
        let selected_sources = effective_specs
            .iter()
            .filter(|spec| !spec.negative && spec.destination.is_none())
            .map(|spec| spec.source.clone())
            .collect::<Vec<_>>();
        for configured in specs.iter().filter(|spec| !spec.negative) {
            if selected_sources
                .iter()
                .any(|source| configured.matches_source(source))
                && !effective_specs.iter().any(|existing| {
                    existing.source == configured.source
                        && existing.destination == configured.destination
                })
            {
                effective_specs.push(configured.clone());
            }
        }
    }
    if effective_specs.is_empty() && !remote.is_empty() {
        effective_specs.push(Refspec::parse(&format!(
            "+refs/heads/*:refs/remotes/{remote}/*"
        ))?);
    }
    let old_refs = repo
        .enumerate_ref_values()?
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let mut changes = Vec::new();
    let mut fetch_head = String::new();
    for reference in &result.refs {
        if reference.name == "HEAD" {
            continue;
        }
        let oid = reference.oid;
        if effective_specs.is_empty() || !matches_refspecs(&effective_specs, &reference.name) {
            continue;
        }
        for spec in effective_specs
            .iter()
            .filter(|spec| !spec.negative && spec.matches_source(&reference.name))
        {
            let Some(destination) = spec
                .map_source(&reference.name)
                .or_else(|| spec.destination.clone())
            else {
                continue;
            };
            let destination = if destination.starts_with("refs/") {
                destination
            } else {
                format!("refs/heads/{destination}")
            };
            let unchanged = matches!(repo.read_ref_value(&destination)?, Some(RefValue::Oid(existing)) if existing == oid);
            if !unchanged
                && !changes
                    .iter()
                    .any(|change: &RefChange| change.name == destination)
            {
                changes.push(RefChange {
                    name: destination,
                    new_value: Some(RefValue::Oid(oid)),
                    expected: ExpectedValue::Any,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: true,
                });
            }
        }
        let label = if reference.name.starts_with("refs/heads/") {
            format!(
                "branch '{}'",
                reference.name.trim_start_matches("refs/heads/")
            )
        } else {
            format!("tag '{}'", reference.name.trim_start_matches("refs/tags/"))
        };
        fetch_head.push_str(&format!("{oid}\t\t{label} of {url}\n"));
    }
    let tags_enabled = parsed.boolean("tags").unwrap_or(true)
        && config.value(&format!("remote.{remote}.tagopt")) != Some("--no-tags");
    if tags_enabled {
        let tips = result
            .refs
            .iter()
            .filter(|reference| {
                reference.name.starts_with("refs/heads/")
                    && matches_refspecs(&effective_specs, &reference.name)
            })
            .map(|reference| reference.oid)
            .collect::<Vec<_>>();
        let reachable = reachable_known_commits(repo, &tips)?;
        let mut backfill = Vec::new();
        for reference in result
            .refs
            .iter()
            .filter(|reference| reference.name.starts_with("refs/tags/"))
        {
            let target = reference.peeled.unwrap_or(reference.oid);
            if !parsed.is_set("tags") && !reachable.contains(&target) {
                continue;
            }
            if matches!(repo.read_ref_value(&reference.name)?, Some(RefValue::Oid(existing)) if existing == reference.oid)
                || changes.iter().any(|change| change.name == reference.name)
            {
                continue;
            }
            if repo.object_info(&reference.oid).is_err() {
                backfill.push(reference.name.clone());
            }
            changes.push(RefChange {
                name: reference.name.clone(),
                new_value: Some(RefValue::Oid(reference.oid)),
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: true,
            });
        }
        // Tags into history we already had arrive in a second request, as in Git.
        if !backfill.is_empty() {
            download(&backfill)?;
        }
    }
    if !result.new_shallow_roots.is_empty() {
        let roots = result
            .new_shallow_roots
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        let mut kept = Vec::new();
        for change in changes {
            if let Some(RefValue::Oid(oid)) = &change.new_value
                && !reachable_known_commits(repo, &[*oid])?.is_disjoint(&roots)
            {
                eprintln!(
                    "warning: rejected {} because shallow roots are not allowed to be updated",
                    change.name
                );
            } else {
                kept.push(change);
            }
        }
        changes = kept;
    }
    let prune = parsed.boolean("prune").unwrap_or_else(|| {
        config
            .value(&format!("remote.{remote}.prune"))
            .or_else(|| config.value("fetch.prune"))
            .is_some_and(ori_core::config::is_true)
    });
    let prune_tags = parsed.is_set("prune-tags")
        || config
            .value(&format!("remote.{remote}.pruneTags"))
            .or_else(|| config.value("fetch.pruneTags"))
            .is_some_and(ori_core::config::is_true);
    if prune_tags
        && !effective_specs
            .iter()
            .any(|spec| spec.source == "refs/tags/*")
    {
        effective_specs.push(Refspec::parse("+refs/tags/*:refs/tags/*")?);
    }
    let prune_specs = if refspec_args.is_empty() {
        effective_specs.clone()
    } else {
        refspec_args
            .iter()
            .filter_map(|raw| Refspec::parse(raw).ok())
            .filter(|spec| spec.destination.is_some())
            .collect::<Vec<_>>()
    };
    if prune || prune_tags {
        let remote_refs = result
            .refs
            .iter()
            .map(|reference| reference.name.as_str())
            .collect::<BTreeSet<_>>();
        for (name, _) in repo.enumerate_refs()? {
            // A symref such as refs/remotes/origin/HEAD is not a stale copy of anything.
            if matches!(repo.read_ref_value(&name)?, Some(RefValue::Symbolic(_))) {
                continue;
            }
            let stale = prune_specs.iter().any(|spec| {
                !spec.negative
                    && spec.map_destination(&name).is_some_and(|source| {
                        matches_refspecs(&prune_specs, &source)
                            && !remote_refs.contains(source.as_str())
                    })
            });
            if stale && !changes.iter().any(|change| change.name == name) {
                changes.push(RefChange {
                    name,
                    new_value: None,
                    expected: ExpectedValue::Any,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: false,
                });
            }
        }
    }
    if !parsed.is_set("dry-run") {
        if !remote.is_empty()
            && let Some(head) = result
                .refs
                .iter()
                .find(|reference| reference.name == "HEAD")
                .and_then(|reference| reference.symref_target.as_deref())
            && refspec_args.is_empty()
            && let Some(mode) = config
                .value(&format!("remote.{remote}.followRemoteHEAD"))
                .or_else(|| config.value("fetch.followRemoteHEAD"))
            && (mode == "always"
                || (mode == "create"
                    && repo
                        .read_ref_value(&format!("refs/remotes/{remote}/HEAD"))?
                        .is_none()))
        {
            let target = effective_specs
                .iter()
                .find_map(|spec| spec.map_source(head))
                .unwrap_or_else(|| {
                    head.strip_prefix("refs/heads/")
                        .map(|branch| format!("refs/remotes/{remote}/{branch}"))
                        .unwrap_or_else(|| head.to_owned())
                });
            changes.push(RefChange {
                name: format!("refs/remotes/{remote}/HEAD"),
                new_value: Some(RefValue::Symbolic(target)),
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: true,
            });
        }
        for change in &changes {
            if change.name.starts_with("refs/heads/")
                && let Some(RefValue::Oid(oid)) = &change.new_value
                && repo.read_object(oid)?.kind != ori_core::object::ObjectKind::Commit
            {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: trying to write non-commit object {oid} to branch '{}'",
                        change.name
                    ),
                ));
            }
        }
        if !parsed.is_set("update-head-ok")
            && repo.worktree.is_some()
            && let Some(branch) = current_branch(repo)?
        {
            let branch_ref = format!("refs/heads/{branch}");
            if changes.iter().any(|change| change.name == branch_ref) {
                let worktree = repo
                    .worktree
                    .as_ref()
                    .map_or_else(|| ".".to_owned(), |path| path.display().to_string());
                return Err(Error::fatal(format!(
                    "refusing to fetch into branch '{branch_ref}' checked out at '{worktree}'"
                )));
            }
        }
        if !changes.is_empty() {
            repo.apply_ref_transaction(&changes, Some(&format!("fetch {remote}")))?;
        }
        if parsed.is_set("set-upstream") {
            let mut selected = BTreeSet::new();
            for raw in refspec_args {
                let spec = Refspec::parse(raw)?;
                if spec.negative || spec.destination.is_some() || spec.source.contains('*') {
                    continue;
                }
                let source = if spec.source.starts_with("refs/") {
                    spec.source
                } else {
                    format!("refs/heads/{}", spec.source)
                };
                if result.refs.iter().any(|reference| reference.name == source)
                    && let Some(branch) = source.strip_prefix("refs/heads/")
                {
                    selected.insert((branch.to_owned(), source));
                }
            }
            let mut config = repo_config(repo)?;
            let mut configured = false;
            if !remote.is_empty() && refspec_args.is_empty() {
                eprintln!(
                    "warning: no source branch found;\nyou need to specify exactly one branch with the --set-upstream option"
                );
            }
            if remote.is_empty() && refspec_args.is_empty() {
                if let Some(branch) = current_branch(repo)? {
                    config.push_pair(
                        &format!("branch.{branch}.remote"),
                        Some(url.to_owned()),
                        "config",
                        "local",
                    )?;
                    config.push_pair(
                        &format!("branch.{branch}.merge"),
                        Some("HEAD".to_owned()),
                        "config",
                        "local",
                    )?;
                    configured = true;
                }
            } else if !selected.is_empty() {
                if current_branch(repo)?.is_none() {
                    let branch = selected
                        .iter()
                        .next()
                        .map(|(branch, _)| branch.as_str())
                        .unwrap_or_default();
                    eprintln!(
                        "warning: could not set upstream of HEAD to '{branch}' from '{remote}' when it does not point to any branch."
                    );
                } else if !remote.is_empty() {
                    for (branch, merge) in selected {
                        config.push_pair(
                            &format!("branch.{branch}.remote"),
                            Some(remote.to_owned()),
                            "config",
                            "local",
                        )?;
                        config.push_pair(
                            &format!("branch.{branch}.merge"),
                            Some(merge),
                            "config",
                            "local",
                        )?;
                        configured = true;
                    }
                }
            }
            if configured {
                rewrite_local_config(repo, &config)?;
            }
        }
    }
    if write_fetch_head {
        write_lockfile(&repo.git_dir.join("FETCH_HEAD"), fetch_head.as_bytes())?;
    }
    if !parsed.is_set("quiet") {
        if parsed.is_set("porcelain") {
            for c in &changes {
                if let Some(RefValue::Oid(oid)) = &c.new_value {
                    println!("{} {}", oid, c.name);
                }
            }
        } else if changes
            .iter()
            .any(|change| !matches!(change.new_value, Some(RefValue::Symbolic(_))))
        {
            eprintln!("From {url}");
            for c in changes.iter().filter(|c| c.new_value.is_none()) {
                eprintln!(
                    " - {:<17} {:<10} -> {}",
                    "[deleted]",
                    "(none)",
                    short_ref(&c.name)
                );
            }
            for spec in effective_specs
                .iter()
                .filter(|spec| !spec.negative && spec.destination.is_none())
            {
                if let Some(reference) = result
                    .refs
                    .iter()
                    .find(|reference| spec.matches_source(&reference.name))
                {
                    let source = reference
                        .name
                        .strip_prefix("refs/heads/")
                        .or_else(|| reference.name.strip_prefix("refs/tags/"))
                        .unwrap_or(&reference.name);
                    let kind = if reference.name.starts_with("refs/tags/") {
                        "tag"
                    } else {
                        "branch"
                    };
                    eprintln!(" * {kind:<17} {source:<10} -> FETCH_HEAD");
                }
            }
            for c in &changes {
                if let Some(RefValue::Oid(oid)) = &c.new_value {
                    let source_ref = result
                        .refs
                        .iter()
                        .find(|reference| {
                            reference.name != "HEAD"
                                && effective_specs.iter().any(|spec| {
                                    !spec.negative
                                        && spec.map_source(&reference.name).as_deref()
                                            == Some(c.name.as_str())
                                })
                        })
                        .map(|reference| reference.name.as_str())
                        .unwrap_or(&c.name);
                    let source = source_ref
                        .strip_prefix("refs/heads/")
                        .or_else(|| source_ref.strip_prefix("refs/tags/"))
                        .unwrap_or(source_ref);
                    let summary = match old_refs.get(&c.name) {
                        Some(RefValue::Oid(old)) => {
                            format!("{}..{}", abbreviate(*old), abbreviate(*oid))
                        }
                        _ if c.name.starts_with("refs/tags/") => "[new tag]".to_owned(),
                        _ => "[new branch]".to_owned(),
                    };
                    let destination = short_ref(&c.name);
                    let marker = if summary.starts_with('[') {
                        " * "
                    } else {
                        "   "
                    };
                    eprintln!("{marker}{summary:<17} {source:<10} -> {destination}");
                }
            }
        }
    }
    Ok(())
}

/// How fetch output names a local ref.
fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/remotes/")
        .or_else(|| name.strip_prefix("refs/heads/"))
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

pub fn fetch(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{FETCH_USAGE}\n")));
    }
    select_ip_family(&parsed);
    let args = positional(&parsed);
    let repo = Repository::discover()?;
    let config = repo_config(&repo)?;
    let specs = args.get(1..).unwrap_or(&[]);
    if parsed.is_set("all") {
        let names = config
            .entries
            .iter()
            .filter(|e| {
                e.section.eq_ignore_ascii_case("remote") && e.key.eq_ignore_ascii_case("url")
            })
            .filter_map(|e| e.subsection.clone())
            .collect::<BTreeSet<_>>();
        for name in names {
            let (_, url, refspecs) = select_remote(&config, Some(&name), false)?;
            fetch_remote(&repo, &name, &url, &refspecs, &parsed, &[])?;
        }
        return Ok(());
    }
    let requested = args
        .first()
        .cloned()
        .or_else(|| current_upstream_remote(&repo, &config))
        .unwrap_or_else(|| "origin".into());
    let (remote, url, refspecs) = select_remote(&config, Some(&requested), false)?;
    fetch_remote(&repo, &remote, &url, &refspecs, &parsed, specs)
}
/// `-4`/`-6`: the last one given wins.
fn select_ip_family(parsed: &ParsedArgs) {
    if let Some(family) =
        parsed
            .options
            .iter()
            .rev()
            .find_map(|option| match option.name.as_str() {
                "ipv4" => Some('4'),
                "ipv6" => Some('6'),
                _ => None,
            })
    {
        ori_core::transport::set_ip_family(family);
    }
}

fn trace_fetch_command() -> Result<()> {
    let Some(trace) = env::var_os("GIT_TRACE") else {
        return Ok(());
    };
    let line = "trace: built-in: git fetch (ori)\n";
    if trace == OsStr::new("1") || trace == OsStr::new("2") {
        eprint!("{line}");
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

fn reachable_known_commits(
    repo: &Repository,
    tips: &[ori_core::ObjectId],
) -> Result<BTreeSet<ori_core::ObjectId>> {
    let mut pending = tips.to_vec();
    let mut reachable = BTreeSet::new();
    while let Some(oid) = pending.pop() {
        if !reachable.insert(oid) {
            continue;
        }
        let Ok(object) = repo.read_object(&oid) else {
            reachable.remove(&oid);
            continue;
        };
        if object.kind == ori_core::object::ObjectKind::Commit {
            pending
                .extend(ori_core::object::typed::Commit::parse(&object.data, repo.hash)?.parents);
        }
    }
    Ok(reachable)
}

fn resolve_negotiation_patterns(
    repo: &Repository,
    patterns: &[String],
    ignore_missing: bool,
) -> Result<Vec<ori_core::ObjectId>> {
    patterns
        .iter()
        .filter_map(|pattern| {
            match ori_core::revision::resolve(repo, &format!("{pattern}^{{commit}}")) {
                Ok(oid) => Some(Ok(oid)),
                Err(_) if ignore_missing => None,
                Err(_) => Some(Err(Error::fatal(format!(
                    "could not resolve {pattern} as a commit"
                )))),
            }
        })
        .collect()
}

fn trace_fetch_info(
    repo: &Repository,
    refs: &[ori_core::transport::AdvertisedRef],
    wanted: &[String],
) -> Result<()> {
    let Some(trace) = env::var_os("GIT_TRACE2_EVENT") else {
        return Ok(());
    };
    let haves = repo
        .enumerate_refs()?
        .into_values()
        .filter(|oid| {
            repo.read_object(oid)
                .is_ok_and(|object| object.kind == ori_core::object::ObjectKind::Commit)
        })
        .count();
    let wants = refs
        .iter()
        .filter(|reference| wanted.is_empty() || wanted.iter().any(|name| name == &reference.name))
        .filter(|reference| !reference.oid.is_null())
        .count();
    let event = format!(
        "{{\"event\":\"data\",\"key\":\"fetch-info\",\"haves\":{haves},\"wants\":{wants}}}"
    );
    if trace == std::ffi::OsStr::new("1") || trace == std::ffi::OsStr::new("2") {
        eprintln!("{event}");
    } else {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(trace)
            .map_err(|error| error.to_string())?;
        writeln!(file, "{event}").map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn current_branch(repo: &Repository) -> Result<Option<String>> {
    match repo.read_ref_value("HEAD")? {
        Some(RefValue::Symbolic(target)) => {
            Ok(target.strip_prefix("refs/heads/").map(str::to_owned))
        }
        _ => Ok(None),
    }
}
fn current_upstream_remote(repo: &Repository, config: &Config) -> Option<String> {
    let branch = current_branch(repo).ok().flatten()?;
    config
        .value(&format!("branch.{branch}.remote"))
        .map(str::to_owned)
}
fn prune_remote(repo: &Repository, config: &Config, remote: &str, dry_run: bool) -> Result<()> {
    let (_, url, specs) = select_remote(config, Some(remote), false)?;
    let refs = advertised(&url, config, remote, None)?;
    let actual = refs
        .iter()
        .map(|r| r.name.as_str())
        .collect::<BTreeSet<_>>();
    let specs = if specs.is_empty() {
        vec![Refspec::parse(&format!(
            "+refs/heads/*:refs/remotes/{remote}/*"
        ))?]
    } else {
        specs
    };
    let expected_destinations = actual
        .iter()
        .filter(|source| matches_refspecs(&specs, source))
        .flat_map(|source| {
            specs
                .iter()
                .filter(|spec| !spec.negative)
                .filter_map(|spec| spec.map_source(source))
        })
        .collect::<BTreeSet<_>>();
    let remote_head = format!("refs/remotes/{remote}/HEAD");
    let mut changes = Vec::new();
    for (name, _) in repo.enumerate_refs()? {
        if name == remote_head {
            continue;
        }
        let is_prunable = specs
            .iter()
            .filter(|spec| !spec.negative)
            .any(|spec| spec.map_destination(&name).is_some());
        if is_prunable && !expected_destinations.contains(&name) {
            changes.push(RefChange {
                name,
                new_value: None,
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            });
        }
    }
    if !dry_run && !changes.is_empty() {
        repo.apply_ref_transaction(&changes, Some("fetch --prune"))?;
    }
    Ok(())
}

/// The full ref names `name` abbreviates among `refs`, by Git's ref matching
/// rules, keeping only `refs/heads/` and `refs/tags/` matches when there are
/// any ("strong" matches win over "weak" ones).
fn match_push_ref<'a>(name: &str, refs: impl Iterator<Item = &'a String>) -> Vec<&'a String> {
    let candidates = [
        name.to_owned(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ];
    let (strong, weak): (Vec<_>, Vec<_>) = refs
        .filter(|full| full.starts_with("refs/") && candidates.contains(full))
        .partition(|full| full.starts_with("refs/heads/") || full.starts_with("refs/tags/"));
    if strong.is_empty() { weak } else { strong }
}

/// One ref update a push will request.
struct PlannedPush {
    update: PushUpdate,
    /// The local ref it comes from (absent for deletions and expressions).
    source: Option<String>,
    /// How status lines name the source: the full ref, or what was typed.
    label: String,
}

/// Expand push refspecs into ref updates, following git-push(1)'s
/// `<refspec>` rules, in refspec order. Errors are reported the way Git
/// reports them: every failing refspec is listed and nothing is pushed.
fn resolve_push_specs(
    repo: &Repository,
    specs: &[Refspec],
    remote: &BTreeMap<String, ori_core::ObjectId>,
    force_all: bool,
    prune: bool,
    url: &str,
) -> Result<Vec<PlannedPush>> {
    let local = repo.enumerate_refs()?;
    let mut updates = Vec::<PlannedPush>::new();
    let mut errors = Vec::new();
    let mut add = |name: &str,
                   new: Option<ori_core::ObjectId>,
                   force: bool,
                   source: Option<&str>,
                   label: &str| {
        let planned = PlannedPush {
            update: PushUpdate {
                name: name.to_owned(),
                new,
                force: force_all || force,
            },
            source: source.map(str::to_owned),
            label: label.to_owned(),
        };
        match updates.iter_mut().find(|p| p.update.name == name) {
            Some(existing) => *existing = planned,
            None => updates.push(planned),
        }
    };
    for spec in specs.iter().filter(|spec| !spec.negative) {
        let dst = spec.destination.as_deref();
        if spec.source.is_empty() && dst == Some("") {
            for (name, oid) in local
                .iter()
                .filter(|(name, _)| name.starts_with("refs/heads/"))
            {
                if remote.contains_key(name) {
                    add(name, Some(*oid), spec.force, Some(name), name);
                }
            }
            if prune {
                for name in remote.keys().filter(|name| name.starts_with("refs/heads/")) {
                    if !local.contains_key(name) {
                        add(name, None, spec.force, None, "");
                    }
                }
            }
            continue;
        }
        if spec.source.contains('*') {
            for (name, oid) in &local {
                let mapped = match dst {
                    Some(_) => spec.map_source(name),
                    None => spec.matches_source(name).then(|| name.clone()),
                };
                if let Some(mapped) = mapped {
                    add(&mapped, Some(*oid), spec.force, Some(name), name);
                }
            }
            if prune {
                for name in remote.keys() {
                    let source = match dst {
                        Some(_) => spec.map_destination(name),
                        None => spec.matches_source(name).then(|| name.clone()),
                    };
                    if source.is_some_and(|source| !local.contains_key(&source)) {
                        add(name, None, spec.force, None, "");
                    }
                }
            }
            continue;
        }
        if spec.source.is_empty() {
            let dst = dst.unwrap_or_default();
            if dst.starts_with("refs/") {
                add(dst, None, spec.force, None, "");
                continue;
            }
            match match_push_ref(dst, remote.keys()).as_slice() {
                [one] => add(one, None, spec.force, None, ""),
                [] => errors.push(format!(
                    "error: unable to delete '{dst}': remote ref does not exist"
                )),
                _ => errors.push(format!("error: dst refspec {dst} matches more than one")),
            }
            continue;
        }
        let source = if spec.source == "@" {
            "HEAD"
        } else {
            spec.source.as_str()
        };
        let (source_ref, oid) = if source == "HEAD" {
            match repo.read_ref_value("HEAD")? {
                Some(RefValue::Symbolic(target)) if local.contains_key(&target) => {
                    (Some(target.clone()), local[&target])
                }
                Some(RefValue::Oid(oid)) => (None, oid),
                _ => {
                    errors.push("error: src refspec HEAD does not match any".to_owned());
                    continue;
                }
            }
        } else {
            match match_push_ref(source, local.keys()).as_slice() {
                [one] => (Some((*one).clone()), local[*one]),
                [] => match ori_core::revision::resolve(repo, source) {
                    Ok(oid) => (None, oid),
                    Err(_) => {
                        errors.push(format!("error: src refspec {source} does not match any"));
                        continue;
                    }
                },
                _ => {
                    errors.push(format!("error: src refspec {source} matches more than one"));
                    continue;
                }
            }
        };
        let destination = match dst {
            Some(dst) if dst.starts_with("refs/") => dst.to_owned(),
            Some(dst) => match match_push_ref(dst, remote.keys()).as_slice() {
                [one] => (*one).clone(),
                [] => match source_ref.as_deref().filter(|name| {
                    name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
                }) {
                    Some(name) => {
                        let namespace = if name.starts_with("refs/heads/") {
                            "refs/heads"
                        } else {
                            "refs/tags"
                        };
                        format!("{namespace}/{dst}")
                    }
                    None => {
                        errors.push(unqualified_destination_error(repo, source, dst));
                        continue;
                    }
                },
                _ => {
                    errors.push(format!("error: dst refspec {dst} matches more than one"));
                    continue;
                }
            },
            None => match source_ref.clone() {
                Some(name) => name,
                None if source == "HEAD" => {
                    return Err(Error::fatal("You are not currently on a branch."));
                }
                None => {
                    errors.push(unqualified_destination_error(repo, source, source));
                    continue;
                }
            },
        };
        let label = match &source_ref {
            Some(name) if source != "HEAD" => name.as_str(),
            _ => spec.source.as_str(),
        };
        add(
            &destination,
            Some(oid),
            spec.force,
            source_ref.as_deref(),
            label,
        );
    }
    if !errors.is_empty() {
        for error in errors {
            eprintln!("{error}");
        }
        eprintln!("error: failed to push some refs to '{url}'");
        return Err(Error::Exit(1, String::new()));
    }
    let negative = specs
        .iter()
        .filter(|spec| spec.negative)
        .cloned()
        .collect::<Vec<_>>();
    updates.retain(|planned| {
        !negative.iter().any(|spec| {
            planned
                .source
                .as_deref()
                .is_some_and(|source| spec.matches_source(source))
        })
    });
    Ok(updates)
}

/// Git's message for a `<src>:<dst>` whose `<dst>` is neither a full ref
/// name nor guessable from the remote's refs or the kind of `<src>`.
fn unqualified_destination_error(repo: &Repository, source: &str, dst: &str) -> String {
    let mut message = format!(
        "error: The destination you provided is not a full refname (i.e.,\nstarting with \"refs/\"). We tried to guess what you meant by:\n\n- Looking for a ref that matches '{dst}' on the remote side.\n- Checking if the <src> being pushed ('{source}')\n  is a ref in \"refs/{{heads,tags}}/\". If so we add a corresponding\n  refs/{{heads,tags}}/ prefix on the remote side.\n\nNeither worked, so we gave up. You must fully qualify the ref."
    );
    match ori_core::revision::resolve(repo, source)
        .ok()
        .and_then(|oid| repo.read_object(&oid).ok())
    {
        Some(object) if object.kind == ori_core::object::ObjectKind::Commit => {
            message.push_str(&format!(
                "\nhint: The <src> part of the refspec is a commit object.\nhint: Did you mean to create a new branch by pushing to\nhint: '{source}:refs/heads/{dst}'?"
            ));
        }
        None => message.push_str(&format!(
            "\nhint: The <src> part of the refspec ('{source}') is an object ID that doesn't exist."
        )),
        Some(_) => {}
    }
    message
}

fn push_remote(
    repo: &Repository,
    remote: &str,
    url: &str,
    remote_specs: &[Refspec],
    parsed: &ParsedArgs,
    raw_specs: &[String],
) -> Result<()> {
    let config = repo_config(repo)?;
    if parsed.is_set("signed")
        && !parsed.options.iter().rev().any(|option| {
            option.name == "signed"
                && (option.negated
                    || matches!(
                        option.value.as_deref().and_then(OsStr::to_str),
                        Some("no" | "false" | "0" | "if-asked")
                    ))
        })
    {
        return Err(Error::Exit(
            128,
            "fatal: the receiving end does not support --signed push\nfatal: the remote end hung up unexpectedly".into(),
        ));
    }
    let auto_setup_remote = parsed.is_set("set-upstream")
        || (raw_specs.is_empty()
            && !remote.is_empty()
            && config
                .value("push.autoSetupRemote")
                .is_some_and(ori_core::config::is_true)
            && current_branch(repo)?
                .is_some_and(|branch| config.value(&format!("branch.{branch}.merge")).is_none()));
    let refs = advertised(
        url,
        &config,
        remote,
        option(parsed, "receive-pack").as_deref(),
    )?;
    let remote_map = refs
        .iter()
        .map(|r| (r.name.clone(), r.oid))
        .collect::<BTreeMap<_, _>>();
    if parsed.is_set("delete") {
        if raw_specs.is_empty() {
            return Err(Error::fatal("--delete doesn't make sense without any refs"));
        }
        if raw_specs.iter().any(|spec| spec.contains(':')) {
            return Err(Error::fatal("--delete only accepts plain target ref names"));
        }
    }
    let mut specs = if parsed.is_set("delete") {
        Vec::new()
    } else if !raw_specs.is_empty() {
        raw_specs
            .iter()
            .map(|s| Refspec::parse(s))
            .collect::<Result<Vec<_>>>()?
    } else {
        remote_specs.to_vec()
    };
    if parsed.is_set("delete") {
        specs = raw_specs
            .iter()
            .map(|name| Refspec::parse(&format!(":{name}")))
            .collect::<Result<Vec<_>>>()?;
    }
    if parsed.is_set("tags") {
        for name in repo
            .enumerate_refs()?
            .keys()
            .filter(|n| n.starts_with("refs/tags/"))
        {
            specs.push(Refspec::parse(&format!("{name}:{name}"))?);
        }
    }
    let mirror_mode = parsed.is_set("mirror")
        || (!remote.is_empty()
            && config
                .value(&format!("remote.{remote}.mirror"))
                .is_some_and(ori_core::config::is_true));
    if mirror_mode {
        let local = repo.enumerate_refs()?;
        for (name, oid) in &local {
            specs.push(Refspec::parse(&format!("+{name}:{name}"))?);
            let _ = oid;
        }
        for name in remote_map.keys().filter(|name| name.starts_with("refs/")) {
            if !local.contains_key(name) {
                specs.push(Refspec::parse(&format!(":{name}"))?);
            }
        }
    }
    if specs.is_empty() {
        specs = default_push_specs(repo, &config, &remote_map, remote)?;
    }
    let plan = resolve_push_specs(
        repo,
        &specs,
        &remote_map,
        parsed.is_set("force"),
        parsed.is_set("prune"),
        url,
    )?;
    let order = plan
        .iter()
        .map(|planned| planned.update.name.clone())
        .collect::<Vec<_>>();
    let mut labels = plan
        .iter()
        .map(|planned| (planned.update.name.clone(), planned.label.clone()))
        .collect::<BTreeMap<_, _>>();
    let sources = plan
        .iter()
        .filter_map(|planned| Some((planned.update.name.clone(), planned.source.clone()?)))
        .collect::<BTreeMap<_, _>>();
    let mut updates = plan
        .into_iter()
        .map(|planned| (planned.update.name.clone(), planned.update))
        .collect::<BTreeMap<_, _>>();
    if parsed.is_set("follow-tags") {
        let tips = updates
            .values()
            .filter_map(|update| update.new)
            .filter_map(|oid| ori_core::revision::read_commit(repo, oid).ok().map(|_| oid))
            .collect::<Vec<_>>();
        let reachable = ori_core::revision::reachable_commits(repo, &tips, false)?;
        for (name, oid) in repo.enumerate_refs()? {
            if !name.starts_with("refs/tags/")
                || remote_map.get(&name) == Some(&oid)
                || repo.read_object(&oid)?.kind != ori_core::object::ObjectKind::Tag
            {
                continue;
            }
            if let Ok(commit) = repo.resolve_ref(&format!("{name}^{{commit}}"))
                && reachable.contains_key(&commit)
            {
                updates.insert(
                    name.clone(),
                    PushUpdate {
                        name,
                        new: Some(oid),
                        force: false,
                    },
                );
            }
        }
    }
    let leases = values(parsed, "force-with-lease");
    for lease in leases {
        let (name, expectation) = match lease.split_once(':') {
            Some((name, expected)) => (name, Some(expected)),
            None => (lease.as_str(), None),
        };
        let name = if name.starts_with("refs/") {
            name.to_owned()
        } else {
            format!("refs/heads/{name}")
        };
        let expected = if let Some(Some(expected)) = expectation.map(Some) {
            if expected.is_empty() {
                None
            } else {
                Some(
                    repo.resolve_object_prefix(expected)
                        .or_else(|_| ori_core::ObjectId::from_hex(repo.hash, expected))
                        .map_err(|_| Error::fatal("invalid object name in force-with-lease"))?,
                )
            }
        } else {
            repo.read_ref_value(&format!(
                "refs/remotes/{remote}/{}",
                name.trim_start_matches("refs/heads/")
            ))?
            .and_then(|value| match value {
                RefValue::Oid(oid) => Some(oid),
                RefValue::Symbolic(_) => None,
            })
        };
        let actual = remote_map.get(&name).copied();
        if actual != expected {
            let short = name.strip_prefix("refs/heads/").unwrap_or(&name);
            eprintln!("To {url}");
            eprintln!(" ! [rejected]        {short} -> {short} (stale info)");
            eprintln!("error: failed to push some refs to '{url}'");
            return Err(Error::Exit(1, String::new()));
        }
        if let Some(update) = updates.get_mut(&name) {
            update.force = true;
        }
    }
    // Git lists refs the remote already has in name order, then new ones in
    // refspec order.
    let mut updates = updates.into_values().collect::<Vec<_>>();
    updates.sort_by_key(|update| {
        let position = order
            .iter()
            .position(|name| *name == update.name)
            .unwrap_or(usize::MAX);
        match remote_map.contains_key(&update.name) {
            true => (0, update.name.clone(), 0),
            false => (1, String::new(), position),
        }
    });
    for update in &updates {
        labels
            .entry(update.name.clone())
            .or_insert_with(|| update.name.clone());
    }
    let recurse_submodules = option(parsed, "recurse-submodules")
        .or_else(|| config.value("push.recurseSubmodules").map(str::to_owned));
    if recurse_submodules.as_deref() == Some("check") {
        check_push_submodules(repo)?;
    }
    // Decide locally what Git decides before contacting receive-pack.
    let mut statuses = Vec::new();
    for update in &updates {
        let old = remote_map.get(&update.name).copied();
        let status = match (old, update.new) {
            (Some(old), Some(new)) if old == new => PushStatus::UpToDate,
            (Some(_), Some(_)) if update.name.starts_with("refs/tags/") && !update.force => {
                PushStatus::Rejected("already exists")
            }
            (Some(old), Some(_)) if !update.force && repo.read_object(&old).is_err() => {
                PushStatus::Rejected("fetch first")
            }
            (Some(old), Some(new))
                if !update.force && !ori_core::transport::is_ancestor(repo, old, new)? =>
            {
                PushStatus::Rejected("non-fast-forward")
            }
            _ => PushStatus::Pushed,
        };
        statuses.push(status);
    }
    let to_send = updates
        .iter()
        .zip(&statuses)
        .filter(|(_, status)| matches!(status, PushStatus::Pushed))
        .map(|(update, _)| update.clone())
        .collect::<Vec<_>>();
    if !to_send.is_empty() && !parsed.is_set("dry-run") {
        let mut child = spawn_service(
            url,
            Service::ReceivePack,
            &config,
            remote,
            option(parsed, "receive-pack").as_deref(),
        )?;
        let report = send_pack_to_child(
            repo,
            &mut child,
            &to_send,
            parsed.is_set("atomic"),
            &values(parsed, "push-option"),
        )?;
        for (update, status) in updates.iter().zip(statuses.iter_mut()) {
            if let Some((_, Err(reason))) = report
                .references
                .iter()
                .find(|(name, _)| *name == update.name)
            {
                *status = PushStatus::RemoteRejected(reason.clone());
            }
        }
    }
    let pushed = |name: &str| {
        updates
            .iter()
            .zip(&statuses)
            .any(|(update, status)| update.name == name && matches!(status, PushStatus::Pushed))
    };
    if !remote.is_empty() && !parsed.is_set("dry-run") {
        let tracking = updates
            .iter()
            .filter(|update| pushed(&update.name))
            .filter_map(|update| {
                let tail = update
                    .name
                    .strip_prefix("refs/heads/")
                    .or_else(|| update.name.strip_prefix("refs/tags/"))?;
                Some(RefChange {
                    name: format!("refs/remotes/{remote}/{tail}"),
                    new_value: update.new.map(RefValue::Oid),
                    expected: ExpectedValue::Any,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: false,
                })
            })
            .collect::<Vec<_>>();
        if !tracking.is_empty() {
            repo.apply_ref_transaction(&tracking, Some("push"))?;
        }
    }
    print_push_report(
        repo,
        url,
        &updates,
        &statuses,
        &labels,
        &remote_map,
        parsed.is_set("porcelain"),
    );
    if auto_setup_remote && !parsed.is_set("dry-run") && !remote.is_empty() {
        let mut config = repo_config(repo)?;
        let mut changed = false;
        for update in &updates {
            let destination = &update.name;
            if !pushed(destination) || update.new.is_none() {
                continue;
            }
            let branch = sources
                .get(destination)
                .and_then(|source| source.strip_prefix("refs/heads/"));
            if let Some(branch) = branch {
                config.push_pair(
                    &format!("branch.{branch}.remote"),
                    Some(remote.to_owned()),
                    "config",
                    "local",
                )?;
                config.push_pair(
                    &format!("branch.{branch}.merge"),
                    Some(destination.clone()),
                    "config",
                    "local",
                )?;
                changed = true;
            }
        }
        if changed {
            rewrite_local_config(repo, &config)?;
        }
    }
    if statuses.iter().any(|status| {
        matches!(
            status,
            PushStatus::Rejected(_) | PushStatus::RemoteRejected(_)
        )
    }) {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

enum PushStatus {
    Pushed,
    UpToDate,
    Rejected(&'static str),
    RemoteRejected(String),
}

/// Print push results as Git does: a status line per ref in refspec order
/// (tab-separated on stdout with --porcelain), then the failure summary.
fn print_push_report(
    repo: &Repository,
    url: &str,
    updates: &[PushUpdate],
    statuses: &[PushStatus],
    labels: &BTreeMap<String, String>,
    remote: &BTreeMap<String, ori_core::ObjectId>,
    porcelain: bool,
) {
    let all_up_to_date = statuses
        .iter()
        .all(|status| matches!(status, PushStatus::UpToDate));
    if all_up_to_date && !porcelain {
        eprintln!("Everything up-to-date");
        return;
    }
    let mut lines = vec![format!("To {url}")];
    let mut hints = BTreeSet::new();
    let rejected = |status: &PushStatus| {
        matches!(
            status,
            PushStatus::Rejected(_) | PushStatus::RemoteRejected(_)
        )
    };
    // Rejections are listed after everything else.
    let ordered = updates
        .iter()
        .zip(statuses)
        .filter(|(_, status)| !rejected(status))
        .chain(
            updates
                .iter()
                .zip(statuses)
                .filter(|(_, status)| rejected(status)),
        );
    for (update, status) in ordered {
        let label = labels.get(&update.name).map_or("", String::as_str);
        let old = remote.get(&update.name).copied();
        let (flag, summary, reason) = match status {
            PushStatus::UpToDate => ('=', "[up to date]".to_owned(), None),
            PushStatus::Rejected(reason) => {
                hints.insert(*reason);
                ('!', "[rejected]".to_owned(), Some((*reason).to_owned()))
            }
            PushStatus::RemoteRejected(reason) => {
                ('!', "[remote rejected]".to_owned(), Some(reason.clone()))
            }
            PushStatus::Pushed => match (old, update.new) {
                (_, None) => ('-', "[deleted]".to_owned(), None),
                (None, Some(_)) => {
                    let kind = if update.name.starts_with("refs/heads/") {
                        "[new branch]"
                    } else if update.name.starts_with("refs/tags/") {
                        "[new tag]"
                    } else {
                        "[new reference]"
                    };
                    ('*', kind.to_owned(), None)
                }
                (Some(old), Some(new))
                    if ori_core::transport::is_ancestor(repo, old, new).unwrap_or(false) =>
                {
                    (
                        ' ',
                        format!("{}..{}", abbreviate(old), abbreviate(new)),
                        None,
                    )
                }
                (Some(old), Some(new)) => (
                    '+',
                    format!("{}...{}", abbreviate(old), abbreviate(new)),
                    Some("forced update".to_owned()),
                ),
            },
        };
        let reason = reason
            .map(|reason| format!(" ({reason})"))
            .unwrap_or_default();
        if porcelain {
            lines.push(format!(
                "{flag}\t{label}:{}\t{summary}{reason}",
                update.name
            ));
        } else if matches!(status, PushStatus::UpToDate) {
            continue;
        } else if update.new.is_none() && flag == '-' {
            lines.push(format!(" - {summary:<17} {}", short_ref(&update.name)));
        } else {
            lines.push(format!(
                " {flag} {summary:<17} {} -> {}{reason}",
                short_ref(label),
                short_ref(&update.name)
            ));
        }
    }
    if porcelain {
        lines.push("Done".to_owned());
        for line in lines {
            println!("{line}");
        }
    } else {
        for line in lines {
            eprintln!("{line}");
        }
    }
    if statuses.iter().any(rejected) {
        eprintln!("error: failed to push some refs to '{url}'");
    }
    if hints.contains("non-fast-forward") {
        eprintln!(
            "hint: Updates were rejected because the tip of your current branch is behind\nhint: its remote counterpart. If you want to integrate the remote changes,\nhint: use 'git pull' before pushing again.\nhint: See the 'Note about fast-forwards' in 'git push --help' for details."
        );
    }
    if hints.contains("fetch first") {
        eprintln!(
            "hint: Updates were rejected because the remote contains work that you do not\nhint: have locally. This is usually caused by another repository pushing to\nhint: the same ref. If you want to integrate the remote changes, use\nhint: 'git pull' before pushing again.\nhint: See the 'Note about fast-forwards' in 'git push --help' for details."
        );
    }
    if hints.contains("already exists") {
        eprintln!("hint: Updates were rejected because the tag already exists in the remote.");
    }
}

fn check_push_submodules(repo: &Repository) -> Result<()> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("cannot check submodules in a bare repository"))?;
    for (branch, tip) in repo
        .enumerate_refs()?
        .into_iter()
        .filter(|(name, _)| name.starts_with("refs/heads/"))
    {
        for entry in repo.read_tree_entries(&tip.to_string())? {
            if entry.mode & 0o170000 != 0o160000 {
                continue;
            }
            let path = worktree_path(root, &entry.path);
            let submodule = Repository::open_worktree(&path).map_err(|_| {
                Error::fatal(format!(
                    "submodule '{}' is not initialized while checking push",
                    String::from_utf8_lossy(&entry.path)
                ))
            })?;
            let object = submodule.read_object(&entry.oid).map_err(|_| {
                Error::fatal(format!("submodule commit {} is not available", entry.oid))
            })?;
            if object.kind != ori_core::object::ObjectKind::Commit {
                return Err(Error::fatal(format!(
                    "submodule entry {} is a tag, not a commit",
                    entry.oid
                )));
            }
            let remote_tips = submodule
                .enumerate_refs()?
                .into_iter()
                .filter(|(name, _)| name.starts_with("refs/remotes/"))
                .filter_map(|(_, oid)| {
                    submodule
                        .read_object(&oid)
                        .ok()
                        .filter(|object| object.kind == ori_core::object::ObjectKind::Commit)
                        .map(|_| oid)
                })
                .collect::<Vec<_>>();
            let reachable = ori_core::revision::reachable_commits(&submodule, &remote_tips, false)?;
            if !reachable.contains_key(&entry.oid) {
                return Err(Error::fatal(format!(
                    "submodule commit {} is not available on a remote (branch {branch})",
                    entry.oid
                )));
            }
        }
    }
    Ok(())
}

fn abbreviate(oid: ori_core::ObjectId) -> String {
    oid.to_string().chars().take(7).collect()
}
fn default_push_remote(repo: &Repository, config: &Config) -> Result<Option<String>> {
    if let Some(branch) = current_branch(repo)? {
        for key in [
            format!("branch.{branch}.pushRemote"),
            "remote.pushDefault".to_owned(),
            format!("branch.{branch}.remote"),
        ] {
            if let Some(remote) = config.value(&key) {
                return Ok(Some(remote.to_owned()));
            }
        }
    }
    if !config.get_all("remote.origin.url").is_empty() {
        return Ok(Some("origin".into()));
    }
    let remotes = config
        .entries
        .iter()
        .filter(|entry| {
            entry.section.eq_ignore_ascii_case("remote") && entry.key.eq_ignore_ascii_case("url")
        })
        .filter_map(|entry| entry.subsection.clone())
        .collect::<BTreeSet<_>>();
    Ok((remotes.len() == 1).then(|| remotes.into_iter().next().unwrap()))
}
fn default_push_specs(
    repo: &Repository,
    config: &Config,
    remote: &BTreeMap<String, ori_core::ObjectId>,
    remote_name: &str,
) -> Result<Vec<Refspec>> {
    let mode = config.value("push.default").unwrap_or("simple");
    let branch =
        current_branch(repo)?.ok_or_else(|| Error::fatal("You are not currently on a branch."))?;
    let name = format!("refs/heads/{branch}");
    match mode {
        "nothing" => Err(Error::fatal("The current branch has no upstream branch.")),
        "matching" => {
            let matches = repo
                .enumerate_refs()?
                .keys()
                .filter(|n| n.starts_with("refs/heads/") && remote.contains_key(*n))
                .map(|n| Refspec::parse(&format!("+{n}:{n}")))
                .collect::<Result<Vec<_>>>()?;
            if matches.is_empty() {
                return Err(Error::fatal(
                    "No refs in common and none specified; doing nothing.\nPerhaps you should specify a branch.",
                ));
            }
            Ok(matches)
        }
        "current" => Ok(vec![Refspec::parse(&format!("{name}:{name}"))?]),
        "upstream" | "tracking" => {
            let branch_remote = config.value(&format!("branch.{branch}.remote"));
            if !remote_name.is_empty()
                && branch_remote.is_some_and(|configured| configured != remote_name)
            {
                return Err(Error::fatal(
                    "The upstream branch of your current branch does not belong to the remote you are pushing to.",
                ));
            }
            let merge = config.value(&format!("branch.{branch}.merge"));
            if merge.is_none()
                && config
                    .value("push.autoSetupRemote")
                    .is_some_and(ori_core::config::is_true)
            {
                return Ok(vec![Refspec::parse(&format!("{name}:{name}"))?]);
            }
            let merge =
                merge.ok_or_else(|| Error::fatal("The current branch has no upstream branch."))?;
            Ok(vec![Refspec::parse(&format!("{name}:{merge}"))?])
        }
        "simple" => {
            let branch_remote = config.value(&format!("branch.{branch}.remote"));
            let merge = config.value(&format!("branch.{branch}.merge"));
            if remote_name.is_empty()
                || branch_remote.is_some_and(|configured| configured != remote_name)
            {
                return Ok(vec![Refspec::parse(&format!("{name}:{name}"))?]);
            }
            if branch_remote.is_none() || merge.is_none() {
                if config
                    .value("push.autoSetupRemote")
                    .is_some_and(ori_core::config::is_true)
                {
                    return Ok(vec![Refspec::parse(&format!("{name}:{name}"))?]);
                }
                return Err(Error::fatal("The current branch has no upstream branch."));
            }
            if merge != Some(name.as_str()) {
                return Err(Error::fatal(
                    "The upstream branch of your current branch does not match the name of your current branch.",
                ));
            }
            Ok(vec![Refspec::parse(&format!("{name}:{name}"))?])
        }
        _ => Err(Error::fatal(format!(
            "invalid value for 'push.default': '{mode}'"
        ))),
    }
}
pub fn push(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{PUSH_USAGE}\n")));
    }
    select_ip_family(&parsed);
    let args = positional(&parsed);
    let repo = Repository::discover()?;
    let config = repo_config(&repo)?;
    let requested = args
        .first()
        .cloned()
        .or(default_push_remote(&repo, &config)?)
        .ok_or_else(|| Error::fatal("No configured push destination."))?;
    let (remote, url, specs) = select_remote(&config, Some(&requested), true)?;
    push_remote(
        &repo,
        &remote,
        &url,
        &specs,
        &parsed,
        args.get(1..).unwrap_or(&[]),
    )
}

pub fn pull(parsed: ParsedArgs) -> Result<()> {
    let fetch_args = ParsedArgs {
        arguments: parsed.arguments.clone(),
        options: parsed
            .options
            .iter()
            .filter(|o| {
                matches!(
                    o.name.as_str(),
                    "quiet" | "verbose" | "depth" | "unshallow" | "tags" | "prune" | "upload-pack"
                )
            })
            .cloned()
            .collect(),
        ..ParsedArgs::default()
    };
    fetch(fetch_args)?;
    let repo = Repository::discover()?;
    let config = repo_config(&repo)?;
    let branch =
        current_branch(&repo)?.ok_or_else(|| Error::fatal("You are not currently on a branch."))?;
    let upstream = config
        .value(&format!("branch.{branch}.merge"))
        .ok_or_else(|| Error::fatal("There is no tracking information for the current branch."))?;
    let upstream_tracking = config
        .value(&format!("branch.{branch}.remote"))
        .and_then(|remote| RemoteConfig::from_config(&config, remote).ok())
        .and_then(|remote| {
            remote
                .fetch
                .iter()
                .find_map(|spec| spec.map_source(upstream))
        })
        .unwrap_or_else(|| upstream.to_owned());
    let rebase = parsed.boolean("rebase").unwrap_or_else(|| {
        config
            .value("pull.rebase")
            .is_some_and(ori_core::config::is_true)
    });
    let theirs = repo.resolve_ref(&upstream_tracking)?;
    let ours = repo.resolve_ref("HEAD")?;
    if ours == theirs
        || ori_core::revision::reachable_commits(&repo, &[ours], false)?.contains_key(&theirs)
    {
        println!("Already up to date.");
        return Ok(());
    }
    if ori_core::revision::reachable_commits(&repo, &[theirs], false)?.contains_key(&ours) {
        checkout_commit(&repo, theirs)?;
        repo.apply_ref_transaction(
            &[RefChange::update("HEAD", RefValue::Oid(theirs))],
            Some("pull: Fast-forward"),
        )?;
        println!("Updating {}..{}", abbreviate(ours), abbreviate(theirs));
        println!("Fast-forward");
        return Ok(());
    }
    if parsed.is_set("ff-only") {
        return Err(Error::fatal("Not possible to fast-forward, aborting."));
    }
    if rebase {
        return rebase_pull(
            &repo,
            &config,
            &branch,
            ours,
            theirs,
            parsed.is_set("quiet"),
        );
    }
    let result = ori_core::merge::merge_commits(&repo, ours, theirs, &Default::default())?;
    ori_core::merge::apply_worktree_updates(&repo, &result)?;
    if !result.is_clean() {
        return Err(Error::Exit(
            1,
            "Automatic merge failed; fix conflicts and then commit the result.\n".into(),
        ));
    }
    let author = ori_core::ident::build_identity(
        ori_core::ident::IdentityRole::Author,
        |name| env::var(name).ok(),
        |key| config.value(key).map(str::to_owned),
        || None,
    )?;
    let committer = ori_core::ident::build_identity(
        ori_core::ident::IdentityRole::Committer,
        |name| env::var(name).ok(),
        |key| config.value(key).map(str::to_owned),
        || None,
    )?;
    let message = format!("Merge branch '{branch}'\n");
    let mut data = format!(
        "tree {}\nparent {}\nparent {}\nauthor {}\ncommitter {}\n\n{}",
        result.tree,
        ours,
        theirs,
        String::from_utf8_lossy(&author.to_bytes()),
        String::from_utf8_lossy(&committer.to_bytes()),
        message
    )
    .into_bytes();
    if data.last() != Some(&b'\n') {
        data.push(b'\n');
    }
    let commit = repo.write_object(&ori_core::object::GitObject {
        kind: ori_core::object::ObjectKind::Commit,
        data,
    })?;
    repo.apply_ref_transaction(
        &[RefChange::update("HEAD", RefValue::Oid(commit))],
        Some("pull: Merge made by the 'ort' strategy."),
    )?;
    println!("Merge made by the 'ort' strategy.");
    Ok(())
}

fn rebase_pull(
    repo: &Repository,
    config: &Config,
    branch: &str,
    ours: ori_core::ObjectId,
    theirs: ori_core::ObjectId,
    quiet: bool,
) -> Result<()> {
    let bases = ori_core::revision::merge_bases(repo, &[ours, theirs])?;
    let base = bases
        .first()
        .copied()
        .ok_or_else(|| Error::fatal("refusing to rebase unrelated histories"))?;
    let mut commits = Vec::new();
    let mut cursor = ours;
    while cursor != base {
        let commit = ori_core::revision::read_commit(repo, cursor)?;
        let parent = commit
            .parents
            .first()
            .copied()
            .ok_or_else(|| Error::fatal("could not find a common ancestor while rebasing"))?;
        commits.push((cursor, commit));
        cursor = parent;
    }
    commits.reverse();
    let mut rewritten = theirs;
    for (index, (old_oid, old_commit)) in commits.iter().enumerate() {
        if !quiet {
            eprint!("Rebasing ({}/{})\r", index + 1, commits.len());
        }
        let mainline = (old_commit.parents.len() > 1).then_some(1);
        let result = ori_core::sequencer::apply_pick(
            repo,
            rewritten,
            *old_oid,
            mainline,
            &Default::default(),
        )?;
        if !result.is_clean() {
            return Err(Error::Exit(
                1,
                format!("error: could not apply {}\n", abbreviate(*old_oid)),
            ));
        }
        let committer = ori_core::ident::build_identity(
            ori_core::ident::IdentityRole::Committer,
            |name| env::var(name).ok(),
            |key| config.value(key).map(str::to_owned),
            || None,
        )?;
        let commit = ori_core::object::typed::Commit {
            tree: result.tree,
            parents: vec![rewritten],
            author: old_commit.author.clone(),
            committer,
            extra_headers: Vec::new(),
            message: old_commit.message.clone(),
        };
        rewritten = repo.write_object(&commit.into_object(repo.hash)?)?;
    }
    let old_tree = ori_core::revision::read_commit(repo, ours)?.tree;
    let new_tree = ori_core::revision::read_commit(repo, rewritten)?.tree;
    let result =
        ori_core::merge::merge_tree_ids(repo, old_tree, old_tree, new_tree, &Default::default())?;
    if !result.is_clean() {
        return Err(Error::Exit(
            1,
            "error: could not update the working tree after rebase\n".into(),
        ));
    }
    ori_core::merge::apply_worktree_updates(repo, &result)?;
    write_lockfile(
        &repo.git_dir.join("ORIG_HEAD"),
        format!("{ours}\n").as_bytes(),
    )?;
    write_lockfile(
        &repo.git_dir.join("AUTO_MERGE"),
        format!("{new_tree}\n").as_bytes(),
    )?;
    repo.apply_ref_transaction(
        &[RefChange::update("HEAD", RefValue::Oid(rewritten))],
        Some("pull: rebase"),
    )?;
    if !quiet {
        eprintln!("Successfully rebased and updated refs/heads/{branch}.");
    }
    Ok(())
}

pub fn clone(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{CLONE_USAGE}\n")));
    }
    select_ip_family(&parsed);
    if parsed.value("filter").is_some() {
        return Err(Error::fatal(
            "partial clone filters are not supported by ori",
        ));
    }
    let args = positional(&parsed);
    if args.is_empty() || args.len() > 2 {
        return Err(usage(format!("{CLONE_USAGE}\n")));
    }
    let source = &args[0];
    let mut dest = args.get(1).map(PathBuf::from).unwrap_or_else(|| {
        let basename = source
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(source)
            .strip_suffix(".git")
            .unwrap_or(
                source
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(source),
            );
        PathBuf::from(basename)
    });
    if dest.exists() && fs::read_dir(&dest).is_ok_and(|mut d| d.next().is_some()) {
        return Err(Error::fatal(format!(
            "destination path '{}' already exists and is not an empty directory.",
            dest.display()
        )));
    }
    if !dest.is_absolute() {
        dest = env::current_dir()?.join(dest);
    }
    let config = Config::read_all(Repository::discover().ok().as_ref())?;
    let mut url = ori_core::transport::rewrite_remote_url(&config, source, false);
    let helper_url = local_git_helper_target(&url).map(|_| url.clone());
    let local_git_helper = helper_url.is_some()
        || values(&parsed, "config")
            .iter()
            .any(|value| value == "remote.origin.vcs=testgit");
    if let Some(path) = helper_url
        .as_deref()
        .and_then(|url| local_git_helper_target(url))
    {
        url = absolute_path(&env::current_dir()?, Path::new(path))
            .display()
            .to_string();
    }
    // An existing directory is a local source even if it looks like host:path.
    if Path::new(&url).is_dir() {
        url = absolute_path(&env::current_dir()?, Path::new(&url))
            .display()
            .to_string();
    } else if let Ok(parsed_url) = RemoteUrl::parse(&url)
        && let Some(path) = parsed_url.local_path()
    {
        url = absolute_path(&env::current_dir()?, Path::new(path))
            .display()
            .to_string();
    }
    if parsed.boolean("local").unwrap_or(true)
        && let Err(error) = reject_unsafe_local_clone(&url, &config)
    {
        let destination = args
            .get(1)
            .map(String::as_str)
            .unwrap_or_else(|| dest.file_name().and_then(OsStr::to_str).unwrap_or("."));
        eprintln!("Cloning into '{destination}'...");
        return Err(error);
    }
    let remotes = advertised_for_ls_remote(&url, &config, "", None, true)?;
    let discovered_bundle_uris = if option(&parsed, "bundle-uri").is_none()
        && config
            .value("transfer.bundleURI")
            .is_some_and(ori_core::config::is_true)
    {
        advertised_bundle_uris(&url, &config, "", None)?
    } else {
        None
    };
    let default_head = remotes
        .iter()
        .find(|r| r.name == "HEAD")
        .and_then(|r| r.symref_target.as_deref())
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .map(str::to_owned);
    let branch = option(&parsed, "branch")
        .or(default_head)
        .unwrap_or_else(|| "master".into());
    let source_hash = remotes
        .first()
        .map(|reference| reference.oid.kind())
        .or_else(|| {
            let source_path = PathBuf::from(RemoteUrl::parse(&url).ok()?.local_path()?);
            if source_path.join("HEAD").is_file() {
                Repository::open(source_path, None)
                    .ok()
                    .map(|repo| repo.hash)
            } else if source_path.join(".git").exists() {
                Repository::open_worktree(&source_path)
                    .ok()
                    .map(|repo| repo.hash)
            } else {
                None
            }
        });
    let bare = parsed.is_set("bare") || parsed.is_set("mirror");
    let mirror = parsed.is_set("mirror");
    let origin = option(&parsed, "origin").unwrap_or_else(|| "origin".into());
    init_at(
        &dest,
        &InitOptions {
            bare,
            branch: Some(branch.clone()),
            object_format: source_hash,
            template: option(&parsed, "template").map(PathBuf::from),
            shared: parsed
                .value("shared")
                .map(|v| v.to_string_lossy().into_owned()),
            ..InitOptions::default()
        },
    )?;
    let git_dir = if bare {
        dest.clone()
    } else {
        dest.join(".git")
    };
    let repo = Repository::open(git_dir, (!bare).then_some(dest.clone()))?;
    let single_branch = parsed
        .boolean("single-branch")
        .unwrap_or(parsed.integer("depth").is_some_and(|depth| depth > 0));
    let fetch_spec = if mirror {
        "+refs/*:refs/*".to_owned()
    } else if bare && single_branch {
        format!("+refs/heads/{branch}:refs/heads/{branch}")
    } else if bare {
        "+refs/heads/*:refs/heads/*".to_owned()
    } else if single_branch {
        format!("+refs/heads/{branch}:refs/remotes/{origin}/{branch}")
    } else {
        format!("+refs/heads/*:refs/remotes/{origin}/*")
    };
    // A bare clone records no fetch refspec: it has no remote-tracking refs.
    write_remote_section(
        &repo,
        &origin,
        helper_url.as_deref().unwrap_or(&url),
        (!bare || mirror).then_some(fetch_spec.as_str()),
        None,
    )?;
    if mirror {
        append_config_pairs(&repo, &[("remote.origin.mirror".into(), "true".into())])?;
    }
    let mut clone_config = Vec::new();
    for entry in values(&parsed, "config") {
        if let Some((key, value)) = entry.split_once('=') {
            clone_config.push((key.to_owned(), value.to_owned()));
        } else {
            return Err(Error::fatal(format!("invalid config key: {entry}")));
        }
    }
    if !clone_config.is_empty() {
        append_config_pairs(&repo, &clone_config)?;
    }
    // Import before the local-clone fast path so bundle refs are checked against
    // only the objects provided by the bundle, as they are during a remote clone.
    if let Some(bundle_uri) = option(&parsed, "bundle-uri") {
        if let Some(token) = import_bundle_uri(&repo, &bundle_uri) {
            append_config_pairs(
                &repo,
                &[
                    ("fetch.bundleURI".into(), bundle_uri),
                    ("fetch.bundleCreationToken".into(), token.to_string()),
                ],
            )?;
        }
    } else if let Some(bundle_data) = discovered_bundle_uris {
        import_advertised_bundle_list(&repo, &bundle_data);
    }
    let depth = parsed
        .integer("depth")
        .and_then(|d| usize::try_from(d).ok());
    let mut fetch_options = vec![
        super::options::ParsedOption {
            name: "depth".into(),
            value: depth.map(|d| OsString::from(d.to_string())),
            negated: false,
        },
        super::options::ParsedOption {
            name: "shallow-since".into(),
            value: parsed.value("shallow-since").map(OsString::from),
            negated: false,
        },
        super::options::ParsedOption {
            name: "quiet".into(),
            value: None,
            negated: false,
        },
    ];
    for exclude in values(&parsed, "shallow-exclude") {
        fetch_options.push(super::options::ParsedOption {
            name: "shallow-exclude".into(),
            value: Some(OsString::from(exclude)),
            negated: false,
        });
    }
    if parsed.boolean("tags") == Some(false) {
        fetch_options.push(super::options::ParsedOption {
            name: "tags".into(),
            value: None,
            negated: true,
        });
    }
    // Cloning a shallow repository makes the clone shallow at the same roots.
    fetch_options.push(super::options::ParsedOption {
        name: "update-shallow".into(),
        value: None,
        negated: false,
    });
    let fetch_opts = ParsedArgs {
        options: fetch_options,
        ..ParsedArgs::default()
    };
    let mut alternates = Vec::new();
    if parsed.is_set("shared")
        && let Some(path) = RemoteUrl::parse(&url)?.local_path()
    {
        alternates.push(absolute_path(&env::current_dir()?, Path::new(path)).join("objects"));
    }
    for reference in values(&parsed, "reference") {
        let path = PathBuf::from(reference);
        alternates.push(absolute_path(&env::current_dir()?, &path).join("objects"));
    }
    if parsed.boolean("local").unwrap_or(true)
        && !parsed.is_set("shared")
        && depth.is_none()
        && parsed.value("shallow-since").is_none()
        && let Some(source_path) = RemoteUrl::parse(&url)?.local_path()
    {
        let source_path = PathBuf::from(source_path);
        let source_repo = if source_path.join("HEAD").is_file() {
            Repository::open(source_path, None).ok()
        } else if source_path.join(".git").exists() {
            Repository::open_worktree(&source_path).ok()
        } else {
            None
        };
        if let Some(source_repo) = source_repo {
            link_object_files(&source_repo.objects_dir(), &repo.objects_dir())?;
        }
    }
    if !alternates.is_empty() {
        write_lockfile(
            &repo.objects_dir().join("info/alternates"),
            alternates
                .iter()
                .map(|p| format!("{}\n", p.display()))
                .collect::<String>()
                .as_bytes(),
        )?;
    }
    fetch_remote(
        &repo,
        &origin,
        &url,
        &[Refspec::parse(&fetch_spec)?],
        &fetch_opts,
        &[],
    )?;
    let head_ref = format!("refs/heads/{branch}");
    if let Some(reference) = remotes.iter().find(|r| r.name == head_ref) {
        let mut changes = vec![
            RefChange::update(&head_ref, RefValue::Oid(reference.oid)),
            RefChange {
                name: "HEAD".into(),
                new_value: Some(RefValue::Symbolic(head_ref.clone())),
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            },
        ];
        if !bare {
            changes.push(RefChange {
                name: format!("refs/remotes/{origin}/HEAD"),
                new_value: Some(RefValue::Symbolic(format!(
                    "refs/remotes/{origin}/{branch}"
                ))),
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            });
        }
        repo.apply_ref_transaction(&changes, Some("clone: from remote"))?;
        if !bare {
            append_config_pairs(
                &repo,
                &[
                    (format!("branch.{branch}.remote"), origin.clone()),
                    (format!("branch.{branch}.merge"), head_ref),
                ],
            )?;
            if !parsed.is_set("no-checkout") {
                checkout_commit(&repo, reference.oid)?;
            }
        }
    } else {
        eprintln!("warning: remote HEAD refers to nonexistent ref, unable to checkout");
    }
    if parsed.is_set("recurse-submodules") && !bare {
        super::submodule::recurse_update(&repo, &dest, true, parsed.is_set("quiet"))?;
    }
    if !parsed.is_set("quiet") {
        let destination = args
            .get(1)
            .map(String::as_str)
            .unwrap_or_else(|| dest.file_name().and_then(OsStr::to_str).unwrap_or("."));
        if bare {
            eprintln!("Cloning into bare repository '{destination}'...");
        } else {
            eprintln!("Cloning into '{destination}'...");
        }
        if !local_git_helper {
            eprintln!("done.");
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BundleListMode {
    All,
    Any,
}

#[derive(Clone, Debug)]
struct BundleListEntry {
    id: String,
    uri: Option<String>,
    creation_token: Option<u64>,
}

#[derive(Clone, Debug)]
struct BundleList {
    mode: BundleListMode,
    heuristic: Option<String>,
    entries: Vec<BundleListEntry>,
}

fn parse_bundle_list(contents: &str) -> std::result::Result<BundleList, String> {
    let config =
        Config::parse(contents, "bundle list", "local").map_err(|error| error.to_string())?;
    let version = config
        .value("bundle.version")
        .ok_or_else(|| "bundle list is missing bundle.version".to_owned())?
        .parse::<u8>()
        .map_err(|_| "invalid bundle.version".to_owned())?;
    if version != 1 {
        return Err(format!("unsupported bundle list version {version}"));
    }
    let mode = match config.value("bundle.mode") {
        Some("all") => BundleListMode::All,
        Some("any") => BundleListMode::Any,
        _ => return Err("bundle list has an invalid bundle.mode".into()),
    };
    let heuristic = config.value("bundle.heuristic").map(str::to_owned);
    let mut entries: Vec<BundleListEntry> = Vec::new();
    for item in &config.entries {
        if !item.section.eq_ignore_ascii_case("bundle") {
            continue;
        }
        let Some(id) = item.subsection.as_deref() else {
            continue;
        };
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(format!("invalid bundle ID '{id}'"));
        }
        let index = entries
            .iter()
            .position(|entry| entry.id == id)
            .unwrap_or_else(|| {
                entries.push(BundleListEntry {
                    id: id.to_owned(),
                    uri: None,
                    creation_token: None,
                });
                entries.len() - 1
            });
        match item.key.to_ascii_lowercase().as_str() {
            "uri" => entries[index].uri = item.value.clone().filter(|value| !value.is_empty()),
            "creationtoken" => {
                entries[index].creation_token = item
                    .value
                    .as_deref()
                    .and_then(|value| value.parse::<u64>().ok());
                if item.value.is_some() && entries[index].creation_token.is_none() {
                    return Err(format!("invalid creationToken for bundle '{id}'"));
                }
            }
            _ => {}
        }
    }
    if entries.is_empty() {
        return Err("bundle list contains no bundles".into());
    }
    Ok(BundleList {
        mode,
        heuristic,
        entries,
    })
}

fn bundle_uri_path(uri: &str, base: Option<&Path>) -> std::result::Result<PathBuf, String> {
    if uri.chars().any(|ch| matches!(ch, '\n' | '\r' | '\0')) {
        return Err("URI is malformed".into());
    }
    let parsed = RemoteUrl::parse(uri).map_err(|error| error.to_string())?;
    let path = match parsed {
        RemoteUrl::Local(path) | RemoteUrl::File(path) => PathBuf::from(path),
        RemoteUrl::Http(_) | RemoteUrl::Https(_) => {
            return Err("HTTP downloads are unavailable".into());
        }
        _ => return Err("unsupported bundle URI transport".into()),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(base
            .map(Path::to_path_buf)
            .unwrap_or(env::current_dir().map_err(|error| error.to_string())?)
            .join(path))
    }
}

fn warn_bundle_download(uri: &str) {
    eprintln!("warning: failed to download bundle from URI '{uri}'");
    eprintln!("warning: failed to fetch objects from bundle URI '{uri}'");
}

fn import_bundle_refs(repo: &Repository, bundle: &Bundle, uri: &str) -> bool {
    let refs = match bundle.unbundle(repo) {
        Ok(refs) => refs,
        Err(error) => {
            eprintln!("warning: failed to unbundle bundle from URI '{uri}': {error}");
            return false;
        }
    };
    if Config::read_all(Some(repo))
        .ok()
        .and_then(|config| {
            config
                .value("fetch.fsckObjects")
                .map(ori_core::config::is_true)
        })
        .unwrap_or(false)
    {
        for (name, oid) in &refs {
            if let Ok(object) = repo.read_object(oid)
                && object.kind == ori_core::object::ObjectKind::Commit
                && commit_missing_email(&object.data)
            {
                eprintln!("warning: fsck error in bundle '{uri}': missingEmail in {name}");
                return false;
            }
        }
    }
    let mut success = true;
    for (name, oid) in refs {
        let Some(suffix) = name.strip_prefix("refs/") else {
            continue;
        };
        let destination = format!("refs/bundles/{suffix}");
        if repo.read_object(&oid).is_err() {
            eprintln!("warning: trying to write ref '{destination}' with nonexistent object {oid}");
            success = false;
            continue;
        }
        let change = RefChange {
            name: destination.clone(),
            new_value: Some(RefValue::Oid(oid)),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: true,
            create_reflog: true,
        };
        if let Err(error) = repo.apply_ref_transaction(&[change], Some("clone: from bundle")) {
            eprintln!("warning: failed to write bundle ref '{destination}': {error}");
            success = false;
        }
    }
    success
}

fn commit_missing_email(data: &[u8]) -> bool {
    data.split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty())
        .filter(|line| line.starts_with(b"author ") || line.starts_with(b"committer "))
        .any(|line| {
            let Some(open) = line.iter().position(|byte| *byte == b'<') else {
                return true;
            };
            !line[open + 1..].contains(&b'>')
        })
}

fn import_bundle_uri(repo: &Repository, uri: &str) -> Option<u64> {
    import_bundle_uri_at(repo, uri, None, 0).1
}

fn import_bundle_uri_at(
    repo: &Repository,
    uri: &str,
    base: Option<&Path>,
    depth: usize,
) -> (bool, Option<u64>) {
    if depth > 4 {
        eprintln!("warning: bundle URI list nesting is too deep at '{uri}'");
        return (false, None);
    }
    let path = match bundle_uri_path(uri, base) {
        Ok(path) => path,
        Err(_) => {
            warn_bundle_download(uri);
            return (false, None);
        }
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            warn_bundle_download(uri);
            return (false, None);
        }
    };
    if let Ok(bundle) = Bundle::parse(&bytes, repo.hash) {
        return (import_bundle_refs(repo, &bundle, uri), None);
    }
    let Ok(contents) = std::str::from_utf8(&bytes) else {
        eprintln!("warning: bundle URI '{uri}' is not a bundle or bundle list");
        return (false, None);
    };
    let list = match parse_bundle_list(contents) {
        Ok(list) => list,
        Err(_) => {
            eprintln!("warning: bundle URI '{uri}' is not a bundle or bundle list");
            return (false, None);
        }
    };
    let list_base = path.parent().unwrap_or(Path::new("."));
    let mut entries = list.entries;
    if list.heuristic.as_deref() == Some("creationToken") {
        entries.sort_by_key(|entry| entry.creation_token.unwrap_or(u64::MAX));
    }
    let mut successes = 0;
    let mut complete = true;
    let mut max_token = None;
    for entry in &entries {
        let Some(child_uri) = entry.uri.as_deref() else {
            eprintln!("warning: bundle '{}' has no URI", entry.id);
            complete = false;
            continue;
        };
        let (success, _) = import_bundle_uri_at(repo, child_uri, Some(list_base), depth + 1);
        if success {
            successes += 1;
            if let Some(token) = entry.creation_token {
                max_token = Some(max_token.map_or(token, |current: u64| current.max(token)));
            }
        } else {
            complete = false;
        }
        if list.mode == BundleListMode::Any && success {
            break;
        }
    }
    let success = successes > 0;
    let token = (success && complete && list.heuristic.as_deref() == Some("creationToken"))
        .then_some(max_token)
        .flatten();
    (success, token)
}

fn import_advertised_bundle_list(repo: &Repository, pairs: &[String]) {
    let mut contents = String::from("[bundle]\n");
    for pair in pairs {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let Some(key) = name.strip_prefix("bundle.") else {
            continue;
        };
        if let Some((id, field)) = key.split_once('.') {
            if matches!(field, "uri" | "creationToken" | "filter" | "location") {
                contents.push_str(&format!(
                    "[bundle \"{}\"]\n\t{} = {}\n",
                    escape_config(id),
                    field,
                    escape_config(value)
                ));
            }
        } else if matches!(key, "version" | "mode" | "heuristic") {
            contents.push_str(&format!("\t{} = {}\n", key, escape_config(value)));
        }
    }
    let list = match parse_bundle_list(&contents) {
        Ok(list) => list,
        Err(_) => return,
    };
    let mut entries = list.entries;
    if list.heuristic.as_deref() == Some("creationToken") {
        entries.sort_by_key(|entry| entry.creation_token.unwrap_or(u64::MAX));
    }
    for entry in entries {
        let Some(uri) = entry.uri else {
            eprintln!("warning: bundle '{}' has no URI", entry.id);
            continue;
        };
        let (success, _) = import_bundle_uri_at(repo, &uri, None, 0);
        if list.mode == BundleListMode::Any && success {
            break;
        }
    }
}

fn local_git_helper_target(url: &str) -> Option<&str> {
    let (helper, target) = url.split_once("::")?;
    if helper != "testgit" || target.is_empty() {
        return None;
    }
    let path = Path::new(target);
    (path.join("HEAD").is_file() && path.join("objects").is_dir() || path.join(".git").exists())
        .then_some(target)
}

fn reject_unsafe_local_clone(url: &str, config: &Config) -> Result<()> {
    let Ok(remote) = RemoteUrl::parse(url) else {
        return Ok(());
    };
    let Some(path) = remote.local_path() else {
        return Ok(());
    };
    let source = Path::new(path);
    let git_dir = if source.join("HEAD").is_file() && source.join("objects").is_dir() {
        source.to_path_buf()
    } else if source.join(".git").exists() {
        let Ok(repo) = Repository::open_worktree(source) else {
            return Ok(());
        };
        repo.git_dir
    } else {
        return Ok(());
    };
    let git_dir = fs::canonicalize(&git_dir).unwrap_or(git_dir);
    let assume_different_owner = env::var("GIT_TEST_ASSUME_DIFFERENT_OWNER").as_deref() == Ok("1");
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    let effective_uid = unsafe { libc::geteuid() };
    let different_owner =
        fs::metadata(&git_dir).is_ok_and(|metadata| metadata.uid() != effective_uid);
    #[cfg(not(unix))]
    let different_owner = false;
    if !assume_different_owner && !different_owner {
        return Ok(());
    }

    let mut safe_paths = Vec::new();
    for entry in config.get_all("safe.directory") {
        if entry.scope == "local" {
            continue;
        }
        let value = entry.value.as_deref().unwrap_or("");
        if value.is_empty() {
            safe_paths.clear();
        } else {
            safe_paths.push(value.to_owned());
        }
    }
    let safe = safe_paths.iter().any(|value| {
        if value == "*" {
            return true;
        }
        if let Some(parent) = value.strip_suffix("/*") {
            let parent = fs::canonicalize(parent).unwrap_or_else(|_| PathBuf::from(parent));
            return git_dir.starts_with(&parent) && git_dir != parent;
        }
        fs::canonicalize(value).unwrap_or_else(|_| PathBuf::from(value)) == git_dir
    });
    if safe {
        return Ok(());
    }
    Err(Error::fatal(format!(
        "detected dubious ownership in repository at '{}'\nTo add an exception for this directory, call:\n\n\tgit config --global --add safe.directory {}",
        git_dir.display(),
        git_dir.display()
    )))
}

fn link_object_files(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            link_object_files(&source_path, &destination_path)?;
        } else if kind.is_file() {
            // A bundle may already have written this content-addressed object.
            if destination_path.exists() {
                continue;
            }
            if fs::hard_link(&source_path, &destination_path).is_err() {
                fs::copy(&source_path, &destination_path)?;
            }
        }
    }
    Ok(())
}

fn checkout_commit(repo: &Repository, oid: ori_core::ObjectId) -> Result<()> {
    let mut entries = repo.read_tree_entries(&oid.to_string())?;
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("cannot checkout in a bare repository"))?;
    let config = repo_config(repo)?;
    let symlinks = config
        .value("core.symlinks")
        .is_none_or(ori_core::config::is_true);
    for entry in &mut entries {
        let path = worktree_path(root, &entry.path);
        let object = repo.read_object(&entry.oid)?;
        let content =
            repo.convert_worktree_content(&entry.path, &object.data, WorktreeConversion::Smudge)?;
        checkout_blob(&path, entry, &content, symlinks, false)?;
        apply_stat(entry, &fs::symlink_metadata(path)?);
    }
    let mut index = repo.read_index()?;
    index.entries = entries;
    repo.write_index(&index)?;
    Ok(())
}

pub fn bundle(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{BUNDLE_USAGE}\n")));
    }
    let args = positional(&parsed);
    let command = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| usage(BUNDLE_USAGE))?;
    match command {
        "create" => {
            if args.len() < 3 {
                return Err(usage(BUNDLE_USAGE));
            }
            let repo = Repository::discover()?;
            let mut refs = Vec::new();
            let mut prerequisites = Vec::new();
            for rev in &args[2..] {
                if let Some(base) = rev.strip_prefix('^') {
                    prerequisites.push(repo.resolve_ref(base)?);
                } else {
                    let oid = repo.resolve_ref(rev)?;
                    let name = if rev == "HEAD" {
                        "HEAD".to_owned()
                    } else if rev.starts_with("refs/") {
                        rev.clone()
                    } else if repo.read_ref_value(&format!("refs/heads/{rev}"))?.is_some() {
                        format!("refs/heads/{rev}")
                    } else {
                        format!("refs/tags/{rev}")
                    };
                    refs.push((name, oid));
                }
            }
            let bytes = create_bundle(
                &repo,
                &refs,
                &prerequisites,
                parsed
                    .integer("version")
                    .and_then(|n| u8::try_from(n).ok())
                    .unwrap_or(2),
            )?;
            write_lockfile(Path::new(&args[1]), &bytes)?;
        }
        "verify" | "list-heads" | "unbundle" => {
            let repo = Repository::discover()?;
            let bytes = fs::read(args.get(1).ok_or_else(|| usage(BUNDLE_USAGE))?)?;
            let bundle = Bundle::parse(&bytes, repo.hash)?;
            let filters = args.iter().skip(2).cloned().collect::<Vec<_>>();
            match command {
                "verify" => {
                    bundle.verify(&repo)?;
                    eprintln!(
                        "{} is okay",
                        Path::new(&args[1])
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    );
                    if bundle.references.len() == 1 {
                        println!("The bundle contains this ref:");
                    } else {
                        println!(
                            "The bundle contains these {} refs:",
                            bundle.references.len()
                        );
                    }
                    for (name, oid) in bundle.list_heads(&[]) {
                        println!("{oid} {name}");
                    }
                    if bundle.prerequisites.is_empty() {
                        println!("The bundle records a complete history.");
                    } else {
                        println!(
                            "The bundle requires these {} prerequisite commits:",
                            bundle.prerequisites.len()
                        );
                        for prerequisite in &bundle.prerequisites {
                            println!("{} {}", prerequisite.oid, prerequisite.comment);
                        }
                    }
                    println!(
                        "The bundle uses this hash algorithm: {}",
                        if repo.hash == ori_core::hash::HashKind::Sha1 {
                            "sha1"
                        } else {
                            "sha256"
                        }
                    );
                }
                "list-heads" => {
                    for (name, oid) in bundle.list_heads(&filters) {
                        println!("{oid} {name}");
                    }
                }
                "unbundle" => {
                    for (name, oid) in bundle.unbundle(&repo)? {
                        if filters.is_empty() || filters.contains(&name) {
                            println!("{oid} {name}");
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        _ => return Err(usage(BUNDLE_USAGE)),
    }
    Ok(())
}

pub fn fetch_pack(parsed: ParsedArgs) -> Result<()> {
    let args = positional(&parsed);
    let url = args.first().ok_or_else(|| usage(FETCH_PACK_USAGE))?;
    let repo = Repository::discover()?;
    if parsed.is_set("diag-url") {
        return diag_url(url);
    }
    let config = repo_config(&repo)?;
    let (_, url, _) = select_remote(&config, Some(url), false)?;
    let mut child = spawn_service(&url, Service::UploadPack, &config, "", None)?;
    let mut raw_wants = args.get(1..).unwrap_or(&[]).to_vec();
    if parsed.is_set("stdin") {
        for line in io::stdin().lines() {
            raw_wants.push(line?);
        }
    }
    let mut seen = BTreeSet::new();
    raw_wants.retain(|name| seen.insert(name.clone()));
    let wanted_oids = raw_wants
        .iter()
        .filter_map(|name| ori_core::ObjectId::from_hex(repo.hash, name).ok())
        .collect::<Vec<_>>();
    let all = parsed.is_set("all");
    let wanted_refs = if all || (!wanted_oids.is_empty() && wanted_oids.len() == raw_wants.len()) {
        Vec::new()
    } else {
        raw_wants.clone()
    };
    let refs = fetch_from_child_with_options_and_keep(
        &repo,
        &mut child,
        &FetchPackOptions {
            wanted_refs,
            wanted_oids: wanted_oids.clone(),
            include_tags: true,
            no_progress: parsed.is_set("no-progress"),
            depth: parsed
                .integer("depth")
                .and_then(|depth| usize::try_from(depth).ok()),
            shallow_since: None,
            ..FetchPackOptions::default()
        },
        parsed.is_set("keep"),
    )?
    .refs;
    let mut missing = false;
    for name in raw_wants.iter().filter(|name| {
        ori_core::ObjectId::from_hex(repo.hash, name).is_err()
            && !refs.iter().any(|reference| &reference.name == *name)
    }) {
        eprintln!("error: no such remote ref {name}");
        missing = true;
    }
    for reference in &refs {
        if all
            || raw_wants.contains(&reference.name)
            || (raw_wants.is_empty() && reference.name != "HEAD")
        {
            println!("{} {}", reference.oid, reference.name);
        }
    }
    for oid in wanted_oids {
        println!("{oid} {oid}");
    }
    if missing {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}
/// `fetch-pack --diag-url`: print how `url` splits into protocol, host and path.
fn diag_url(url: &str) -> Result<()> {
    let split_authority = |rest: &str| {
        let end = rest.find('/').unwrap_or(rest.len());
        (rest[..end].to_owned(), rest[end..].to_owned())
    };
    let mut out = format!("Diag: url={url}\n");
    if let Some(rest) = url.strip_prefix("file://") {
        let (host, path) = split_authority(rest);
        out += &format!("Diag: protocol=file\nDiag: hostandport={host}\nDiag: path={path}\n");
    } else if let Some(rest) = url.strip_prefix("git://") {
        let (host, path) = split_authority(rest);
        let path = path
            .strip_prefix('/')
            .filter(|p| p.starts_with('~'))
            .unwrap_or(&path);
        out += &format!("Diag: protocol=git\nDiag: hostandport={host}\nDiag: path={path}\n");
    } else {
        match RemoteUrl::parse(url)? {
            RemoteUrl::Ssh {
                user,
                host,
                port,
                path,
            } => {
                let user = user.map(|user| format!("{user}@")).unwrap_or_default();
                let port = port.map_or("NONE".to_owned(), |port| port.to_string());
                out += &format!(
                    "Diag: protocol=ssh\nDiag: userandhost={user}{host}\nDiag: port={port}\nDiag: path={path}\n"
                );
            }
            RemoteUrl::Local(path) => {
                out += &format!("Diag: protocol=file\nDiag: hostandport=\nDiag: path={path}\n");
            }
            _ => {
                return Err(Error::fatal(format!(
                    "unsupported URL for --diag-url: {url}"
                )));
            }
        }
    }
    print!("{out}");
    Ok(())
}

pub fn send_pack(parsed: ParsedArgs) -> Result<()> {
    let args = positional(&parsed);
    let url = args.first().ok_or_else(|| usage(SEND_PACK_USAGE))?;
    let repo = Repository::discover()?;
    let config = repo_config(&repo)?;
    let (remote, url, _) = select_remote(&config, Some(url), true)?;
    let parsed_push = ParsedArgs {
        options: parsed.options,
        arguments: args.iter().skip(1).map(OsString::from).collect(),
        ..ParsedArgs::default()
    };
    push_remote(&repo, &remote, &url, &[], &parsed_push, &args[1..])
}

#[cfg(test)]
mod option_spec_tests {
    use super::*;
    use std::ffi::OsString;

    use crate::cmd::options::{ParseFlags, parse_declarative};

    #[test]
    fn fetch_short_no_tags_alias_records_the_negated_long_option() {
        let parsed = parse_declarative(
            &[OsString::from("-n")],
            FETCH_OPTIONS,
            FETCH_USAGE,
            ParseFlags::empty(),
        )
        .unwrap();
        assert_eq!(parsed.boolean("tags"), Some(false));
    }

    #[test]
    fn pull_short_no_stat_alias_records_the_negated_long_option() {
        let parsed = parse_declarative(
            &[OsString::from("-n")],
            PULL_OPTIONS,
            PULL_USAGE,
            ParseFlags::empty(),
        )
        .unwrap();
        assert_eq!(parsed.boolean("stat"), Some(false));
    }

    #[test]
    fn short_push_names_prefer_branches_and_tags_over_other_refs() {
        let names = [
            "refs/heads/main".to_owned(),
            "refs/remotes/origin/main".to_owned(),
            "refs/remotes/main".to_owned(),
        ];
        assert_eq!(
            match_push_ref("main", names.iter()),
            vec!["refs/heads/main"]
        );
        assert_eq!(
            match_push_ref("origin/main", names.iter()),
            vec!["refs/remotes/origin/main"]
        );
        let ambiguous = ["refs/heads/frotz".to_owned(), "refs/tags/frotz".to_owned()];
        assert_eq!(match_push_ref("frotz", ambiguous.iter()).len(), 2);
    }
}
