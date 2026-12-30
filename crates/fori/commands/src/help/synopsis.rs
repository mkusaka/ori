// Short synopses from Git v2.98.0 builtins (`git <name> -h`, C locale).
pub(super) fn lookup(name: &[u8]) -> Option<&'static str> {
    Some(match name {
        b"add" => "usage: git add [<options>] [--] <pathspec>...",
        b"am" => {
            "usage: git am [<options>] [(<mbox> | <Maildir>)...]\n   or: git am [<options>] (--continue | --skip | --abort)"
        }
        b"annotate" => "usage: git annotate [<options>] [<rev-opts>] [<rev>] [--] <file>",
        b"apply" => "usage: git apply [<options>] [<patch>...]",
        b"archive" => {
            "usage: git archive [<options>] <tree-ish> [<path>...]\n   or: git archive --list\n   or: git archive --remote <repo> [--exec <cmd>] [<options>] <tree-ish> [<path>...]\n   or: git archive --remote <repo> [--exec <cmd>] --list"
        }
        b"backfill" => {
            "usage: git backfill [--min-batch-size=<n>] [--[no-]sparse] [--[no-]include-edges] [<revision-range>]"
        }
        b"bisect" => {
            "usage: git bisect start [--term-(bad|new)=<term-new> --term-(good|old)=<term-old>]\n                        [--no-checkout] [--first-parent] [--reset-when-found[=<where>]] [<bad> [<good>...]] [--] [<pathspec>...]\n   or: git bisect (bad|new|<term-new>) [<rev>]\n   or: git bisect (good|old|<term-old>) [<rev>...]\n   or: git bisect terms [--term-(good|old) | --term-(bad|new)]\n   or: git bisect skip [(<rev>|<range>)...]\n   or: git bisect next\n   or: git bisect reset [<commit>]\n   or: git bisect (visualize|view)\n   or: git bisect replay <logfile>\n   or: git bisect log\n   or: git bisect run [--reset-when-found[=<where>]] <cmd> [<arg>...]\n   or: git bisect help"
        }
        b"blame" => "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>",
        b"branch" => {
            "usage: git branch [<options>] [-r | -a] [--merged] [--no-merged] [(--forked <branch>)...]\n   or: git branch [<options>] [-f] [--recurse-submodules] <branch-name> [<start-point>]\n   or: git branch [<options>] [-l] [<pattern>...]\n   or: git branch [<options>] [-r] (-d | -D) <branch-name>...\n   or: git branch [<options>] (-m | -M) [<old-branch>] <new-branch>\n   or: git branch [<options>] (-c | -C) [<old-branch>] <new-branch>\n   or: git branch [<options>] [-r | -a] [--points-at]\n   or: git branch [<options>] [-r | -a] [--format]\n   or: git branch [<options>] (--delete-merged <pattern>)... [<branch-pattern>...]"
        }
        b"bugreport" => {
            "usage: git bugreport [(-o | --output-directory) <path>]\n                     [(-s | --suffix) <format> | --no-suffix]\n                     [--diagnose[=<mode>]]"
        }
        b"bundle" => {
            "usage: git bundle create [-q | --quiet | --progress]\n                         [--version=<version>] <file> <git-rev-list-args>\n   or: git bundle verify [-q | --quiet] <file>\n   or: git bundle list-heads <file> [<refname>...]\n   or: git bundle unbundle [--progress] <file> [<refname>...]"
        }
        b"cat-file" => {
            "usage: git cat-file <type> <object>\n   or: git cat-file (-e | -p | -t | -s) <object>\n   or: git cat-file (--textconv | --filters)\n                    [<rev>:<path|tree-ish> | --path=<path|tree-ish> <rev>]\n   or: git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]\n                    [--buffer] [--follow-symlinks] [--unordered]\n                    [--textconv | --filters] [-Z]"
        }
        b"check-attr" => {
            "usage: git check-attr [--source <tree-ish>] [-a | --all | <attr>...] [--] <pathname>...\n   or: git check-attr --stdin [-z] [--source <tree-ish>] [-a | --all | <attr>...]"
        }
        b"check-ignore" => {
            "usage: git check-ignore [<options>] <pathname>...\n   or: git check-ignore [<options>] --stdin"
        }
        b"check-mailmap" => "usage: git check-mailmap [<options>] <contact>...",
        b"check-ref-format" => {
            "usage: git check-ref-format [--normalize] [<options>] <refname>\n   or: git check-ref-format --branch <branchname-shorthand>"
        }
        b"checkout" => {
            "usage: git checkout [<options>] <branch>\n   or: git checkout [<options>] [<branch>] -- <file>..."
        }
        b"checkout--worker" => "usage: git checkout--worker [<options>]",
        b"checkout-index" => "usage: git checkout-index [<options>] [--] [<file>...]",
        b"cherry" => "usage: git cherry [-v] [<upstream> [<head> [<limit>]]]",
        b"cherry-pick" => {
            "usage: git cherry-pick [--edit] [-n] [-m <parent-number>] [-s] [-x] [--ff]\n                       [-S[<keyid>]] <commit>...\n   or: git cherry-pick (--continue | --skip | --abort | --quit)"
        }
        b"clean" => "usage: git clean [-d] [-f] [-i] [-n] [-q] [-e <pattern>] [-x | -X] [--] [<pathspec>...]",
        b"clone" => "usage: git clone [<options>] [--] <repo> [<dir>]",
        b"column" => "usage: git column [<options>]",
        b"commit" => {
            "usage: git commit [-a | --interactive | --patch] [-s] [-v] [-u[<mode>]] [--amend]\n                  [--dry-run] [(-c | -C | --squash) <commit> | --fixup [(amend|reword):]<commit>]\n                  [-F <file> | -m <msg>] [--reset-author] [--allow-empty]\n                  [--allow-empty-message] [--no-verify] [-e] [--author=<author>]\n                  [--date=<date>] [--cleanup=<mode>] [--[no-]status]\n                  [-i | -o] [--pathspec-from-file=<file> [--pathspec-file-nul]]\n                  [(--trailer <token>[(=|:)<value>])...] [-S[<keyid>]]\n                  [--] [<pathspec>...]"
        }
        b"commit-graph" => {
            "usage: git commit-graph verify [--object-dir <dir>] [--shallow] [--[no-]progress]\n   or: git commit-graph write [--object-dir <dir>] [--append]\n                              [--split[=<strategy>]] [--reachable | --stdin-packs | --stdin-commits]\n                              [--changed-paths] [--[no-]max-new-filters <n>] [--[no-]progress]\n                              <split-options>"
        }
        b"commit-tree" => {
            "usage: git commit-tree <tree> [(-p <parent>)...]\n   or: git commit-tree [(-p <parent>)...] [-S[<keyid>]] [(-m <message>)...]\n                       [(-F <file>)...] <tree>"
        }
        b"config" => {
            "usage: git config list [<file-option>] [<display-option>] [--includes]\n   or: git config get [<file-option>] [<display-option>] [--includes] [--all] [--regexp] [--value=<pattern>] [--fixed-value] [--default=<default>] [--url=<url>] <name>\n   or: git config set [<file-option>] [--type=<type>] [--all] [--value=<pattern>] [--fixed-value] <name> <value>\n   or: git config unset [<file-option>] [--all] [--value=<pattern>] [--fixed-value] <name>\n   or: git config rename-section [<file-option>] <old-name> <new-name>\n   or: git config remove-section [<file-option>] <name>\n   or: git config edit [<file-option>]\n   or: git config [<file-option>] --get-colorbool <name> [<stdout-is-tty>]"
        }
        b"count-objects" => "usage: git count-objects [-v] [-H | --human-readable]",
        b"credential" => "usage: git credential (fill|approve|reject)",
        b"credential-cache" => "usage: git credential-cache [<options>] <action>",
        b"credential-cache--daemon" => "usage: git credential-cache--daemon [--debug] <socket-path>",
        b"credential-store" => "usage: git credential-store [<options>] <action>",
        b"describe" => {
            "usage: git describe [--all] [--tags] [--contains] [--abbrev=<n>] [<commit-ish>...]\n   or: git describe [--all] [--tags] [--contains] [--abbrev=<n>] --dirty[=<mark>]\n   or: git describe <blob>"
        }
        b"diagnose" => {
            "usage: git diagnose [(-o | --output-directory) <path>] [(-s | --suffix) <format>]\n                    [--mode=<mode>]"
        }
        b"diff" => "usage: git diff --no-index [<options>] <path> <path> [<pathspec>...]",
        b"diff-files" => {
            "usage: git diff-files [-q] [-0 | -1 | -2 | -3 | -c | --cc] [<common-diff-options>] [<path>...]"
        }
        b"diff-index" => {
            "usage: git diff-index [-m] [--cached] [--merge-base] [<common-diff-options>] <tree-ish> [<path>...]"
        }
        b"diff-pairs" => "usage: git diff-pairs -z [<diff-options>]",
        b"diff-tree" => {
            "usage: git diff-tree [--stdin] [-m] [-s] [-v] [--no-commit-id] [--pretty]\n              [-t] [-r] [-c | --cc] [--combined-all-paths] [--root] [--merge-base]\n              [<common-diff-options>] <tree-ish> [<tree-ish>] [<path>...]"
        }
        b"difftool" => "usage: git difftool [<options>] [<commit> [<commit>]] [--] [<path>...]",
        b"fast-export" => "usage: git fast-export [<options>] [<revision-range>] [[--] <path>...]",
        b"fast-import" => "usage: git fast-import [<options>]",
        b"fetch" => {
            "usage: git fetch [<options>] [<repository> [<refspec>...]]\n   or: git fetch [<options>] <group>\n   or: git fetch --multiple [<options>] [(<repository>|<group>)...]\n   or: git fetch --all [<options>]"
        }
        b"fetch-pack" => {
            "usage: git fetch-pack [--all] [--stdin] [--quiet | -q] [--keep | -k] [--thin] [--include-tag] [--upload-pack=<git-upload-pack>] [--depth=<n>] [--no-progress] [--diag-url] [-v] [<host>:]<directory> [<refs>...]"
        }
        b"fmt-merge-msg" => "usage: git fmt-merge-msg [-m <message>] [--log[=<n>] | --no-log] [--file <file>]",
        b"for-each-ref" => {
            "usage: git for-each-ref [--count=<count>] [--shell|--perl|--python|--tcl]\n                                [(--sort=<key>)...] [--format=<format>]\n                                [--include-root-refs] [--points-at=<object>]\n                                [--merged[=<object>]] [--no-merged[=<object>]]\n                                [--contains[=<object>]] [--no-contains[=<object>]]\n                                [(--exclude=<pattern>)...] [--start-after=<marker>]\n                                [ --stdin | (<pattern>...)]"
        }
        b"for-each-repo" => "usage: git for-each-repo --config=<config> [--] <arguments>",
        b"format-patch" => "usage: git format-patch [<options>] [<since> | <revision-range>]",
        b"format-rev" => {
            "usage: (EXPERIMENTAL!) git format-rev --stdin-mode=<mode> --format=<pretty> [--[no-]notes=<ref>] [-z] [--[no-]null-output] [--[no-]null-input]"
        }
        b"fsck" => {
            "usage: git fsck [--tags] [--root] [--unreachable] [--cache] [--no-reflogs]\n                [--[no-]full] [--strict] [--verbose] [--lost-found]\n                [--[no-]dangling] [--[no-]progress] [--connectivity-only]\n                [--[no-]name-objects] [--[no-]references] [<object>...]"
        }
        b"fsck-objects" => {
            "usage: git fsck [--tags] [--root] [--unreachable] [--cache] [--no-reflogs]\n                [--[no-]full] [--strict] [--verbose] [--lost-found]\n                [--[no-]dangling] [--[no-]progress] [--connectivity-only]\n                [--[no-]name-objects] [--[no-]references] [<object>...]"
        }
        b"fsmonitor--daemon" => {
            "usage: git fsmonitor--daemon start [<options>]\n   or: git fsmonitor--daemon run [<options>]\n   or: git fsmonitor--daemon stop\n   or: git fsmonitor--daemon status"
        }
        b"gc" => "usage: git gc [<options>]",
        b"get-tar-commit-id" => "usage: git get-tar-commit-id",
        b"grep" => "usage: git grep [<options>] [-e] <pattern> [<rev>...] [[--] <path>...]",
        b"hash-object" => {
            "usage: git hash-object [-t <type>] [-w] [--path=<file> | --no-filters]\n                       [--stdin [--literally]] [--] <file>...\n   or: git hash-object [-t <type>] [-w] --stdin-paths [--no-filters]"
        }
        b"help" => {
            "usage: git help [-a|--all] [--[no-]verbose] [--[no-]external-commands] [--[no-]aliases]\n   or: git help [[-i|--info] [-m|--man] [-w|--web]] [<command>|<doc>]\n   or: git help [-g|--guides]\n   or: git help [-c|--config]\n   or: git help [--user-interfaces]\n   or: git help [--developer-interfaces]"
        }
        b"history" => {
            "usage: git history drop <commit> [--dry-run] [--update-refs=(branches|head)] [--empty=(drop|keep|abort)] [--[no-]gpg-sign[=<key-id>]]\n   or: git history fixup <commit> [--dry-run] [--update-refs=(branches|head)] [--reedit-message] [--empty=(drop|keep|abort)] [--[no-]gpg-sign[=<key-id>]]\n   or: git history reword <commit> [--dry-run] [--update-refs=(branches|head)] [--[no-]gpg-sign[=<key-id>]]\n   or: git history split <commit> [--dry-run] [--update-refs=(branches|head)] [--[no-]gpg-sign[=<key-id>]] [--] [<pathspec>...]\n   or: git history squash [--dry-run] [--update-refs=(branches|head)] [--[no-]edit] [--[no-]gpg-sign[=<key-id>]] <revision-range>"
        }
        b"hook" => {
            "usage: git hook run [--allow-unknown-hook-name] [--ignore-missing] [--to-stdin=<path>] [(-j|--jobs) <n>]\n       <hook-name> [-- <hook-args>]\n   or: git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <hook-name>\n"
        }
        b"index-pack" => {
            "usage: git index-pack [-v] [-o <index-file>] [--keep | --keep=<msg>] [--[no-]rev-index] [--verify] [--strict[=<msg-id>=<severity>...]] [--fsck-objects[=<msg-id>=<severity>...]] (<pack-file> | --stdin [--fix-thin] [<pack-file>])"
        }
        b"init" => {
            "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [--ref-storage-format=<format>] [--object-storage-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]"
        }
        b"init-db" => {
            "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [--ref-storage-format=<format>] [--object-storage-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]"
        }
        b"interpret-trailers" => {
            r#"usage: git interpret-trailers [--in-place] [--trim-empty]
                              [(--trailer (<key>|<key-alias>)[(=|:)<value>])...]
                              [--parse] [<file>...]

    --[no-]in-place       edit files in place
    --[no-]trim-empty     trim empty trailers
    --[no-]where <placement>
                          where to place the new trailer
    --[no-]if-exists <action>
                          action if trailer already exists
    --[no-]if-missing <action>
                          action if trailer is missing
    --[no-]only-trailers  output only the trailers
    --[no-]only-input     do not apply trailer.<key-alias> configuration variables
    --[no-]unfold         reformat multiline trailer values as single-line values
    --parse               alias for --only-trailers --only-input --unfold
    --no-divider          do not treat "---" as the end of input
    --divider             opposite of --no-divider
    --[no-]trailer <trailer>
                          trailer(s) to add
"#
        }
        b"last-modified" => {
            "usage: git last-modified [--recursive] [--show-trees] [--max-depth=<depth>] [-z]\n                         [<revision-range>] [[--] <pathspec>...]"
        }
        b"log" => {
            "usage: git log [<options>] [<revision-range>] [[--] <path>...]\n   or: git show [<options>] <object>..."
        }
        b"ls-files" => "usage: git ls-files [<options>] [<file>...]",
        b"ls-remote" => {
            "usage: git ls-remote [--branches] [--tags] [--refs] [--upload-pack=<exec>]\n                     [-q | --quiet] [--exit-code] [--get-url] [--sort=<key>]\n                     [--symref] [--show-object-format]\n                     [<repository> [<patterns>...]]"
        }
        b"ls-tree" => "usage: git ls-tree [<options>] <tree-ish> [<path>...]",
        b"mailinfo" => "usage: git mailinfo [<options>] <msg> <patch> < mail >info",
        b"mailsplit" => {
            "usage: git mailsplit [-d<prec>] [-f<n>] [-b] [--keep-cr] -o<directory> [(<mbox>|<Maildir>)...]"
        }
        b"maintenance" => "usage: git maintenance <subcommand> [<options>]",
        b"merge" => "usage: git merge [<options>] [<commit>...]\n   or: git merge --abort\n   or: git merge --continue",
        b"merge-base" => {
            "usage: git merge-base [-a | --all] <commit> <commit>...\n   or: git merge-base [-a | --all] --octopus <commit>...\n   or: git merge-base --is-ancestor <commit> <commit>\n   or: git merge-base --independent <commit>...\n   or: git merge-base --fork-point <ref> [<commit>]"
        }
        b"merge-file" => {
            "usage: git merge-file [<options>] [-L <name1> [-L <orig> [-L <name2>]]] <file1> <orig-file> <file2>"
        }
        b"merge-index" => "usage: git merge-index [-o] [-q] <merge-program> (-a | [--] [<filename>...])",
        b"merge-ours" => "usage: git merge-ours <base>... -- HEAD <remote>...",
        b"merge-recursive" => "usage: git merge-recursive <base>... -- <head> <remote> ...",
        b"merge-recursive-ours" => "usage: git merge-recursive-ours <base>... -- <head> <remote> ...",
        b"merge-recursive-theirs" => "usage: git merge-recursive-theirs <base>... -- <head> <remote> ...",
        b"merge-subtree" => "usage: git merge-subtree <base>... -- <head> <remote> ...",
        b"merge-tree" => {
            "usage: git merge-tree [--write-tree] [<options>] <branch1> <branch2>\n   or: git merge-tree [--trivial-merge] <base-tree> <branch1> <branch2>"
        }
        b"mktag" => "usage: git mktag\n\n    --[no-]strict         enable more strict checking\n",
        b"mktree" => "usage: git mktree [-z] [--missing] [--batch]",
        b"multi-pack-index" => {
            "usage: git multi-pack-index [<options>] write [--preferred-pack=<pack>]\n         [--[no-]bitmap] [--[no-]incremental] [--[no-]stdin-packs]\n         [--refs-snapshot=<path>] [--[no-]write-chain-file]\n         [--base=<checksum>]\n   or: git multi-pack-index [<options>] compact [--[no-]incremental]\n         [--[no-]bitmap] [--base=<checksum>] [--[no-]write-chain-file]\n         <from> <to>\n   or: git multi-pack-index [<options>] verify\n   or: git multi-pack-index [<options>] expire\n   or: git multi-pack-index [<options>] repack [--batch-size=<size>]"
        }
        b"mv" => {
            "usage: git mv [-v] [-f] [-n] [-k] <source> <destination>\n   or: git mv [-v] [-f] [-n] [-k] <source>... <destination-directory>"
        }
        b"name-rev" => {
            "usage: git name-rev [<options>] <commit>...\n   or: git name-rev [<options>] --all\n   or: git name-rev [<options>] --annotate-stdin"
        }
        b"notes" => {
            "usage: git notes [--ref <notes-ref>] [list [<object>]]\n   or: git notes [--ref <notes-ref>] add [-f] [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>] [-e]\n   or: git notes [--ref <notes-ref>] copy [-f] <from-object> <to-object>\n   or: git notes [--ref <notes-ref>] append [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>] [-e]\n   or: git notes [--ref <notes-ref>] edit [--allow-empty] [<object>]\n   or: git notes [--ref <notes-ref>] show [<object>]\n   or: git notes [--ref <notes-ref>] merge [-v | -q] [-s <strategy>] <notes-ref>\n   or: git notes merge --commit [-v | -q]\n   or: git notes merge --abort [-v | -q]\n   or: git notes [--ref <notes-ref>] remove [<object>...]\n   or: git notes [--ref <notes-ref>] prune [-n] [-v]\n   or: git notes [--ref <notes-ref>] get-ref"
        }
        b"pack-objects" => {
            "usage: git pack-objects [-q | --progress | --all-progress] [--all-progress-implied]\n                        [--no-reuse-delta] [--delta-base-offset] [--non-empty]\n                        [--local] [--incremental] [--window=<n>] [--depth=<n>]\n                        [--revs [--unpacked | --all]] [--keep-pack=<pack-name>]\n                        [--cruft] [--cruft-expiration=<time>]\n                        [--stdout [--filter=<filter-spec>] | <base-name>]\n                        [--shallow] [--keep-true-parents] [--[no-]sparse]\n                        [--name-hash-version=<n>] [--path-walk] < <object-list>"
        }
        b"pack-redundant" => "usage: git pack-redundant [--verbose] [--alt-odb] (--all | <pack-filename>...)",
        b"pack-refs" => {
            "usage: git pack-refs [--all] [--no-prune] [--auto] [--include <pattern>] [--exclude <pattern>]"
        }
        b"patch-id" => "usage: git patch-id [--stable | --unstable | --verbatim]",
        b"pickaxe" => "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>",
        b"prune" => "usage: git prune [-n] [-v] [--progress] [--expire <time>] [--] [<head>...]",
        b"prune-packed" => "usage: git prune-packed [-n | --dry-run] [-q | --quiet]",
        b"pull" => "usage: git pull [<options>] [<repository> [<refspec>...]]",
        b"push" => "usage: git push [<options>] [<repository> [<refspec>...]]",
        b"range-diff" => {
            "usage: git range-diff [<options>] <old-base>..<old-tip> <new-base>..<new-tip>\n   or: git range-diff [<options>] <old-tip>...<new-tip>\n   or: git range-diff [<options>] <base> <old-tip> <new-tip>"
        }
        b"read-tree" => {
            "usage: git read-tree [(-m [--trivial] [--aggressive] | --reset | --prefix=<prefix>)\n                     [-u | -i]] [--index-output=<file>] [--no-sparse-checkout]\n                     (--empty | <tree-ish1> [<tree-ish2> [<tree-ish3>]])"
        }
        b"rebase" => {
            "usage: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase> | --keep-base] [<upstream> [<branch>]]\n   or: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase>] --root [<branch>]\n   or: git rebase --continue | --abort | --skip | --edit-todo"
        }
        b"receive-pack" => "usage: git receive-pack <git-dir>",
        b"reflog" => {
            "usage: git reflog [show] [<log-options>] [<ref>]\n   or: git reflog list\n   or: git reflog exists <ref>\n   or: git reflog write <ref> <old-oid> <new-oid> <message>\n   or: git reflog delete [--rewrite] [--updateref]\n                         [--dry-run | -n] [--verbose] <ref>@{<specifier>}...\n   or: git reflog drop [--all [--single-worktree] | <refs>...]\n   or: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]\n                         [--rewrite] [--updateref] [--stale-fix]\n                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]"
        }
        b"refs" => {
            "usage: git refs migrate --ref-storage-format=<format> [--no-reflog] [--dry-run]\n   or: git refs verify [--strict] [--verbose]\n   or: git refs optimize [--all] [--no-prune] [--auto] [--include <pattern>] [--exclude <pattern>]\n   or: git refs list [--count=<count>] [--shell|--perl|--python|--tcl]\n                                [(--sort=<key>)...] [--format=<format>]\n                                [--include-root-refs] [--points-at=<object>]\n                                [--merged[=<object>]] [--no-merged[=<object>]]\n                                [--contains[=<object>]] [--no-contains[=<object>]]\n                                [(--exclude=<pattern>)...] [--start-after=<marker>]\n                                [ --stdin | (<pattern>...)]\n   or: git refs exists <ref>\n   or: git refs create [--message=<reason>] [--no-deref] [--create-reflog] <ref> <new-value>\n   or: git refs delete [--message=<reason>] [--no-deref] <ref> [<old-value>]\n   or: git refs update [--message=<reason>] [--no-deref] [--create-reflog] <ref> <new-value> [<old-value>]\n   or: git refs rename [--message=<reason>] <old-ref> <new-ref>"
        }
        b"remote" => {
            "usage: git remote [-v | --verbose]\n   or: git remote add [-t <branch>] [-m <master>] [-f] [--tags | --no-tags] [--mirror=<fetch|push>] <name> <url>\n   or: git remote rename [--[no-]progress] <old> <new>\n   or: git remote remove <name>\n   or: git remote set-head <name> (-a | --auto | -d | --delete | <branch>)\n   or: git remote [-v | --verbose] show [-n] <name>\n   or: git remote prune [-n | --dry-run] <name>\n   or: git remote [-v | --verbose] update [-p | --prune] [(<group> | <remote>)...]\n   or: git remote set-branches [--add] <name> <branch>...\n   or: git remote get-url [--push] [--all] <name>\n   or: git remote set-url [--push] <name> <newurl> [<oldurl>]\n   or: git remote set-url --add <name> <newurl>\n   or: git remote set-url --delete <name> <url>"
        }
        b"remote-ext" => "usage: git remote-ext <remote> <url>",
        b"remote-fd" => "usage: git remote-fd <remote> <url>",
        b"repack" => {
            "usage: git repack [-a] [-A] [-d] [-f] [-F] [-l] [-n] [-q] [-b] [-m]\n       [--window=<n>] [--depth=<n>] [--threads=<n>] [--keep-pack=<pack-name>]\n       [--write-midx[=<mode>]] [--name-hash-version=<n>] [--path-walk]\n       [--filter=<filter-spec>] [--drop-filtered [--dry-run]]"
        }
        b"replace" => {
            "usage: git replace [-f] <object> <replacement>\n   or: git replace [-f] --edit <object>\n   or: git replace [-f] --graft <commit> [<parent>...]\n   or: git replace [-f] --convert-graft-file\n   or: git replace -d <object>...\n   or: git replace [--format=<format>] [-l [<pattern>]]"
        }
        b"replay" => {
            "usage: (EXPERIMENTAL!) git replay ([--contained] --onto=<newbase> | --advance=<branch> | --revert=<branch>)\n       [--ref=<ref>] [--ref-action=<mode>] [--linearize] <revision-range>"
        }
        b"repo" => {
            "usage: git repo info [--format=(lines|nul) | -z] [--all | <key>...]\n   or: git repo info --keys [--format=(lines|nul) | -z]\n   or: git repo structure [--format=(table|lines|nul) | -z]"
        }
        b"rerere" => "usage: git rerere [clear | forget <pathspec>... | diff | status | remaining | gc]",
        b"reset" => {
            "usage: git reset [--mixed | --soft | --hard | --merge | --keep] [-q] [<commit>]\n   or: git reset [-q] [<tree-ish>] [--] <pathspec>...\n   or: git reset [-q] [--pathspec-from-file [--pathspec-file-nul]] [<tree-ish>]\n   or: git reset --patch [<tree-ish>] [--] [<pathspec>...]"
        }
        b"restore" => "usage: git restore [<options>] [--source=<branch>] <file>...",
        b"rev-list" => "usage: git rev-list [<options>] <commit>... [--] [<path>...]",
        b"rev-parse" => {
            "usage: git rev-parse --parseopt [<options>] -- [<args>...]\n   or: git rev-parse --sq-quote [<arg>...]\n   or: git rev-parse [<options>] [<arg>...]"
        }
        b"revert" => {
            "usage: git revert [--[no-]edit] [-n] [-m <parent-number>] [-s] [-S[<keyid>]] <commit>...\n   or: git revert (--continue | --skip | --abort | --quit)"
        }
        b"rm" => {
            "usage: git rm [-f | --force] [-n] [-r] [--cached] [--ignore-unmatch]\n              [--quiet] [--pathspec-from-file=<file> [--pathspec-file-nul]]\n              [--] [<pathspec>...]"
        }
        b"send-pack" => {
            "usage: git send-pack [--mirror] [--dry-run] [--force]\n                     [--receive-pack=<git-receive-pack>]\n                     [--verbose] [--thin] [--atomic]\n                     [--[no-]signed | --signed=(true|false|if-asked)]\n                     [<host>:]<directory> (--all | <ref>...)"
        }
        b"shortlog" => {
            "usage: git shortlog [<options>] [<revision-range>] [[--] <path>...]\n   or: git log --pretty=short | git shortlog [<options>]"
        }
        b"show" => {
            "usage: git log [<options>] [<revision-range>] [[--] <path>...]\n   or: git show [<options>] <object>..."
        }
        b"show-branch" => {
            "usage: git show-branch [-a | --all] [-r | --remotes] [--topo-order | --date-order]\n                       [--current] [--color[=<when>] | --no-color] [--sparse]\n                       [--more=<n> | --list | --independent | --merge-base]\n                       [--no-name | --sha1-name] [--topics]\n                       [(<rev> | <glob>)...]\n   or: git show-branch (-g | --reflog)[=<n>[,<base>]] [--list] [<ref>]"
        }
        b"show-index" => "usage: git show-index [--object-format=<hash-algorithm>] < <pack-idx-file>",
        b"show-ref" => {
            "usage: git show-ref [--head] [-d | --dereference]\n                    [-s | --hash[=<n>]] [--abbrev[=<n>]] [--branches] [--tags]\n                    [--] [<pattern>...]\n   or: git show-ref --verify [-q | --quiet] [-d | --dereference]\n                    [-s | --hash[=<n>]] [--abbrev[=<n>]]\n                    [--] [<ref>...]\n   or: git show-ref --exclude-existing[=<pattern>]\n   or: git show-ref --exists <ref>"
        }
        b"sparse-checkout" => {
            "usage: git sparse-checkout (init | list | set | add | reapply | disable | check-rules | clean) [<options>]"
        }
        b"stage" => "usage: git add [<options>] [--] <pathspec>...",
        b"stash" => {
            "usage: git stash list [<log-options>]\n   or: git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]\n   or: git stash drop [-q | --quiet] [<stash>]\n   or: git stash pop [--index] [-q | --quiet] [<stash>]\n   or: git stash apply [--index] [-q | --quiet] [--label-ours=<label>] [--label-theirs=<label>] [--label-base=<label>] [<stash>]\n   or: git stash branch <branchname> [<stash>]\n   or: git stash [push] [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]\n                 [-u | --include-untracked] [-a | --all] [(-m | --message) <message>]\n                 [--pathspec-from-file=<file> [--pathspec-file-nul]]\n                 [--] [<pathspec>...]\n   or: git stash clear\n   or: git stash create [<message>]\n   or: git stash store [(-m | --message) <message>] [-q | --quiet] <commit>\n   or: git stash export (--print | --to-ref <ref>) [<stash>...]\n   or: git stash import <commit>"
        }
        b"status" => "usage: git status [<options>] [--] [<pathspec>...]",
        b"stripspace" => "usage: git stripspace [-s | --strip-comments]\n   or: git stripspace [-c | --comment-lines]",
        b"submodule--helper" => "usage: git submodule--helper <command>",
        b"switch" => "usage: git switch [<options>] [<branch>]",
        b"symbolic-ref" => {
            "usage: git symbolic-ref [-m <reason>] <name> <ref>\n   or: git symbolic-ref [-q] [--short] [--no-recurse] <name>\n   or: git symbolic-ref --delete [-q] <name>"
        }
        b"tag" => {
            "usage: git tag [-a | -s | -u <key-id>] [-f] [-m <msg> | -F <file>] [-e]\n               [(--trailer <token>[(=|:)<value>])...]\n               <tagname> [<commit> | <object>]\n   or: git tag -d <tagname>...\n   or: git tag [-n[<num>]] -l [--contains <commit>] [--no-contains <commit>]\n               [--points-at <object>] [--column[=<options>] | --no-column]\n               [--create-reflog] [--sort=<key>] [--format=<format>]\n               [--merged <commit>] [--no-merged <commit>] [<pattern>...]\n   or: git tag -v [--format=<format>] <tagname>..."
        }
        b"unpack-file" => "usage: git unpack-file <blob>",
        b"unpack-objects" => "usage: git unpack-objects [-n] [-q] [-r] [--strict]",
        b"update-index" => "usage: git update-index [<options>] [--] [<file>...]",
        b"update-ref" => {
            "usage: git update-ref [<options>] -d <refname> [<old-oid>]\n   or: git update-ref [<options>]    <refname> <new-oid> [<old-oid>]\n   or: git update-ref [<options>] --stdin [-z] [--batch-updates]"
        }
        b"update-server-info" => "usage: git update-server-info [-f | --force]",
        b"upload-archive" => "usage: git upload-archive <repository>",
        b"upload-archive--writer" => "usage: git upload-archive <repository>",
        b"upload-pack" => {
            "usage: git-upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n                       [--advertise-refs] <directory>"
        }
        b"url-parse" => "usage: git url-parse [-c <component>] [--] <url>...",
        b"var" => "usage: git var [-z] -l\n   or: git var [-z] <variable>...",
        b"verify-commit" => "usage: git verify-commit [-v | --verbose] [--raw] <commit>...",
        b"verify-pack" => "usage: git verify-pack [-v | --verbose] [-s | --stat-only] [--] <pack>.idx...",
        b"verify-tag" => "usage: git verify-tag [-v | --verbose] [--format=<format>] [--raw] <tag>...",
        b"version" => "usage: git version [--build-options]",
        b"whatchanged" => {
            "usage: git log [<options>] [<revision-range>] [[--] <path>...]\n   or: git show [<options>] <object>..."
        }
        b"worktree" => {
            "usage: git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]\n                        [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]\n   or: git worktree list [-v | --porcelain [-z]]\n   or: git worktree lock [--reason <string>] <worktree>\n   or: git worktree move <worktree> <new-path>\n   or: git worktree prune [-n] [-v] [--expire <expire>]\n   or: git worktree remove [-f] <worktree>\n   or: git worktree repair [<path>...]\n   or: git worktree unlock <worktree>"
        }
        b"write-tree" => "usage: git write-tree [--missing-ok] [--prefix=<prefix>/]",
        _ => return None,
    })
}
