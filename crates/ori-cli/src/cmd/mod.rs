pub mod add;
pub mod branch;
pub mod check_attr;
pub mod check_ignore;
pub mod check_ref_format;
pub mod checkout;
pub mod checkout_index;
pub mod clean;
pub mod commit;
pub mod config;
pub mod diff;
pub mod for_each_ref;
pub mod history_commands;
pub mod ls_files;
pub mod mv;
pub mod object_commands;
pub mod options;
pub mod pack_refs;
pub mod plumbing;
pub mod read_tree;
pub mod reflog;
pub mod refs;
pub mod rev_parse;
pub mod revision_names;
pub mod rm;
pub mod status;
pub mod symbolic_ref;
pub mod tag;
pub mod transport_commands;
pub mod tree_commands;
pub mod update_index;
pub mod update_ref;
pub mod worktree;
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
            flags: ParseFlags::empty(),
            run: add::run,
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
        handler: Handler::Raw(checkout::checkout),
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
        handler: Handler::Raw(diff::run),
    },
    CommandEntry {
        name: "diff-files",
        handler: Handler::Raw(diff::diff_files),
    },
    CommandEntry {
        name: "diff-index",
        handler: Handler::Raw(diff::diff_index),
    },
    CommandEntry {
        name: "diff-tree",
        handler: Handler::Raw(diff::diff_tree),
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
        name: "hash-object",
        handler: Handler::Parsed {
            options: object_commands::HASH_OBJECT_OPTIONS,
            usage: object_commands::HASH_OBJECT_USAGE,
            flags: ParseFlags::empty(),
            run: plumbing::hash_object,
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
        handler: Handler::Raw(|args| history_commands::log(args, false)),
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
        name: "merge-base",
        handler: Handler::Parsed {
            options: history_commands::MERGE_BASE_OPTIONS,
            usage: history_commands::MERGE_BASE_USAGE,
            flags: ParseFlags::empty(),
            run: history_commands::merge_base,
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
        name: "pack-refs",
        handler: Handler::Parsed {
            options: pack_refs::OPTIONS,
            usage: pack_refs::USAGE,
            flags: ParseFlags::empty(),
            run: pack_refs::run,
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
        name: "receive-pack",
        handler: Handler::Parsed {
            options: transport_commands::SERVER_OPTIONS,
            usage: transport_commands::SERVER_USAGE,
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
        handler: Handler::Raw(refs::run),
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
        name: "reset",
        handler: Handler::Raw(checkout::reset),
    },
    CommandEntry {
        name: "restore",
        handler: Handler::Raw(checkout::restore),
    },
    CommandEntry {
        name: "rev-list",
        handler: Handler::Raw(history_commands::rev_list),
    },
    CommandEntry {
        name: "rev-parse",
        handler: Handler::Raw(rev_parse::run),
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
        name: "show",
        handler: Handler::Raw(|args| history_commands::log(args, true)),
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
        name: "status",
        handler: Handler::Parsed {
            options: status::OPTIONS,
            usage: status::USAGE,
            flags: ParseFlags::empty(),
            run: status::run,
        },
    },
    CommandEntry {
        name: "switch",
        handler: Handler::Raw(checkout::switch),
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
        name: "update-index",
        handler: Handler::Raw(update_index::run),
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
            options: transport_commands::SERVER_OPTIONS,
            usage: transport_commands::SERVER_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::upload_archive,
        },
    },
    CommandEntry {
        name: "upload-pack",
        handler: Handler::Parsed {
            options: transport_commands::SERVER_OPTIONS,
            usage: transport_commands::SERVER_USAGE,
            flags: ParseFlags::empty(),
            run: transport_commands::upload_pack,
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
            Handler::Raw(handler) => handler(args),
            Handler::Parsed {
                options,
                usage,
                flags,
                run,
            } => {
                let parsed = parse_declarative(args, options, usage, flags)?;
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
    fn migrated_commands_use_the_declarative_registry() {
        for name in [
            "add",
            "branch",
            "cat-file",
            "check-attr",
            "check-ignore",
            "check-ref-format",
            "checkout-index",
            "clone",
            "bundle",
            "fetch",
            "fetch-pack",
            "ls-remote",
            "pull",
            "push",
            "receive-pack",
            "remote",
            "send-pack",
            "upload-archive",
            "upload-pack",
            "clean",
            "commit",
            "commit-tree",
            "describe",
            "for-each-ref",
            "hash-object",
            "init",
            "ls-files",
            "ls-tree",
            "merge-base",
            "mv",
            "mktag",
            "mktree",
            "name-rev",
            "pack-refs",
            "read-tree",
            "reflog",
            "rm",
            "show-ref",
            "status",
            "symbolic-ref",
            "tag",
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
}
