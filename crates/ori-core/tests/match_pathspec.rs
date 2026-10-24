use std::collections::BTreeMap;

use ori_core::attributes::{AttributeSet, AttributeValue};
use ori_core::pathspec::{GlobalPathspecFlags, MatchKind, Pathspec, PathspecMatch};

fn specs(values: &[&str]) -> Vec<Vec<u8>> {
    values
        .iter()
        .map(|value| value.as_bytes().to_vec())
        .collect()
}

fn parse(values: &[&str], prefix: &[u8], flags: GlobalPathspecFlags) -> Pathspec {
    Pathspec::parse(&specs(values), prefix, b"/repo", flags).unwrap()
}

fn matched(item_index: usize, kind: MatchKind) -> Option<PathspecMatch> {
    Some(PathspecMatch {
        item_index: Some(item_index),
        kind,
    })
}

#[test]
fn prefix_top_and_icase_magic_are_applied_to_repository_relative_paths() {
    let prefixed = parse(&["file"], b"sub", GlobalPathspecFlags::default());
    assert_eq!(
        prefixed.match_path(b"sub/file", None),
        matched(0, MatchKind::Exact)
    );
    assert_eq!(
        prefixed.match_path(b"sub/file/child", None),
        matched(0, MatchKind::LeadingDirectory)
    );
    assert_eq!(prefixed.match_path(b"file", None), None);

    let top = parse(&[":(top,icase)FOO"], b"sub", GlobalPathspecFlags::default());
    assert_eq!(
        top.match_path(b"foo/child", None),
        matched(0, MatchKind::LeadingDirectory)
    );
    assert_eq!(top.match_path(b"sub/foo", None), None);
}

#[test]
fn glob_magic_is_pathname_aware_while_default_globs_can_cross_slashes() {
    let glob = parse(&[":(glob)src/*.rs"], b"", GlobalPathspecFlags::default());
    assert_eq!(
        glob.match_path(b"src/lib.rs", None),
        matched(0, MatchKind::Wildcard)
    );
    assert_eq!(glob.match_path(b"src/nested/lib.rs", None), None);

    let default = parse(&["src/*.rs"], b"", GlobalPathspecFlags::default());
    assert_eq!(
        default.match_path(b"src/nested/lib.rs", None),
        matched(0, MatchKind::Wildcard)
    );
}

#[test]
fn literal_magic_and_global_pathspec_flags_control_wildcard_parsing() {
    let literal = parse(&[":(literal)file*"], b"sub", GlobalPathspecFlags::default());
    assert_eq!(
        literal.match_path(b"sub/file*/child", None),
        matched(0, MatchKind::LeadingDirectory)
    );
    assert_eq!(literal.match_path(b"sub/filex", None), None);

    let global_literal = parse(
        &["file*"],
        b"sub",
        GlobalPathspecFlags {
            literal: true,
            ..Default::default()
        },
    );
    assert_eq!(
        global_literal.match_path(b"sub/file*", None),
        matched(0, MatchKind::Exact)
    );
    assert_eq!(global_literal.match_path(b"sub/filex", None), None);

    let global_glob = parse(
        &["file?"],
        b"",
        GlobalPathspecFlags {
            glob: true,
            ..Default::default()
        },
    );
    assert_eq!(
        global_glob.match_path(b"file1", None),
        matched(0, MatchKind::Wildcard)
    );
    assert_eq!(global_glob.match_path(b"dir/file1", None), None);

    let global_noglob = parse(
        &["**/file"],
        b"",
        GlobalPathspecFlags {
            noglob: true,
            ..Default::default()
        },
    );
    assert_eq!(global_noglob.match_path(b"dir/file", None), None);
    assert_eq!(
        global_noglob.match_path(b"**/file", None),
        matched(0, MatchKind::Exact)
    );

    let explicit_glob = parse(
        &[":(glob)**/file"],
        b"",
        GlobalPathspecFlags {
            noglob: true,
            ..Default::default()
        },
    );
    assert_eq!(
        explicit_glob.match_path(b"dir/file", None),
        matched(0, MatchKind::Wildcard)
    );
}

