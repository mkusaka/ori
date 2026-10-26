pub mod add;
pub mod am;
pub mod apply;
pub mod archive;
pub mod blame;
pub mod branch;
pub mod check_attr;
pub mod check_ignore;
pub mod check_ref_format;
pub mod checkout;
pub mod checkout_index;
pub mod cherry_pick;
pub mod clean;
mod command_help;
pub mod commit;
pub mod commit_graph;
pub mod config;
pub mod count_objects;
pub mod diff;
pub mod for_each_ref;
pub mod format_patch;
pub mod fsck;
pub mod gc;
pub mod grep;
#[cfg(test)]
mod help_option_spec;
pub mod history_commands;
pub mod index_pack;
pub mod ls_files;
pub mod mailinfo;
pub mod mailsplit;
pub mod maintenance;
pub mod merge;
pub mod merge_file_cmd;
pub mod merge_tree;
pub mod multi_pack_index;
pub mod mv;
pub mod notes;
pub mod object_commands;
pub mod options;
pub mod pack_objects;
pub mod pack_refs;
mod pack_support;
pub mod plumbing;
pub mod prune;
pub mod prune_packed;
pub mod read_tree;
pub mod rebase;
pub mod reflog;
pub mod refs;
pub mod repack;
pub mod rerere;
pub mod rev_parse;
pub mod revert;
pub mod revision_names;
pub mod rm;
pub mod sequencer_cmd;
pub mod shortlog;
pub mod show_index;
pub mod sparse_checkout;
pub mod stash;
pub mod status;
pub mod submodule;
pub mod symbolic_ref;
pub mod tag;
pub mod transport_commands;
pub mod tree_commands;
pub mod unpack_objects;
pub mod update_index;
pub mod update_ref;
pub mod verify_pack;
pub mod worktree;
pub mod worktree_builtin;
pub mod write_tree;
use ori_core::{Error, Result};
use std::ffi::OsString;

use options::{DeclarativeOption, ParseFlags, ParsedArgs, parse_declarative};

type RawHandler = fn(&[OsString]) -> Result<()>;
type ParsedHandler = fn(ParsedArgs) -> Result<()>;

#[derive(Clone, Copy)]
enum Handler {
    Raw(RawHandler),
    Parsed {
        options: &'static [DeclarativeOption],
        usage: &'static str,
        flags: ParseFlags,
        run: ParsedHandler,
    },
}

struct CommandEntry {
    name: &'static str,
    handler: Handler,
}

