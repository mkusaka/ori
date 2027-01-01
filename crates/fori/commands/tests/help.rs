#![forbid(unsafe_code)]
//! Check parser spellings against rendered help, including shared option parsers.
#[path = "../src/help/options.rs"]
mod options;

use regex::Regex;
use std::collections::BTreeSet;

#[test]
fn parser_options_are_listed() -> Result<(), Box<dyn std::error::Error>> {
    // Ignore command-specific rejections and flags for other modes of shared parsers.
    let parsers = [
        ("status", "status", ""),
        ("add", "add add/patch", ""),
        ("commit", "commit/message add/patch", ""),
        ("switch", "switch", "--no-overlay --no-progress --ours --patch --theirs -2 -3 -B -b -l -p"),
        ("restore", "restore restore/patch add/patch", "--no-progress --no-conflict --no-merge"),
        ("log", "log log/search ranges rev_list", "--objects --count --no-pickaxe-regex"),
        (
            "diff",
            "diff_tree/options diff_tree/words diff_tree/dirstat diff_tree/no_index diff_tree/colour/moved",
            "--graph --no-graph --no-rename --combined-all-paths --remerge-diff --regexp-ignore-case --no-pickaxe-regex --encoding -m -t -i",
        ),
        ("push", "push", "--no-ipv4 --no-ipv6"),
        ("send-pack", "push/plumbing", ""),
        ("pull", "pull pull/args fetch", "--no-ipv4 --no-ipv6"),
        ("fetch", "fetch", "--no-ipv4 --no-ipv6"),
        ("merge", "merge/options merge/forward", ""),
        ("rebase", "sequence/rebase", ""),
        (
            "stash",
            "stash stash/show stash/store stash/apply stash/exchange add/path_file add/patch diff_tree/options diff_tree/words diff_tree/dirstat diff_tree/colour/moved",
            "--no-auto-advance --no-rename --graph --no-graph --combined-all-paths --remerge-diff --no-pickaxe-regex --find-object --merge-base --cached --staged --encoding -t",
        ),
        ("branch", "branch branch/change", "--html --man --info --no-all --no-remotes --set-upstream"),
        ("tag", "tag tag/options", ""),
        ("clone", "clone", ""),
    ];
    let literal = Regex::new(r#"(?:b|== )"(--[a-zA-Z0-9-]*[a-zA-Z0-9]|-[a-zA-Z0-9])(?:=|")"#)?;
    let short = Regex::new(r"b'([A-Za-z])'")?;
    let bare_flag = Regex::new(r#"b"([A-Za-z][a-z-]*)""#)?;
    let spelling = Regex::new(r"^--?[a-zA-Z0-9-]+")?;
    let mut missing = BTreeSet::new();
    for (name, sources, excluded) in parsers {
        let mut output = Vec::new();
        options::write(&mut output, name.as_bytes())?;
        let help = std::str::from_utf8(&output)?;
        let listed: BTreeSet<_> =
            help.split_ascii_whitespace().filter_map(|s| spelling.find(s).map(|m| m.as_str())).collect();
        assert!(!listed.is_empty(), "no help for {name}");
        let mut check = |flag: &str| {
            // This is an argument delimiter, not a command-specific option.
            if flag == "--end-of-options" {
                return;
            }
            // These spellings are parsed solely to reject the request.
            if matches!(
                (name, flag),
                ("fetch" | "pull", "--noshallow")
                    | (
                        "pull",
                        "--porcelain"
                            | "--no-porcelain"
                            | "--stdin"
                            | "--no-stdin"
                            | "--prefetch"
                            | "--no-prefetch"
                            | "--write-fetch-head"
                            | "--no-write-fetch-head"
                            | "--multiple"
                            | "--atomic"
                            | "--prune-tags"
                            | "--update-head-ok"
                            | "--filter"
                            | "--refetch"
                            | "--negotiate-only"
                            | "--submodule-prefix"
                            | "--recurse-submodules-default"
                            | "--write-commit-graph"
                            | "--auto-maintenance"
                            | "--auto-gc"
                    )
                    | ("send-pack", "--stateless-rpc")
                    | ("stash", "--no-only-untracked")
            ) {
                assert!(!listed.contains(flag), "{name} advertises rejected option {flag}");
            } else if !listed.contains(flag) && !excluded.split_ascii_whitespace().any(|s| s == flag) {
                missing.insert(format!("{name} {flag}"));
            }
        };
        for path in sources.split_ascii_whitespace() {
            let source = std::fs::read_to_string(format!("src/{path}.rs"))?;
            let branch_table = path == "branch";
            if matches!(path, "add" | "tag/options") || branch_table {
                let tag = path == "tag/options";
                let start = if path == "add" { "const NAMES:" } else { "const FLAGS:" };
                let (_, parser) = source.split_once(start).ok_or("missing option table")?;
                let (table, parser) = parser.split_once("];").ok_or("incomplete option table")?;
                for flag in bare_flag.captures_iter(table) {
                    let key = &flag[1];
                    check(&format!("--{key}"));
                    let positive_only = match path {
                        "branch" => matches!(key, "all" | "remotes" | "with" | "without" | "delete-merged" | "forked"),
                        "tag/options" => matches!(key, "list" | "delete" | "verify" | "message" | "with" | "without"),
                        _ => matches!(key, "unified" | "inter-hunk-context"),
                    };
                    if !positive_only {
                        check(&format!("--no-{key}"));
                    }
                }
                if !branch_table {
                    let (_, flags) = parser.split_once("match flag {").ok_or("missing flag dispatch")?;
                    let letters = if tag { &short } else { &bare_flag };
                    for flag in letters.captures_iter(flags.split("_ => {").next().unwrap_or_default()) {
                        if flag[1].len() == 1 && !(tag && &flag[1] == "h") {
                            check(&format!("-{}", &flag[1]));
                        }
                    }
                }
            }
            // The tag parser uses the table above; its dashed strings are parser controls and generated argv.
            if path == "tag/options" {
                continue;
            }
            // Stop before internal argv construction, unrelated commands and test fixtures.
            let end = match path {
                "pull" => "if interactive {",
                "fetch" => "let maintenance =",
                "add/patch" => "pub(crate) fn check(self,",
                "sequence/rebase" => "mod apply;",
                "rev_list" => "pub(crate) fn bind_anchors",
                "stash/apply" => "crate::read_tree::run",
                _ => "#[cfg(test)]",
            };
            let mut diagnostic = false;
            for line in source.split(end).next().unwrap_or_default().lines() {
                if path == "diff_tree/options" && line.contains("let unknown =") {
                    diagnostic = true;
                }
                if diagnostic {
                    diagnostic = !line.contains("};");
                    continue;
                }
                for pair in literal.captures_iter(line) {
                    check(&pair[1]);
                }
                // Short option bundles and slice patterns such as [b'-', b'M', ..].
                let line = line.trim_start();
                if line.starts_with("[b'-',")
                    || line.starts_with("| [b'-',")
                    || (matches!(path, "branch" | "branch/change" | "commit/message" | "status")
                        && line.starts_with("b'")
                        && line.contains("=>"))
                    || (path == "tag" && (line.contains("flag @") || line.contains("[b'")))
                {
                    for pair in short.captures_iter(line.split("=>").next().unwrap_or_default()) {
                        check(&format!("-{}", &pair[1]));
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "unlisted parser options: {missing:?}");
    Ok(())
}