#[test]
fn exclusions_short_forms_and_implicit_all_paths_are_supported() {
    let only_exclude = parse(&[":(exclude)sub"], b"", GlobalPathspecFlags::default());
    assert_eq!(
        only_exclude.match_path(b"file", None),
        Some(PathspecMatch {
            item_index: None,
            kind: MatchKind::Exact
        })
    );
    assert_eq!(only_exclude.match_path(b"sub/file", None), None);
    assert_eq!(
        only_exclude.match_path(b"sub2/file", None),
        Some(PathspecMatch {
            item_index: None,
            kind: MatchKind::Exact
        })
    );

    let combined = parse(&[".", ":!sub"], b"", GlobalPathspecFlags::default());
    assert_eq!(
        combined.match_path(b"file", None),
        matched(0, MatchKind::LeadingDirectory)
    );
    assert_eq!(combined.match_path(b"sub/file", None), None);

    let caret_exclude = parse(&[".", ":^sub"], b"", GlobalPathspecFlags::default());
    assert_eq!(caret_exclude.match_path(b"sub/file", None), None);

    let absolute_top = parse(&[":/file"], b"sub", GlobalPathspecFlags::default());
    assert_eq!(
        absolute_top.match_path(b"file", None),
        matched(0, MatchKind::Exact)
    );
    assert_eq!(absolute_top.match_path(b"sub/file", None), None);
}

#[test]
fn attribute_magic_checks_attribute_states() {
    let pathspec = parse(
        &[":(attr:binary -text format=raw !missing)src/*.bin"],
        b"",
        GlobalPathspecFlags::default(),
    );
    let mut attrs: AttributeSet = BTreeMap::new();
    attrs.insert(b"binary".to_vec(), AttributeValue::Set);
    attrs.insert(b"text".to_vec(), AttributeValue::Unset);
    attrs.insert(b"format".to_vec(), AttributeValue::Value(b"raw".to_vec()));
    attrs.insert(b"missing".to_vec(), AttributeValue::Unspecified);
    assert_eq!(
        pathspec.match_path(b"src/data.bin", Some(&attrs)),
        matched(0, MatchKind::Wildcard)
    );
    attrs.insert(b"format".to_vec(), AttributeValue::Value(b"other".to_vec()));
    assert_eq!(pathspec.match_path(b"src/data.bin", Some(&attrs)), None);
}

#[test]
fn pathspec_errors_follow_git_messages_and_outside_paths_are_rejected() {
    let bad_magic = Pathspec::parse(
        &specs(&[":(unknown)foo"]),
        b"",
        b"/repo",
        Default::default(),
    )
    .unwrap_err();
    assert_eq!(
        bad_magic.to_string(),
        "fatal: Invalid pathspec magic 'unknown' in ':(unknown)foo'"
    );

    let conflict = Pathspec::parse(
        &specs(&[":(glob,literal)foo"]),
        b"",
        b"/repo",
        Default::default(),
    )
    .unwrap_err();
    assert_eq!(
        conflict.to_string(),
        "fatal: :(glob,literal)foo: 'literal' and 'glob' are incompatible"
    );

    let empty_attr =
        Pathspec::parse(&specs(&[":(attr:)foo"]), b"", b"/repo", Default::default()).unwrap_err();
    assert_eq!(empty_attr.to_string(), "fatal: attr spec must not be empty");

    let empty = Pathspec::parse(&specs(&[""]), b"", b"/repo", Default::default()).unwrap_err();
    assert_eq!(
        empty.to_string(),
        "fatal: empty string is not a valid pathspec. please use . instead if you meant to match all paths"
    );

    for (pattern, path) in [
        ("a[]b", "a[]b"),
        ("ab[", "ab["),
        ("foo\\", "foo\\"),
        ("\\", "\\"),
    ] {
        let malformed = parse(&[pattern], b"", GlobalPathspecFlags::default());
        assert_eq!(
            malformed.match_path(path.as_bytes(), None),
            matched(0, MatchKind::Exact)
        );
    }

    let outside = Pathspec::parse(
        &specs(&["../../outside"]),
        b"sub",
        b"/repo",
        Default::default(),
    )
    .unwrap_err();
    assert_eq!(
        outside.to_string(),
        "fatal: ../../outside: '../../outside' is outside repository at '/repo'"
    );
}

struct PathspecOracleRepo {
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    work: std::path::PathBuf,
    git: std::path::PathBuf,
}

impl PathspecOracleRepo {
    fn new() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ori-match-pathspec-{}-{nonce}", std::process::id()));
        let home = root.join("home");
        let work = root.join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let git = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.build/git-install/bin/git");
        let repo = Self {
            root,
            home,
            work,
            git,
        };
        assert!(
            repo.run("", &["init", "-q", "-b", "main"], None)
                .status
                .success()
        );
        repo
    }

    fn run(&self, cwd: &str, args: &[&str], literal_paths: Option<&str>) -> std::process::Output {
        let mut command = std::process::Command::new(&self.git);
        command
            .args(args)
            .current_dir(self.work.join(cwd))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env("TZ", "UTC");
        if let Some(value) = literal_paths {
            command.env("GIT_LITERAL_PATHSPECS", value);
        }
        command.output().unwrap()
    }

    fn write(&self, path: &str) {
        let full = self.work.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, b"x").unwrap();
    }
}

