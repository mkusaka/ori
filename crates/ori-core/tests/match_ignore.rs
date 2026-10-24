use std::collections::BTreeMap;

use ori_core::ignore::{IgnoreFileProvider, IgnoreOptions, check_ignore};

#[derive(Default)]
struct MemoryFiles(BTreeMap<Vec<u8>, Vec<u8>>);

impl MemoryFiles {
    fn put(&mut self, path: &[u8], contents: &[u8]) {
        self.0.insert(path.to_vec(), contents.to_vec());
    }
}

impl IgnoreFileProvider for MemoryFiles {
    fn read_ignore_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        self.0.get(path).cloned()
    }
}

#[test]
fn ignore_patterns_cover_anchoring_directories_whitespace_and_escapes() {
    let mut files = MemoryFiles::default();
    files.put(
        b".gitignore",
        b"# comment\n\n/root-only\nanchored/name\nfolder/\n*.tmp   \nkeep\\ \n\\#literal\n\\!literal\n\\*.txt\n**/deep/*.o\n",
    );
    let options = IgnoreOptions::default();

    for path in [
        b"root-only".as_slice(),
        b"anchored/name",
        b"folder",
        b"folder/a/b",
        b"x/file.tmp",
        b"keep ",
        b"#literal",
        b"!literal",
        b"*.txt",
        b"a/b/deep/x.o",
    ] {
        let got = check_ignore(&files, path, path == b"folder", &options)
            .unwrap_or_else(|| panic!("should ignore {path:?}"));
        assert!(got.ignored, "{path:?}");
        assert_eq!(got.source, b".gitignore");
    }
    for path in [
        b"nested/root-only".as_slice(),
        b"other/anchored/name",
        b"folderish/a",
        b"keep",
        b"a/deep/sub/x.o",
    ] {
        assert!(
            check_ignore(&files, path, false, &options).is_none(),
            "should not ignore {path:?}"
        );
    }
}

#[test]
fn ignore_sources_have_git_precedence_and_report_the_winning_rule() {
    let mut files = MemoryFiles::default();
    files.put(b"global-ignore", b"*.log\nshared\nglobal-overlap\n");
    files.put(
        b".git/info/exclude",
        b"!private.log\nshared\nglobal-overlap\n",
    );
    files.put(b".gitignore", b"*.log\nshared\n");
    files.put(b"a/.gitignore", b"!keep.log\n");
    let options = IgnoreOptions {
        git_dir: b".git".to_vec(),
        core_excludes_file: Some(b"global-ignore".to_vec()),
        command_line_patterns: vec![b"!cli.log".to_vec()],
    };

    let root_log = check_ignore(&files, b"other.log", false, &options).unwrap();
    assert!(root_log.ignored);
    assert_eq!(root_log.source, b".gitignore");
    assert_eq!(root_log.line, 1);
    assert_eq!(root_log.pattern, b"*.log");

    let private = check_ignore(&files, b"private.log", false, &options).unwrap();
    assert!(
        private.ignored,
        "the higher-priority worktree rule wins over info/exclude"
    );
    assert_eq!(private.source, b".gitignore");

    let nested = check_ignore(&files, b"a/keep.log", false, &options).unwrap();
    assert!(!nested.ignored);
    assert_eq!(nested.source, b"a/.gitignore");
    assert_eq!(nested.line, 1);
    assert_eq!(nested.pattern, b"!keep.log");

    let cli = check_ignore(&files, b"cli.log", false, &options).unwrap();
    assert!(!cli.ignored);
    assert_eq!(cli.source, b"<command line>");

    let shared = check_ignore(&files, b"shared", false, &options).unwrap();
    assert!(shared.ignored);
    assert_eq!(shared.source, b".gitignore");
    assert_eq!(shared.pattern, b"shared");

    let info_wins_over_global = check_ignore(&files, b"global-overlap", false, &options).unwrap();
    assert!(info_wins_over_global.ignored);
    assert_eq!(info_wins_over_global.source, b".git/info/exclude");
}

#[test]
fn ignored_parent_cannot_be_reincluded_by_a_nested_rule() {
    let mut files = MemoryFiles::default();
    files.put(b".gitignore", b"build/\n");
    files.put(b"build/.gitignore", b"!keep.o\n");
    let matched = check_ignore(&files, b"build/keep.o", false, &IgnoreOptions::default()).unwrap();
    assert!(matched.ignored);
    assert_eq!(matched.source, b".gitignore");
    assert_eq!(matched.pattern, b"build/");
}

#[test]
fn nested_rules_override_parent_rules_but_only_within_their_directory() {
    let mut files = MemoryFiles::default();
    files.put(b".gitignore", b"*.log\n");
    files.put(b"a/.gitignore", b"!keep.log\n");
    let options = IgnoreOptions::default();

    assert!(
        !check_ignore(&files, b"a/keep.log", false, &options)
            .unwrap()
            .ignored
    );
    assert!(
        check_ignore(&files, b"b/keep.log", false, &options)
            .unwrap()
            .ignored
    );
}