/// Every builtin command, sorted by name. Commands migrated to the shared
/// parser store their declarations here; remaining entries are migrated in
/// command batches.
const COMMANDS: &[CommandEntry] = &[
    CommandEntry {
        name: "add",
        handler: Handler::Parsed {
            options: add::OPTIONS,
            usage: add::USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                ..ParseFlags::empty()
            },
            run: add::run,
        },
    },
    CommandEntry {
        name: "am",
        handler: Handler::Parsed {
            options: am::OPTIONS,
            usage: am::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: am::run,
        },
    },
    CommandEntry {
        name: "annotate",
        handler: Handler::Parsed {
            options: blame::OPTIONS,
            usage: blame::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: |parsed| blame::run(parsed, true),
        },
    },
    CommandEntry {
        name: "apply",
        handler: Handler::Parsed {
            options: apply::OPTIONS,
            usage: apply::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: apply::run,
        },
    },
    CommandEntry {
        name: "archive",
        handler: Handler::Parsed {
            options: archive::OPTIONS,
            usage: archive::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: archive::run,
        },
    },
    CommandEntry {
        name: "blame",
        handler: Handler::Parsed {
            options: blame::OPTIONS,
            usage: blame::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: |parsed| blame::run(parsed, false),
        },
    },
    CommandEntry {
        name: "branch",
        handler: Handler::Parsed {
            options: branch::OPTIONS,
            usage: branch::USAGE,
            flags: ParseFlags::empty(),
            run: branch::run,
        },
    },
    CommandEntry {
        name: "bundle",
        handler: Handler::Parsed {
            options: transport_commands::BUNDLE_OPTIONS,
            usage: transport_commands::BUNDLE_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::bundle,
        },
    },
    CommandEntry {
        name: "cat-file",
        handler: Handler::Parsed {
            options: object_commands::CAT_FILE_OPTIONS,
            usage: object_commands::CAT_FILE_USAGE,
            flags: ParseFlags::empty(),
            run: plumbing::cat_file,
        },
    },
    CommandEntry {
        name: "check-attr",
        handler: Handler::Parsed {
            options: check_attr::OPTIONS,
            usage: check_attr::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: check_attr::run,
        },
    },
    CommandEntry {
        name: "check-ignore",
        handler: Handler::Parsed {
            options: check_ignore::OPTIONS,
            usage: check_ignore::USAGE,
            flags: ParseFlags::empty(),
            run: check_ignore::run,
        },
    },
    CommandEntry {
        name: "check-ref-format",
        handler: Handler::Parsed {
            options: check_ref_format::OPTIONS,
            usage: check_ref_format::USAGE,
            flags: ParseFlags::empty(),
            run: check_ref_format::run,
        },
    },
    CommandEntry {
        name: "checkout",
        handler: Handler::Parsed {
            options: checkout::CHECKOUT_OPTIONS,
            usage: checkout::CHECKOUT_USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: checkout::checkout,
        },
    },
    CommandEntry {
        name: "checkout-index",
        handler: Handler::Parsed {
            options: checkout_index::OPTIONS,
            usage: checkout_index::USAGE,
            flags: ParseFlags::empty(),
            run: checkout_index::run,
        },
    },
    CommandEntry {
        name: "cherry-pick",
        handler: Handler::Parsed {
            options: cherry_pick::OPTIONS,
            usage: cherry_pick::USAGE,
            flags: ParseFlags::empty(),
            run: cherry_pick::run,
        },
    },
    CommandEntry {
        name: "clean",
        handler: Handler::Parsed {
            options: clean::OPTIONS,
            usage: clean::USAGE,
            flags: ParseFlags::empty(),
            run: clean::run,
        },
    },
    CommandEntry {
        name: "clone",
        handler: Handler::Parsed {
            options: transport_commands::CLONE_OPTIONS,
            usage: transport_commands::CLONE_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::clone,
        },
    },
    CommandEntry {
        name: "commit",
        handler: Handler::Parsed {
            options: commit::OPTIONS,
            usage: commit::USAGE,
            flags: ParseFlags::empty(),
            run: commit::run,
        },
    },
    CommandEntry {
        name: "commit-graph",
        handler: Handler::Parsed {
            options: commit_graph::OPTIONS,
            usage: commit_graph::USAGE,
            flags: ParseFlags::empty(),
            run: commit_graph::run,
        },
    },
    CommandEntry {
        name: "commit-tree",
        handler: Handler::Parsed {
            options: tree_commands::COMMIT_TREE_OPTIONS,
            usage: tree_commands::COMMIT_TREE_USAGE,
            flags: ParseFlags::empty(),
            run: tree_commands::commit_tree,
        },
    },
    CommandEntry {
        name: "config",
        handler: Handler::Raw(config::run),
    },
    CommandEntry {
        name: "count-objects",
        handler: Handler::Parsed {
            options: count_objects::OPTIONS,
            usage: count_objects::USAGE,
            flags: ParseFlags::empty(),
            run: count_objects::run,
        },
    },
    CommandEntry {
        name: "describe",
        handler: Handler::Parsed {
            options: revision_names::DESCRIBE_OPTIONS,
            usage: revision_names::DESCRIBE_USAGE,
            flags: ParseFlags::empty(),
            run: revision_names::describe,
        },
    },
    CommandEntry {
        name: "diff",
        handler: Handler::Parsed {
            options: diff::OPTIONS,
            usage: diff::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                usage_on_error: true,
                ..ParseFlags::empty()
            },
            run: diff::run,
        },
    },
    CommandEntry {
        name: "diff-files",
        handler: Handler::Parsed {
            options: diff::OPTIONS,
            usage: diff::USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: diff::diff_files,
        },
    },
    CommandEntry {
        name: "diff-index",
        handler: Handler::Parsed {
            options: diff::OPTIONS,
            usage: diff::USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: diff::diff_index,
        },
    },
    CommandEntry {
        name: "diff-tree",
        handler: Handler::Parsed {
            options: diff::OPTIONS,
            usage: diff::USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: diff::diff_tree,
        },
    },
    CommandEntry {
        name: "fetch",
        handler: Handler::Parsed {
            options: transport_commands::FETCH_OPTIONS,
            usage: transport_commands::FETCH_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::fetch,
        },
    },
    CommandEntry {
        name: "fetch-pack",
        handler: Handler::Parsed {
            options: transport_commands::FETCH_PACK_OPTIONS,
            usage: transport_commands::FETCH_PACK_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::fetch_pack,
        },
    },
    CommandEntry {
        name: "for-each-ref",
        handler: Handler::Parsed {
            options: for_each_ref::OPTIONS,
            usage: for_each_ref::USAGE,
            flags: ParseFlags::empty(),
            run: for_each_ref::run,
        },
    },
    CommandEntry {
        name: "format-patch",
        handler: Handler::Parsed {
            options: format_patch::OPTIONS,
            usage: format_patch::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                allow_number: true,
                ..ParseFlags::empty()
            },
            run: format_patch::run,
        },
    },
    CommandEntry {
        name: "fsck",
        handler: Handler::Parsed {
            options: fsck::OPTIONS,
            usage: fsck::USAGE,
            flags: ParseFlags::empty(),
            run: fsck::run,
        },
    },
    CommandEntry {
        name: "gc",
        handler: Handler::Parsed {
            options: gc::OPTIONS,
            usage: gc::USAGE,
            flags: ParseFlags::empty(),
            run: gc::run,
        },
    },
    CommandEntry {
        name: "grep",
        handler: Handler::Parsed {
            options: grep::OPTIONS,
            usage: grep::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: grep::run,
        },
    },
    CommandEntry {
        name: "hash-object",
        handler: Handler::Parsed {
            options: object_commands::HASH_OBJECT_OPTIONS,
            usage: object_commands::HASH_OBJECT_USAGE,
            flags: ParseFlags::empty(),
            run: plumbing::hash_object,
        },
    },
    CommandEntry {
        name: "index-pack",
        handler: Handler::Parsed {
            options: index_pack::OPTIONS,
            usage: index_pack::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: index_pack::run,
        },
    },
    CommandEntry {
        name: "init",
        handler: Handler::Parsed {
            options: plumbing::INIT_OPTIONS,
            usage: plumbing::INIT_USAGE,
            flags: ParseFlags::empty(),
            run: plumbing::init,
        },
    },
    CommandEntry {
        name: "log",
        handler: Handler::Parsed {
            options: history_commands::LOG_OPTIONS,
            usage: history_commands::LOG_USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                keep_end_of_options: true,
                allow_number: true,
                ..ParseFlags::empty()
            },
            run: |parsed| history_commands::log(parsed, false),
        },
    },
    CommandEntry {
        name: "ls-files",
        handler: Handler::Parsed {
            options: ls_files::OPTIONS,
            usage: ls_files::USAGE,
            flags: ParseFlags::empty(),
            run: ls_files::run,
        },
    },
    CommandEntry {
        name: "ls-remote",
        handler: Handler::Parsed {
            options: transport_commands::LS_REMOTE_OPTIONS,
            usage: transport_commands::LS_REMOTE_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::ls_remote,
        },
    },
    CommandEntry {
        name: "ls-tree",
        handler: Handler::Parsed {
            options: tree_commands::LS_TREE_OPTIONS,
            usage: tree_commands::LS_TREE_USAGE,
            flags: ParseFlags::empty(),
            run: tree_commands::ls_tree,
        },
    },
    CommandEntry {
        name: "mailinfo",
        handler: Handler::Parsed {
            options: mailinfo::OPTIONS,
            usage: mailinfo::USAGE,
            flags: ParseFlags::empty(),
            run: mailinfo::run,
        },
    },
    CommandEntry {
        name: "mailsplit",
        handler: Handler::Parsed {
            options: mailsplit::OPTIONS,
            usage: mailsplit::USAGE,
            flags: ParseFlags::empty(),
            run: mailsplit::run,
        },
    },
    CommandEntry {
        name: "maintenance",
        handler: Handler::Parsed {
            options: maintenance::OPTIONS,
            usage: maintenance::USAGE,
            flags: ParseFlags::empty(),
            run: maintenance::run,
        },
    },
    CommandEntry {
        name: "merge",
        handler: Handler::Parsed {
            options: merge::OPTIONS,
            usage: merge::USAGE,
            flags: ParseFlags::empty(),
            run: merge::run,
        },
    },
    CommandEntry {
        name: "merge-base",
        handler: Handler::Parsed {
            options: history_commands::MERGE_BASE_OPTIONS,
            usage: history_commands::MERGE_BASE_USAGE,
            flags: ParseFlags::empty(),
            run: history_commands::merge_base,
        },
    },
    CommandEntry {
        name: "merge-file",
        handler: Handler::Parsed {
            options: merge_file_cmd::OPTIONS,
            usage: merge_file_cmd::USAGE,
            flags: ParseFlags::empty(),
            run: merge_file_cmd::run,
        },
    },
    CommandEntry {
        name: "merge-tree",
        handler: Handler::Parsed {
            options: merge_tree::OPTIONS,
            usage: merge_tree::USAGE,
            flags: ParseFlags::empty(),
            run: merge_tree::run,
        },
    },
    CommandEntry {
        name: "mktag",
        handler: Handler::Parsed {
            options: tree_commands::MKTAG_OPTIONS,
            usage: tree_commands::MKTAG_USAGE,
            flags: ParseFlags::empty(),
            run: tree_commands::mktag,
        },
    },
    CommandEntry {
        name: "mktree",
        handler: Handler::Parsed {
            options: tree_commands::MKTREE_OPTIONS,
            usage: tree_commands::MKTREE_USAGE,
            flags: ParseFlags::empty(),
            run: tree_commands::mktree,
        },
    },
    CommandEntry {
        name: "multi-pack-index",
        handler: Handler::Parsed {
            options: multi_pack_index::OPTIONS,
            usage: multi_pack_index::USAGE,
            flags: ParseFlags::empty(),
            run: multi_pack_index::run,
        },
    },
    CommandEntry {
        name: "mv",
        handler: Handler::Parsed {
            options: mv::OPTIONS,
            usage: mv::USAGE,
            flags: ParseFlags::empty(),
            run: mv::run,
        },
    },
    CommandEntry {
        name: "name-rev",
        handler: Handler::Parsed {
            options: revision_names::NAME_REV_OPTIONS,
            usage: revision_names::NAME_REV_USAGE,
            flags: ParseFlags::empty(),
            run: revision_names::name_rev,
        },
    },
    CommandEntry {
        name: "notes",
        handler: Handler::Parsed {
            options: notes::OPTIONS,
            usage: notes::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: notes::run,
        },
    },
    CommandEntry {
        name: "pack-objects",
        handler: Handler::Parsed {
            options: pack_objects::OPTIONS,
            usage: pack_objects::USAGE,
            flags: ParseFlags::empty(),
            run: pack_objects::run,
        },
    },
    CommandEntry {
        name: "pack-refs",
        handler: Handler::Parsed {
            options: pack_refs::OPTIONS,
            usage: pack_refs::USAGE,
            flags: ParseFlags::empty(),
            run: pack_refs::run,
        },
    },
    CommandEntry {
        name: "prune",
        handler: Handler::Parsed {
            options: prune::OPTIONS,
            usage: prune::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: prune::run,
        },
    },
    CommandEntry {
        name: "prune-packed",
        handler: Handler::Parsed {
            options: prune_packed::OPTIONS,
            usage: prune_packed::USAGE,
            flags: ParseFlags::empty(),
            run: prune_packed::run,
        },
    },
    CommandEntry {
        name: "pull",
        handler: Handler::Parsed {
            options: transport_commands::PULL_OPTIONS,
            usage: transport_commands::PULL_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::pull,
        },
    },
    CommandEntry {
        name: "push",
        handler: Handler::Parsed {
            options: transport_commands::PUSH_OPTIONS,
            usage: transport_commands::PUSH_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::push,
        },
    },
    CommandEntry {
        name: "read-tree",
        handler: Handler::Parsed {
            options: read_tree::OPTIONS,
            usage: read_tree::USAGE,
            flags: ParseFlags::empty(),
            run: read_tree::run,
        },
    },
    CommandEntry {
        name: "rebase",
        handler: Handler::Parsed {
            options: rebase::OPTIONS,
            usage: rebase::USAGE,
            flags: ParseFlags::empty(),
            run: rebase::run,
        },
    },
    CommandEntry {
        name: "receive-pack",
        handler: Handler::Parsed {
            options: transport_commands::RECEIVE_PACK_OPTIONS,
            usage: transport_commands::RECEIVE_PACK_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::receive_pack,
        },
    },
    CommandEntry {
        name: "reflog",
        handler: Handler::Parsed {
            options: reflog::OPTIONS,
            usage: reflog::USAGE,
            flags: ParseFlags::empty(),
            run: reflog::run,
        },
    },
    CommandEntry {
        name: "refs",
        handler: Handler::Parsed {
            options: refs::OPTIONS,
            usage: refs::USAGE,
            flags: ParseFlags::empty(),
            run: refs::run,
        },
    },
    CommandEntry {
        name: "remote",
        handler: Handler::Parsed {
            options: transport_commands::REMOTE_OPTIONS,
            usage: transport_commands::REMOTE_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::remote,
        },
    },
    CommandEntry {
        name: "repack",
        handler: Handler::Parsed {
            options: repack::OPTIONS,
            usage: repack::USAGE,
            flags: ParseFlags::empty(),
            run: repack::run,
        },
    },
    CommandEntry {
        name: "rerere",
        handler: Handler::Parsed {
            options: rerere::OPTIONS,
            usage: rerere::USAGE,
            flags: ParseFlags::empty(),
            run: rerere::run,
        },
    },
    CommandEntry {
        name: "reset",
        handler: Handler::Parsed {
            options: checkout::RESET_OPTIONS,
            usage: checkout::RESET_USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: checkout::reset,
        },
    },
    CommandEntry {
        name: "restore",
        handler: Handler::Parsed {
            options: checkout::RESTORE_OPTIONS,
            usage: checkout::RESTORE_USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: checkout::restore,
        },
    },
    CommandEntry {
        name: "rev-list",
        handler: Handler::Parsed {
            options: history_commands::REV_LIST_OPTIONS,
            usage: history_commands::REV_LIST_USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                keep_end_of_options: true,
                allow_number: true,
                ..ParseFlags::empty()
            },
            run: history_commands::rev_list,
        },
    },
    CommandEntry {
        name: "rev-parse",
        handler: Handler::Raw(rev_parse::run),
    },
    CommandEntry {
        name: "revert",
        handler: Handler::Parsed {
            options: revert::OPTIONS,
            usage: revert::USAGE,
            flags: ParseFlags::empty(),
            run: revert::run,
        },
    },
    CommandEntry {
        name: "rm",
        handler: Handler::Parsed {
            options: rm::OPTIONS,
            usage: rm::USAGE,
            flags: ParseFlags::empty(),
            run: rm::run,
        },
    },
    CommandEntry {
        name: "send-pack",
        handler: Handler::Parsed {
            options: transport_commands::SEND_PACK_OPTIONS,
            usage: transport_commands::SEND_PACK_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::send_pack,
        },
    },
    CommandEntry {
        name: "shortlog",
        handler: Handler::Parsed {
            options: shortlog::OPTIONS,
            usage: shortlog::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: shortlog::run,
        },
    },
    CommandEntry {
        name: "show",
        handler: Handler::Parsed {
            options: history_commands::LOG_OPTIONS,
            usage: history_commands::LOG_USAGE,
            flags: ParseFlags {
                keep_unknown: true,
                keep_dashdash: true,
                keep_end_of_options: true,
                allow_number: true,
                ..ParseFlags::empty()
            },
            run: |parsed| history_commands::log(parsed, true),
        },
    },
    CommandEntry {
        name: "show-index",
        handler: Handler::Parsed {
            options: show_index::OPTIONS,
            usage: show_index::USAGE,
            flags: ParseFlags::empty(),
            run: show_index::run,
        },
    },
    CommandEntry {
        name: "show-ref",
        handler: Handler::Parsed {
            options: plumbing::SHOW_REF_OPTIONS,
            usage: plumbing::SHOW_REF_USAGE,
            flags: ParseFlags::empty(),
            run: plumbing::show_ref,
        },
    },
    CommandEntry {
        name: "sparse-checkout",
        handler: Handler::Parsed {
            options: sparse_checkout::OPTIONS,
            usage: sparse_checkout::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: sparse_checkout::run,
        },
    },
    CommandEntry {
        name: "stash",
        handler: Handler::Parsed {
            options: stash::OPTIONS,
            usage: stash::USAGE,
            flags: ParseFlags::empty(),
            run: stash::run,
        },
    },
    CommandEntry {
        name: "status",
        handler: Handler::Parsed {
            options: status::OPTIONS,
            usage: status::USAGE,
            flags: ParseFlags::empty(),
            run: status::run,
        },
    },
    CommandEntry {
        name: "submodule",
        handler: Handler::Parsed {
            options: submodule::OPTIONS,
            usage: submodule::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                keep_end_of_options: true,
                ..ParseFlags::empty()
            },
            run: submodule::run,
        },
    },
    CommandEntry {
        name: "switch",
        handler: Handler::Parsed {
            options: checkout::SWITCH_OPTIONS,
            usage: checkout::SWITCH_USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: checkout::switch,
        },
    },
    CommandEntry {
        name: "symbolic-ref",
        handler: Handler::Parsed {
            options: symbolic_ref::OPTIONS,
            usage: symbolic_ref::USAGE,
            flags: ParseFlags::empty(),
            run: symbolic_ref::run,
        },
    },
    CommandEntry {
        name: "tag",
        handler: Handler::Parsed {
            options: tag::OPTIONS,
            usage: tag::USAGE,
            flags: ParseFlags::empty(),
            run: tag::run,
        },
    },
    CommandEntry {
        name: "unpack-objects",
        handler: Handler::Parsed {
            options: unpack_objects::OPTIONS,
            usage: unpack_objects::USAGE,
            flags: ParseFlags::empty(),
            run: unpack_objects::run,
        },
    },
    CommandEntry {
        name: "update-index",
        handler: Handler::Parsed {
            options: update_index::OPTIONS,
            usage: update_index::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: update_index::run,
        },
    },
    CommandEntry {
        name: "update-ref",
        handler: Handler::Parsed {
            options: update_ref::OPTIONS,
            usage: update_ref::USAGE,
            flags: ParseFlags::empty(),
            run: update_ref::run,
        },
    },
    CommandEntry {
        name: "upload-archive",
        handler: Handler::Parsed {
            options: transport_commands::UPLOAD_ARCHIVE_OPTIONS,
            usage: transport_commands::UPLOAD_ARCHIVE_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::upload_archive,
        },
    },
    CommandEntry {
        name: "upload-pack",
        handler: Handler::Parsed {
            options: transport_commands::UPLOAD_PACK_OPTIONS,
            usage: transport_commands::UPLOAD_PACK_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::upload_pack,
        },
    },
    CommandEntry {
        name: "verify-pack",
        handler: Handler::Parsed {
            options: verify_pack::OPTIONS,
            usage: verify_pack::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: verify_pack::run,
        },
    },
    CommandEntry {
        name: "worktree",
        handler: Handler::Parsed {
            options: worktree_builtin::OPTIONS,
            usage: worktree_builtin::USAGE,
            flags: ParseFlags {
                keep_dashdash: true,
                ..ParseFlags::empty()
            },
            run: worktree_builtin::run,
        },
    },
    CommandEntry {
        name: "write-tree",
        handler: Handler::Parsed {
            options: write_tree::OPTIONS,
            usage: write_tree::USAGE,
            flags: ParseFlags::empty(),
            run: write_tree::run,
        },
    },
];