impl Drop for PathspecOracleRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn compare_ls_files(
    repo: &PathspecOracleRepo,
    cwd: &str,
    prefix: &[u8],
    patterns: &[&str],
    flags: GlobalPathspecFlags,
    literal_env: Option<&str>,
) {
    let specs = specs(patterns);
    let pathspec = Pathspec::parse(&specs, prefix, b"/repo", flags).unwrap();
    let mut args = vec!["ls-files", "--full-name", "-z", "--"];
    args.extend_from_slice(patterns);
    let output = repo.run(cwd, &args, literal_env);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut actual = output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let all = [
        b"f*".as_slice(),
        b"file",
        b"foo\\",
        b"\\",
        b"a[]b",
        b"ab[",
        b"foo/bar",
        b"foo/child/a.rs",
        b"foo/sub/bar",
        b"src/lib.rs",
        b"src/nested/x.rs",
    ];
    let mut expected = all
        .into_iter()
        .filter(|path| pathspec.match_path(path, None).is_some())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    actual.sort();
    expected.sort();
    let all_output = repo.run(cwd, &["ls-files", "--full-name", "-z"], None);
    assert_eq!(
        actual, expected,
        "cwd={cwd:?}, pathspecs={patterns:?}, raw={:?}, all={:?}, stderr={:?}",
        output.stdout, all_output.stdout, output.stderr
    );
}

#[test]
fn pathspec_matching_matches_reference_ls_files() {
    let repo = PathspecOracleRepo::new();
    for path in [
        "f*",
        "file",
        "foo\\",
        "\\",
        "a[]b",
        "ab[",
        "foo/bar",
        "foo/child/a.rs",
        "foo/sub/bar",
        "src/lib.rs",
        "src/nested/x.rs",
    ] {
        repo.write(path);
    }
    assert!(repo.run("", &["add", "-A"], None).status.success());
    assert!(
        !repo.run("", &["ls-files"], None).stdout.is_empty(),
        "files were not added to the index"
    );

    compare_ls_files(&repo, "", b"", &["foo"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &["f*"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &[":(glob)foo/*"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &[":(glob)foo**"], Default::default(), None);
    compare_ls_files(
        &repo,
        "",
        b"",
        &[":(icase)FOO/bar"],
        Default::default(),
        None,
    );
    compare_ls_files(&repo, "", b"", &[":(literal)f*"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &["foo\\"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &["\\"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &["a[]b"], Default::default(), None);
    compare_ls_files(&repo, "", b"", &["ab["], Default::default(), None);
    compare_ls_files(
        &repo,
        "",
        b"",
        &[".", ":(exclude)foo/child"],
        Default::default(),
        None,
    );
    compare_ls_files(&repo, "", b"", &[":!foo/sub"], Default::default(), None);
    compare_ls_files(
        &repo,
        "",
        b"",
        &["f*"],
        GlobalPathspecFlags {
            literal: true,
            ..Default::default()
        },
        Some("1"),
    );
    compare_ls_files(&repo, "foo", b"foo", &["bar"], Default::default(), None);
    compare_ls_files(&repo, "foo", b"foo", &["../file"], Default::default(), None);
}

#[test]
fn t3070_pathspec_cases_preserve_literal_fallbacks_and_globstar() {
    let modes = [
        GlobalPathspecFlags {
            glob: true,
            ..Default::default()
        },
        GlobalPathspecFlags {
            glob: true,
            icase: true,
            ..Default::default()
        },
        GlobalPathspecFlags::default(),
        GlobalPathspecFlags {
            icase: true,
            ..Default::default()
        },
    ];
    for (pattern, path) in [
        ("foo\\", "foo\\"),
        ("\\", "\\"),
        ("a[]b", "a[]b"),
        ("ab[", "ab["),
        ("foo**", "foo/bba/arr"),
    ] {
        for flags in modes {
            let pathspec =
                Pathspec::parse(&[pattern.as_bytes().to_vec()], b"", b"/repo", flags).unwrap();
            assert!(
                pathspec.match_path(path.as_bytes(), None).is_some(),
                "{pattern:?} vs {path:?}"
            );
        }
    }

    for flags in modes {
        let error = Pathspec::parse(&[Vec::new()], b"", b"/repo", flags).unwrap_err();
        assert_eq!(
            error.to_string(),
            "fatal: empty string is not a valid pathspec. please use . instead if you meant to match all paths"
        );
    }
}