struct OracleRepo {
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    work: std::path::PathBuf,
    git: std::path::PathBuf,
}

impl OracleRepo {
    fn new() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ori-match-ignore-{}-{nonce}", std::process::id()));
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
        assert!(repo.run(&["init", "-q", "-b", "main"]).status.success());
        repo
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.run_stdin(args, &[])
    }

    fn run_stdin(&self, args: &[&str], input: &[u8]) -> std::process::Output {
        use std::io::Write;
        let mut child = std::process::Command::new(&self.git)
            .args(args)
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn write(&self, path: &str, data: &[u8]) {
        let full = self.work.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, data).unwrap();
    }
}

impl Drop for OracleRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl IgnoreFileProvider for OracleRepo {
    fn read_ignore_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
        std::fs::read(self.work.join(path)).ok()
    }
}

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

fn walk_files(root: &std::path::Path, base: &std::path::Path, out: &mut Vec<Vec<u8>>) {
    for entry in std::fs::read_dir(root.join(base)).unwrap() {
        let entry = entry.unwrap();
        let name = base.join(entry.file_name());
        if name == std::path::Path::new(".git") {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            walk_files(root, &name, out);
        } else {
            out.push(name.to_string_lossy().as_bytes().to_vec());
        }
    }
}

#[test]
fn ignore_resolution_matches_reference_check_ignore_and_ls_files() {
    let repo = OracleRepo::new();
    repo.write(".gitignore", b"*.log\nbuild/\n**/cache/*.tmp\n!keep.log\n");
    repo.write("src/.gitignore", b"!keep.log\n*.secret\n");
    repo.write(".git/info/exclude", b"private/\n");
    repo.write("global-ignore", b"*.global\n!unexcluded.global\n");
    repo.write("plain.txt", b"x");
    repo.write("error.log", b"x");
    repo.write("src/keep.log", b"x");
    repo.write("src/hidden.secret", b"x");
    repo.write("build/generated.o", b"x");
    repo.write("private/token", b"x");
    repo.write("global.global", b"x");
    repo.write("unexcluded.global", b"x");
    repo.write("nested/cache/temp.tmp", b"x");
    let global_path = repo.work.join("global-ignore");
    assert!(
        repo.run(&["config", "core.excludesFile", global_path.to_str().unwrap()])
            .status
            .success()
    );
    let options = IgnoreOptions {
        git_dir: b".git".to_vec(),
        core_excludes_file: Some(global_path.as_os_str().as_bytes().to_vec()),
        command_line_patterns: Vec::new(),
    };
    let files = [
        b"plain.txt".as_slice(),
        b"error.log",
        b"src/keep.log",
        b"src/hidden.secret",
        b"build/generated.o",
        b"private/token",
        b"global.global",
        b"unexcluded.global",
        b"nested/cache/temp.tmp",
    ];

    let args = ["check-ignore", "-z", "-v", "-n", "--no-index", "--stdin"];
    let mut input = Vec::new();
    for path in files {
        input.extend_from_slice(path);
        input.push(0);
    }
    let actual = repo.run_stdin(&args, &input);
    assert!(
        actual.status.success(),
        "{}",
        String::from_utf8_lossy(&actual.stderr)
    );
    let mut fields = actual.stdout.split(|&byte| byte == 0).collect::<Vec<_>>();
    if fields.last() == Some(&b"".as_slice()) {
        fields.pop();
    }
    assert_eq!(fields.len(), files.len() * 4);
    for (index, path) in files.iter().enumerate() {
        let got = &fields[index * 4..index * 4 + 4];
        let want = check_ignore(&repo, path, false, &options);
        match want {
            Some(matched) => {
                assert_eq!(got[0], matched.source, "source for {path:?}");
                assert_eq!(
                    got[1],
                    matched.line.to_string().as_bytes(),
                    "line for {path:?}"
                );
                assert_eq!(got[2], matched.pattern, "pattern for {path:?}");
                assert_eq!(got[3], *path, "path for {path:?}");
            }
            None => {
                assert_eq!(
                    got,
                    [b"".as_slice(), b"", b"", *path],
                    "nonmatch for {path:?}"
                );
            }
        }
    }

    let listed = repo.run(&["ls-files", "-o", "--exclude-standard", "-z"]);
    assert!(listed.status.success());
    let mut actual_paths = listed
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let mut candidates = Vec::new();
    walk_files(&repo.work, std::path::Path::new(""), &mut candidates);
    let mut expected_paths = candidates
        .into_iter()
        .filter(|path| {
            check_ignore(&repo, path, false, &options).is_none_or(|matched| !matched.ignored)
        })
        .collect::<Vec<_>>();
    actual_paths.sort();
    expected_paths.sort();
    assert_eq!(actual_paths, expected_paths);
}
