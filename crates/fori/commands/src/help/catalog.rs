// Git 2.98.0 command-list.txt and help.c: documentation topics, not dispatch permissions.
pub(super) const GUIDES: &str = "core-tutorial credentials cvs-migration datamodel diffcore everyday faq glossary mergeconflicts namespaces remote-helpers securityboundary submodules tutorial workflows";
pub(super) const INTERFACES: &str = "attributes cli hooks ignore mailmap modules repository-layout revisions";
pub(super) const DEVELOPER: &str = "format-bundle format-chunk format-commit-graph format-index format-pack format-signature protocol-capabilities protocol-common protocol-http protocol-pack protocol-v2";
pub(super) const SECTIONS: &[(&str, &str, &str)] = &[
    (
        "mainporcelain",
        "Main Porcelain Commands",
        "add am archive backfill bisect branch bundle checkout cherry-pick citool clean clone commit describe diff fetch format-patch gc gitk grep gui history init log maintenance merge mv notes pull push range-diff rebase reset restore revert rm scalar shortlog show sparse-checkout stash status submodule switch tag worktree",
    ),
    (
        "ancillarymanipulators",
        "Ancillary Commands / Manipulators",
        "config fast-export fast-import filter-branch mergetool pack-refs prune reflog refs remote repack replace",
    ),
    (
        "ancillaryinterrogators",
        "Ancillary Commands / Interrogators",
        "annotate blame bugreport count-objects diagnose difftool fsck gitweb help instaweb merge-tree rerere show-branch verify-commit verify-tag version whatchanged",
    ),
    (
        "foreignscminterface",
        "Interacting with Others",
        "archimport cvsexportcommit cvsimport cvsserver imap-send p4 quiltimport request-pull send-email svn",
    ),
    (
        "plumbingmanipulators",
        "Low-level Commands / Manipulators",
        "apply checkout-index commit-graph commit-tree hash-object index-pack merge-file merge-index mktag mktree multi-pack-index pack-objects prune-packed read-tree replay symbolic-ref unpack-objects update-index update-ref write-tree",
    ),
    (
        "plumbinginterrogators",
        "Low-level Commands / Interrogators",
        "cat-file cherry diff-files diff-index diff-pairs diff-tree for-each-ref for-each-repo format-rev get-tar-commit-id last-modified ls-files ls-remote ls-tree merge-base name-rev pack-redundant repo rev-list rev-parse show-index show-ref unpack-file var verify-pack",
    ),
    (
        "synchingrepositories",
        "Low-level Commands / Syncing Repositories",
        "daemon fetch-pack http-backend send-pack update-server-info",
    ),
    (
        "purehelpers",
        "Low-level Commands / Internal Helpers",
        "check-attr check-ignore check-mailmap check-ref-format column credential credential-cache credential-store fmt-merge-msg hook interpret-trailers mailinfo mailsplit merge-one-file patch-id sh-i18n sh-setup stripspace url-parse",
    ),
    ("userinterfaces", "User-facing repository, command and file interfaces", INTERFACES),
    ("developerinterfaces", "Developer-facing file formats, protocols and other interfaces", DEVELOPER),
];

// Git git.c commands[]: do not count external scripts integrated into fori as Git builtins.
pub(super) const BUILTINS: &str = "add am annotate apply archive backfill bisect blame branch bugreport bundle cat-file check-attr check-ignore check-mailmap check-ref-format checkout checkout--worker checkout-index cherry cherry-pick clean clone column commit commit-graph commit-tree config count-objects credential credential-cache credential-cache--daemon credential-store describe diagnose diff diff-files diff-index diff-pairs diff-tree difftool fast-export fast-import fetch fetch-pack fmt-merge-msg for-each-ref for-each-repo format-patch format-rev fsck fsck-objects fsmonitor--daemon gc get-tar-commit-id grep hash-object help history hook index-pack init init-db interpret-trailers last-modified log ls-files ls-remote ls-tree mailinfo mailsplit maintenance merge merge-base merge-file merge-index merge-ours merge-recursive merge-recursive-ours merge-recursive-theirs merge-subtree merge-tree mktag mktree multi-pack-index mv name-rev notes pack-objects pack-redundant pack-refs patch-id pickaxe prune prune-packed pull push range-diff read-tree rebase receive-pack reflog refs remote remote-ext remote-fd repack replace replay repo rerere reset restore rev-list rev-parse revert rm send-pack shortlog show show-branch show-index show-ref sparse-checkout stage stash status stripspace submodule--helper switch symbolic-ref tag unpack-file unpack-objects update-index update-ref update-server-info upload-archive upload-archive--writer upload-pack url-parse var verify-commit verify-pack verify-tag version whatchanged worktree write-tree";