pub fn is_builtin(command: &str) -> bool {
    COMMANDS
        .binary_search_by_key(&command, |entry| entry.name)
        .is_ok()
}

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match COMMANDS.binary_search_by_key(&command, |entry| entry.name) {
        Ok(index) => match COMMANDS[index].handler {
            Handler::Raw(handler) => {
                if args
                    .iter()
                    .take_while(|arg| arg.as_os_str() != std::ffi::OsStr::new("--"))
                    .any(|arg| arg == "-h" || arg == "--help")
                {
                    return Err(command_help::error(command)
                        .unwrap_or_else(|| Error::UsageHelp(format!("usage: git {command}\n"))));
                }
                handler(args)
            }
            Handler::Parsed {
                options,
                usage,
                flags,
                run,
            } => {
                let parsed = parse_declarative(args, options, usage, flags)?;
                if parsed.is_set("help") {
                    return Err(command_help::error(command)
                        .unwrap_or_else(|| Error::UsageHelp(format!("{usage}\n"))));
                }
                run(parsed)
            }
        },
        Err(_) => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands_are_sorted_and_unique() {
        assert!(
            super::COMMANDS
                .windows(2)
                .all(|window| window[0].name < window[1].name)
        );
    }

    #[test]
    fn only_documented_grammar_exceptions_keep_raw_handlers() {
        for entry in super::COMMANDS {
            if matches!(entry.handler, super::Handler::Raw(_)) {
                assert!(matches!(entry.name, "config" | "rev-parse"));
            }
        }
    }

    #[test]
    fn migrated_commands_use_the_declarative_registry() {
        for name in [
            "add",
            "annotate",
            "apply",
            "archive",
            "blame",
            "branch",
            "cat-file",
            "check-attr",
            "check-ignore",
            "check-ref-format",
            "checkout-index",
            "checkout",
            "clean",
            "reset",
            "restore",
            "switch",
            "commit",
            "commit-tree",
            "describe",
            "diff",
            "diff-files",
            "diff-index",
            "diff-tree",
            "for-each-ref",
            "grep",
            "hash-object",
            "init",
            "ls-files",
            "ls-tree",
            "merge-base",
            "mv",
            "mktag",
            "mktree",
            "name-rev",
            "notes",
            "pack-refs",
            "read-tree",
            "reflog",
            "refs",
            "rev-list",
            "log",
            "shortlog",
            "show",
            "rm",
            "show-ref",
            "status",
            "symbolic-ref",
            "tag",
            "update-index",
            "update-ref",
            "write-tree",
        ] {
            let entry = super::COMMANDS
                .iter()
                .find(|entry| entry.name == name)
                .unwrap();
            assert!(matches!(entry.handler, super::Handler::Parsed { .. }));
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct HelpOption {
        short: Option<char>,
        long: Option<String>,
        value: super::options::ValueKind,
        negatable: bool,
        value_explicit: bool,
        negation_explicit: bool,
    }

    fn parse_help_options(help: &str) -> Vec<HelpOption> {
        use super::options::ValueKind;

        let mut parsed = Vec::new();
        for line in help.lines() {
            let Some(line) = line.strip_prefix("    ") else {
                continue;
            };
            if !line.starts_with('-') {
                continue;
            }
            let display = line.find("  ").map_or(line, |end| &line[..end]).trim_end();
            for alternative in display.split(" | ") {
                let mut short = None;
                let mut long = None;
                let mut value = ValueKind::Flag;
                let mut negatable = false;
                let mut value_explicit = false;
                let mut rest = alternative.trim();

                while rest.starts_with('-') {
                    if let Some(tail) = rest.strip_prefix("--") {
                        if let Some(tail) = tail.strip_prefix("[no-]") {
                            let end = tail
                                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
                                .unwrap_or(tail.len());
                            long = Some(tail[..end].to_owned());
                            negatable = true;
                            rest = &tail[end..];
                        } else {
                            let end = tail
                                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
                                .unwrap_or(tail.len());
                            long = Some(tail[..end].to_owned());
                            rest = &tail[end..];
                        }
                    } else {
                        let mut chars = rest.chars();
                        let _dash = chars.next();
                        let Some(name) = chars.next() else {
                            break;
                        };
                        if name.is_ascii_alphabetic() || name.is_ascii_digit() {
                            if name == 'N' && rest.starts_with("-NUM") {
                                break;
                            }
                            short = Some(name);
                            rest = &rest[2..];
                        } else {
                            break;
                        }
                    }

                    let suffix = rest.trim_start();
                    if suffix.starts_with("[=") || suffix.starts_with("[<") {
                        value = ValueKind::Optional;
                        value_explicit = true;
                    } else if suffix.starts_with('=')
                        || suffix.starts_with('<')
                        || suffix.starts_with('(')
                    {
                        value = ValueKind::Required;
                        value_explicit = true;
                    }

                    let suffix = rest.trim_start();
                    if let Some(after_comma) = suffix.strip_prefix(',') {
                        rest = after_comma.trim_start();
                    } else if let Some(separator) = rest.find(", -") {
                        rest = rest[separator + 2..].trim_start();
                    } else {
                        break;
                    }
                }

                if short.is_some() || long.is_some() {
                    parsed.push(HelpOption {
                        short,
                        long,
                        value,
                        negatable,
                        value_explicit,
                        negation_explicit: true,
                    });
                }
            }
        }
        parsed
    }

    fn usage_value(command: &str, name: &str, suffix: &str) -> (super::options::ValueKind, bool) {
        use super::options::ValueKind;

        if command == "remote" && matches!(name, "add" | "delete") {
            return (ValueKind::Flag, false);
        }
        let trimmed = suffix.trim_start();
        if suffix.starts_with("[=") || suffix.starts_with("[<") {
            (ValueKind::Optional, true)
        } else if suffix.starts_with('=') || suffix.starts_with('<') || trimmed.starts_with('<') {
            (ValueKind::Required, true)
        } else {
            (ValueKind::Flag, false)
        }
    }

    fn parse_usage_options(command: &str, help: &str) -> Vec<HelpOption> {
        let mut parsed = Vec::new();
        for line in help
            .lines()
            .filter(|line| line.starts_with("usage: git ") || line.starts_with("   or: git "))
        {
            let marker = format!("git {command}");
            let Some(command_start) = line.rfind(&marker) else {
                continue;
            };
            let line = &line[command_start + marker.len()..];
            let bytes = line.as_bytes();
            let mut index = 0;
            while index < bytes.len() {
                if bytes[index] != b'-'
                    || (index > 0
                        && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'-'))
                {
                    index += 1;
                    continue;
                }
                if bytes.get(index + 1) == Some(&b'-') {
                    let start = index + 2;
                    if bytes.get(start).is_none_or(|byte| {
                        !byte.is_ascii_alphanumeric() && !line[start..].starts_with("[no-]")
                    }) {
                        index += 2;
                        continue;
                    }
                    let (name, negatable, end) = if line[start..].starts_with("[no-]") {
                        let name_start = start + "[no-]".len();
                        let name_end = line[name_start..]
                            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
                            .map_or(line.len(), |offset| name_start + offset);
                        (&line[name_start..name_end], true, name_end)
                    } else {
                        let end = line[start..]
                            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
                            .map_or(line.len(), |offset| start + offset);
                        (&line[start..end], false, end)
                    };
                    let (value, value_explicit) = usage_value(command, name, &line[end..]);
                    parsed.push(HelpOption {
                        short: None,
                        long: Some(name.to_owned()),
                        value,
                        negatable,
                        value_explicit,
                        negation_explicit: negatable,
                    });
                    index = end;
                } else if let Some(byte) = bytes.get(index + 1)
                    && byte.is_ascii_alphanumeric()
                {
                    let name = *byte as char;
                    let end = index + 2;
                    let (value, value_explicit) =
                        usage_value(command, &name.to_string(), &line[end..]);
                    parsed.push(HelpOption {
                        short: Some(name),
                        long: None,
                        value,
                        negatable: false,
                        value_explicit,
                        negation_explicit: false,
                    });
                    index = end;
                } else {
                    index += 1;
                }
            }
        }
        parsed
    }

    fn help_options_for_command(command: &str, help: &str) -> Vec<HelpOption> {
        let mut shown = parse_help_options(help);
        let details = shown.clone();
        for mut option in parse_usage_options(command, help) {
            if details.iter().any(|detail| {
                (option.short.is_some() && option.short == detail.short)
                    || (option.long.is_some() && option.long == detail.long)
            }) {
                continue;
            }
            if let Some(existing) = shown
                .iter_mut()
                .find(|existing| existing.short == option.short && existing.long == option.long)
            {
                if !existing.value_explicit && option.value_explicit {
                    if existing.value == super::options::ValueKind::Flag
                        && option.value == super::options::ValueKind::Required
                    {
                        existing.value = super::options::ValueKind::Optional;
                    } else {
                        existing.value = option.value;
                    }
                    existing.value_explicit = true;
                }
                if option.negation_explicit {
                    existing.negatable = option.negatable;
                    existing.negation_explicit = true;
                }
            } else {
                if option.value_explicit
                    && option.value == super::options::ValueKind::Required
                    && shown.iter().any(|existing| {
                        existing.short == option.short
                            && existing.long == option.long
                            && existing.value == super::options::ValueKind::Flag
                            && !existing.value_explicit
                    })
                {
                    option.value = super::options::ValueKind::Optional;
                }
                shown.push(option);
            }
        }
        shown
    }

    fn declaration_matches_help(
        declaration: &super::options::DeclarativeOption,
        option: &HelpOption,
    ) -> bool {
        let names_match = if option.short.is_some() && option.long.is_some() {
            declaration.short == option.short && declaration.long == option.long.as_deref()
        } else if let Some(short) = option.short {
            declaration.short == Some(short)
        } else if let Some(long) = option.long.as_deref() {
            declaration.long == Some(long)
                || long
                    .strip_prefix("no-")
                    .is_some_and(|base| declaration.long == Some(base) && declaration.negatable)
        } else {
            false
        };
        let value = match declaration.kind {
            super::options::OptionKind::Boolean | super::options::OptionKind::Count => {
                Some(super::options::ValueKind::Flag)
            }
            super::options::OptionKind::String
            | super::options::OptionKind::Integer { .. }
            | super::options::OptionKind::StringList => Some(super::options::ValueKind::Required),
            super::options::OptionKind::OptionalString => Some(super::options::ValueKind::Optional),
            super::options::OptionKind::Callback { value, .. } => Some(value),
            super::options::OptionKind::Number(_) => None,
        };
        !declaration.hidden
            && names_match
            && (!option.value_explicit && value.is_some() || value == Some(option.value))
            && (!option.negation_explicit || declaration.negatable == option.negatable)
    }

    #[test]
    fn registered_command_help_options_match_their_declarative_specs() {
        let mut errors = Vec::new();
        for entry in super::COMMANDS {
            let help = super::command_help::text(entry.name)
                .unwrap_or_else(|| panic!("missing captured help for {}", entry.name));
            let shown = help_options_for_command(entry.name, help);
            let declared = super::help_option_spec::for_command(entry.name);
            let parser_specs = match entry.handler {
                super::Handler::Parsed { options, .. } => Some(
                    super::help_option_spec::effective_options(entry.name, options),
                ),
                super::Handler::Raw(_) => None,
            };
            if !super::help_option_spec::has_command(entry.name) {
                errors.push(format!(
                    "{}: missing declarative registry option row",
                    entry.name
                ));
            }
            let mut names = Vec::new();
            for spec in &declared {
                let name = (spec.short, spec.long);
                if names.contains(&name) {
                    errors.push(format!(
                        "{}: duplicate registry option {:?}",
                        entry.name, name
                    ));
                } else {
                    names.push(name);
                }
            }

            for option in &shown {
                let matching = declared.iter().find(|spec| {
                    if option.short.is_some() && option.long.is_some() {
                        spec.short == option.short && spec.long == option.long.as_deref()
                    } else if let Some(short) = option.short {
                        spec.short == Some(short)
                    } else if let Some(long) = option.long.as_deref() {
                        spec.long == Some(long)
                            || long
                                .strip_prefix("no-")
                                .is_some_and(|base| spec.long == Some(base) && spec.negatable)
                    } else {
                        false
                    }
                });
                match matching {
                    Some(spec) => {
                        if (option.value_explicit && spec.value != option.value)
                            || (option.negation_explicit && spec.negatable != option.negatable)
                        {
                            errors.push(format!(
                                "{}: help {:?} has value/negation {:?}/{}, spec says {:?}/{}",
                                entry.name,
                                option,
                                option.value,
                                option.negatable,
                                spec.value,
                                spec.negatable
                            ));
                        }
                    }
                    None => errors.push(format!(
                        "{}: help option {:?} is not declared by the registry spec",
                        entry.name, option
                    )),
                }
                if parser_specs.as_ref().is_some_and(|specs| {
                    !specs
                        .iter()
                        .any(|spec| declaration_matches_help(spec, option))
                }) {
                    errors.push(format!(
                        "{}: parser rejects help option {:?}",
                        entry.name, option
                    ));
                }
            }

            if let Some(parser_specs) = &parser_specs {
                for spec in parser_specs.iter().filter(|spec| !spec.hidden) {
                    if spec.short.is_none() && spec.long.is_none() {
                        continue;
                    }
                    if !shown
                        .iter()
                        .any(|option| declaration_matches_help(spec, option))
                    {
                        errors.push(format!(
                            "{}: non-hidden parser option -{:?}/--{:?} is missing from help",
                            entry.name, spec.short, spec.long
                        ));
                    }
                }
            }

            for spec in &declared {
                let present = shown.iter().any(|option| {
                    let names_match = if spec.short.is_some() && spec.long.is_some() {
                        option.short == spec.short && option.long.as_deref() == spec.long
                    } else if let Some(short) = spec.short {
                        option.short == Some(short)
                    } else if let Some(long) = spec.long {
                        option.long.as_deref() == Some(long)
                    } else {
                        false
                    };
                    names_match
                        && (!option.value_explicit || option.value == spec.value)
                        && (!option.negation_explicit || option.negatable == spec.negatable)
                });
                if !present {
                    errors.push(format!(
                        "{}: visible registry spec option -{:?}/--{:?} ({:?}, negatable={}) is missing from help",
                        entry.name, spec.short, spec.long, spec.value, spec.negatable
                    ));
                }
            }

            if let super::Handler::Parsed { options, .. } = entry.handler {
                let resolved = super::help_option_spec::effective_options(entry.name, options);
                for (original, effective) in options.iter().zip(&resolved) {
                    if original.short.is_none() && original.long.is_none() {
                        continue;
                    }
                    let short_listed = original
                        .short
                        .is_some_and(|short| declared.iter().any(|spec| spec.short == Some(short)));
                    let long_listed = original
                        .long
                        .is_some_and(|long| declared.iter().any(|spec| spec.long == Some(long)));
                    let matches_help = shown
                        .iter()
                        .any(|option| declaration_matches_help(effective, option));
                    if matches_help == effective.hidden {
                        errors.push(format!(
                            "{}: parser option -{:?}/--{:?} should be {} in the resolved spec",
                            entry.name,
                            effective.short,
                            effective.long,
                            if matches_help { "visible" } else { "hidden" }
                        ));
                    }
                    if short_listed && original.long.is_some() && !long_listed {
                        let hidden_alias = resolved.iter().any(|spec| {
                            spec.hidden && spec.short.is_none() && spec.long == original.long
                        });
                        if !hidden_alias {
                            errors.push(format!(
                                "{}: omitted long alias {:?} is not marked hidden",
                                entry.name, original.long
                            ));
                        }
                    }
                    if long_listed && original.short.is_some() && !short_listed {
                        let hidden_alias = resolved.iter().any(|spec| {
                            spec.hidden && spec.short == original.short && spec.long.is_none()
                        });
                        if !hidden_alias {
                            errors.push(format!(
                                "{}: omitted short alias {:?} is not marked hidden",
                                entry.name, original.short
                            ));
                        }
                    }
                }
            }
        }
        assert!(
            errors.is_empty(),
            "help/spec option mismatches:\n{}",
            errors.join("\n")
        );
    }
}
