#![forbid(unsafe_code)]
//! Re-exec this test binary as the driver so environment and signals stay local to each command.
#[path = "line/interruption.rs"]
mod interruption;
#[path = "line/removal.rs"]
mod removal;
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn main() -> Test {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--driver")) {
        let args = env::args_os().skip(2).collect::<Vec<_>>();
        std::process::exit(i32::from(fori_commands::run(&args).code()));
    }
    for hash in ["sha1", "sha256"] {
        Fixture::new(hash)?.preflight_and_gitlink(hash)?;
        Fixture::new(hash)?.resolved_filter_peer()?;
        Fixture::new(hash)?.embedded(hash)?;
        Fixture::new(hash)?.renames_and_vars()?;
        Fixture::new(hash)?.commit_options()?;
        Fixture::new(hash)?.amend_hooks()?;
        Fixture::new(hash)?.amend_notes()?;
        Fixture::new(hash)?.linked_paths(hash)?;
        Fixture::new(hash)?.remove_after_refresh()?;
        Fixture::new(hash)?.remove_after_ignored_edit()?;
        Fixture::new(hash)?.blocked_worktree_removal()?;
        Fixture::new(hash)?.worktree_expiry()?;
        Fixture::new(hash)?.worktree_cutoff_range()?;
        Fixture::new(hash)?.worktree_add_preflight()?;
        Fixture::new(hash)?.worktree_move_preflight()?;
        Fixture::new(hash)?.worktree_search_parent()?;
        Fixture::new(hash)?.worktree_blocked_destination()?;
        Fixture::new(hash)?.worktree_cross_device()?;
        Fixture::new(hash)?.repair_conflicts()?;
        Fixture::new(hash)?.absorb_nested(hash)?;
        Fixture::new(hash)?.add_shallow()?;
        Fixture::new(hash)?.recursive_depth(hash)?;
        Fixture::new(hash)?.retry_failed_module_checkout()?;
        Fixture::new(hash)?.missing_module_reference()?;
        Fixture::new(hash)?.locked_nested_sibling(hash)?;
        Fixture::new(hash)?.changed_module_inputs(hash)?;
        Fixture::new(hash)?.module_template()?;
        Fixture::new(hash)?.remove_busy_checkout()?;
        Fixture::new(hash)?.manual_resolution()?;
        Fixture::new(hash)?.replaced_ancestors()?;
        Fixture::new(hash)?.dispatch_and_status()?;
        Fixture::new(hash)?.standalone_queries()?;
        Fixture::new(hash)?.partial_commit(false)?;
        Fixture::new(hash)?.partial_commit(true)?;
        Fixture::new(hash)?.worktree_edits()?;
        Fixture::new(hash)?.nested_clean()?;
        Fixture::new(hash)?.prune_rechecks_late_candidate_changes()?;
        Fixture::new(hash)?.prune_blob_mode_tree()?;
        Fixture::new(hash)?.prune_validates_links_but_not_reachable_blob_bodies()?;
        Fixture::new(hash)?.prune_packed_checks_only_the_replacement()?;
        Fixture::new(hash)?.bitmap_bundle()?;
        Fixture::new(hash)?.remove_gitlink()?;
        Fixture::new(hash)?.index_info()?;
        Fixture::new(hash)?.commit_editor()?;
        Fixture::new(hash)?.fixup_reword()?;
        Fixture::new(hash)?.dry_run_tree()?;
        Fixture::new(hash)?.commit_noncharacters()?;
        Fixture::new(hash)?.refusal_diagnostics()?;
        Fixture::new(hash)?.select_patch()?;
        let refs = if hash == "sha1" { "files" } else { "reftable" };
        Fixture::new_format(hash, refs)?.reset_does_not_store_displaced_bytes()?;
        for autostash in [false, true] {
            for missing in [false, true] {
                Fixture::new_format(hash, refs)?.stash_cleanup_gate(autostash, missing)?;
            }
        }
        Fixture::new(hash)?.menu()?;
        Fixture::new(hash)?.racy_cache_tree()?;
        Fixture::new(hash)?.sparse_overlay()?;
        Fixture::new(hash)?.sparse_trees()?;
        Fixture::new(hash)?.sparse_file_overlay()?;
        println!("{hash}: aliases, pathspec file, chmod and ignored status passed");
        println!("{hash}: pre-lock conversion refusal, relative revision and external gitlink passed");
        let repo = Fixture::new(hash)?;
        repo.read_commands()?;
        println!("{hash}: rev-parse, status, cached diff match upstream");
        repo.add_cases()?;
        println!("{hash}: foreign lock, filter visibility, concurrent refresh and racy index passed");
        repo.hooks()?;
        println!("{hash}: staged and -a pre-commit replacement and prepared veto passed");
        repo.changed_file()?;
        repo.kill()?;
        println!("{hash}: file replacement and SIGKILL recovery passed");
        if hash == "sha1" {
            repo.packed_abbreviation()?;
            println!("{hash}: packed object count controls staged abbreviation");
        }
    }
    Ok(())
}

struct Fixture {
    dir: PathBuf,
    git: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    fn new(hash: &str) -> Test<Self> {
        Self::new_format(hash, "files")
    }

    fn new_format(hash: &str, refs: &str) -> Test<Self> {
        let git = env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let git = git.canonicalize().map_err(|_| "set FORI_GIT to a built upstream git")?;
        let dir = env::temp_dir().join(format!("fori-line-{hash}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let repo = Self { dir, git };
        repo.setup(&["init", "-q", "-b", "main", &format!("--object-format={hash}"), &format!("--ref-format={refs}")])?;
        repo.setup(&["config", "maintenance.auto", "false"])?;
        repo.write("a", b"one\n")?;
        repo.setup(&["add", "a"])?;
        repo.setup(&["commit", "-qm", "first"])?;
        Ok(repo)
    }

    fn command(&self, driver: bool) -> Test<Command> {
        let mut cmd = if driver {
            let mut cmd = Command::new(env::current_exe()?);
            cmd.arg("--driver");
            cmd
        } else {
            Command::new(&self.git)
        };
        cmd.current_dir(&self.dir)
            .env_clear()
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("FORI_GIT", &self.git);
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "Test")
                .env(format!("GIT_{role}_EMAIL"), "test@example.org")
                .env(format!("GIT_{role}_DATE"), "1700000000 +0000");
        }
        Ok(cmd)
    }

    fn setup(&self, args: &[&str]) -> Test<Output> {
        let out = self.command(false)?.args(args).output()?;
        assert!(out.status.success(), "{args:?}: {out:?}");
        Ok(out)
    }

    fn compare(&self, args: &[&str]) -> Test {
        let expected = self.command(false)?.args(args).output()?;
        let actual = self.command(true)?.args(args).output()?;
        assert_eq!(actual.status, expected.status, "{args:?} {actual:?}");
        assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        Ok(())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Test {
        fs::write(self.dir.join(name), bytes)?;
        Ok(())
    }

    fn driver(&self, args: &[&str]) -> Test<Output> {
        let out = self.command(true)?.args(args).output()?;
        assert!(out.status.success(), "{args:?}: {out:?}");
        Ok(out)
    }

    fn reset_does_not_store_displaced_bytes(&self) -> Test {
        let original = b"not in the index or the object store yet\n";
        self.write("a", original)?;
        let id = self.setup(&["hash-object", "a"])?;
        let id = std::str::from_utf8(&id.stdout)?.trim();
        assert!(!self.command(false)?.args(["cat-file", "-e", id]).output()?.status.success());
        self.driver(&["reset", "--hard"])?;
        assert_eq!(fs::read(self.dir.join("a"))?, b"one\n");
        assert!(!self.command(false)?.args(["cat-file", "-e", id]).output()?.status.success());
        Ok(())
    }

    fn stash_cleanup_gate(&self, autostash: bool, missing: bool) -> Test {
        use std::os::unix::fs::PermissionsExt;
        let marker = if autostash {
            self.setup(&["checkout", "-qb", "target"])?;
            self.write("a", b"from target\n")?;
            self.setup(&["commit", "-qam", "target"])?;
            self.setup(&["checkout", "-q", "main"])?;
            "MERGE_AUTOSTASH"
        } else {
            "refs/stash"
        };
        self.write("a", b"to save\n")?;
        let body = if missing {
            "prefix=$(printf '%s' \"$new\" | cut -c1-2); rm -- \".git/objects/$prefix/${new#??}\""
        } else {
            "printf 'peer edit\\n' > a"
        };
        let hook = format!(
            "#!/bin/sh\n[ \"$1\" = committed ] || exit 0\nwhile read -r old new ref; do\n  [ \"$ref\" = {marker} ] || continue\n  {body}\ndone\n"
        );
        let name = ".git/hooks/reference-transaction";
        self.write(name, hook.as_bytes())?;
        fs::set_permissions(self.dir.join(name), fs::Permissions::from_mode(0o755))?;
        let mut command = self.command(true)?;
        if autostash {
            command.args(["merge", "--autostash", "target"]);
        } else {
            command.args(["stash", "push"]);
        }
        let result = command.output()?;
        assert!(!result.status.success(), "{result:?}");
        let expected = if missing { b"to save\n".as_slice() } else { b"peer edit\n".as_slice() };
        assert_eq!(fs::read(self.dir.join("a"))?, expected);
        let saved = self.setup(&["rev-parse", marker])?;
        let id = std::str::from_utf8(&saved.stdout)?.trim();
        let stored = self.command(false)?.args(["cat-file", "-e", id]).output()?;
        assert_eq!(stored.status.success(), !missing, "{stored:?}");
        Ok(())
    }

    /// A bundle whose objects partly come from a reachability bitmap states
    /// the prerequisite upstream states and holds a complete history.
    fn bitmap_bundle(&self) -> Test {
        self.write("b", b"two\n")?;
        self.setup(&["add", "b"])?;
        self.setup(&["commit", "-qm", "second"])?;
        self.setup(&["repack", "-adbq"])?;
        self.write("c", b"three\n")?;
        self.setup(&["add", "c"])?;
        self.setup(&["commit", "-qm", "third"])?;
        let header = |name: &str| -> Test<Vec<u8>> {
            let bytes = fs::read(self.dir.join(name))?;
            let end = bytes.windows(2).position(|pair| pair == b"\n\n").ok_or("bundle header")?;
            Ok(bytes[..end].to_vec())
        };
        self.setup(&["bundle", "create", "-q", "upstream", "main~2..main"])?;
        self.driver(&["bundle", "create", "-q", "range", "main~2..main"])?;
        assert_eq!(header("range")?, header("upstream")?);
        self.setup(&["bundle", "verify", "-q", "range"])?;
        self.driver(&["bundle", "create", "-q", "all", "main"])?;
        self.setup(&["clone", "-q", "--bare", "all", "copy"])?;
        self.setup(&["-C", "copy", "fsck", "--full"])?;
        Ok(())
    }

    fn standalone_queries(&self) -> Test {
        use std::os::unix::fs::PermissionsExt;
        // Only protected config is visible until the user explicitly trusts
        // the repository. A config query must not read its local values.
        self.setup(&["config", "daily.untrusted", "local"])?;
        let global = self.dir.join(".git/test-global");
        let dubious = |args: &[&str]| -> Test<Output> {
            Ok(self
                .command(true)?
                .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .args(args)
                .output()?)
        };
        let hidden = dubious(&["config", "--get", "daily.untrusted"])?;
        assert_eq!(hidden.status.code(), Some(1), "{hidden:?}");
        assert!(hidden.stdout.is_empty());
        assert_eq!(dubious(&["status", "--porcelain"])?.status.code(), Some(128));
        let path = self.dir.canonicalize()?;
        let allow = dubious(&["config", "--global", "--add", "safe.directory", path.to_str().ok_or("fixture path")?])?;
        assert!(allow.status.success(), "{allow:?}");
        assert_eq!(dubious(&["config", "--get", "daily.untrusted"])?.stdout, b"local\n");
        assert!(dubious(&["status", "--porcelain"])?.status.success());
        let dir = self.dir.join("outside");
        fs::create_dir(&dir)?;
        self.write("outside/link", b"gitdir: ../.git\n")?;
        for name in ["add", "commit", "status", "update-index"] {
            let usage = self
                .command(true)?
                .current_dir(&dir)
                .env("GIT_CEILING_DIRECTORIES", &self.dir)
                .args([name, "--help-all"])
                .output()?;
            assert!(
                usage.status.success() && usage.stdout.starts_with(format!("usage: git {name} ").as_bytes()),
                "{usage:?}"
            );
        }
        for name in ["update-ref", "symbolic-ref", "pack-refs", "tag"] {
            for flag in ["-h", "--help-all"] {
                let help = |driver| -> Test<Output> {
                    Ok(self
                        .command(driver)?
                        .current_dir(&dir)
                        .env("GIT_CEILING_DIRECTORIES", &self.dir)
                        .args([name, flag])
                        .output()?)
                };
                let expected = help(false)?;
                let actual = help(true)?;
                assert!(expected.status.success() && actual.status.success(), "{name} {flag}");
                assert_eq!(actual.stdout, expected.stdout, "{name} {flag}");
                assert_eq!(actual.stderr, expected.stderr, "{name} {flag}");
            }
        }
        let parse = |driver| -> Test<Output> {
            use std::io::Write;
            let mut cmd = self
                .command(driver)?
                .current_dir(&dir)
                .env("GIT_CEILING_DIRECTORIES", &self.dir)
                .args(["rev-parse", "--parseopt", "--stuck-long", "--", "--foo", "a'b", "-dvalue", "--no-foo"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()?;
            cmd.stdin
                .take()
                .ok_or("missing option input")?
                .write_all(b"demo [options]\n--\nfoo    flag\nd,data?    optional\n")?;
            Ok(cmd.wait_with_output()?)
        };
        let expected = parse(false)?;
        let actual = parse(true)?;
        assert!(expected.status.success() && actual.status.success(), "{expected:?} {actual:?}");
        assert_eq!(expected.stdout, actual.stdout);
        for args in [
            &["rev-parse", "--local-env-vars"][..],
            &["rev-parse", "--sq-quote", "foo!", "a'b", ""],
            &["rev-parse", "--resolve-git-dir", "../.git/", "--resolve-git-dir", "link"],
        ] {
            let run = |driver| -> Test<Output> {
                Ok(self
                    .command(driver)?
                    .current_dir(&dir)
                    .env("GIT_CEILING_DIRECTORIES", &self.dir)
                    .args(args)
                    .output()?)
            };
            let expected = run(false)?;
            let actual = run(true)?;
            assert!(expected.status.success() && actual.status.success(), "{expected:?}, {actual:?}");
            assert_eq!(actual.stdout, expected.stdout, "{args:?}");
        }
        for name in
            ["difftool--helper", "mergetool--lib", "web--browse", "sh-i18n--envsubst", "gui--askyesno", "gui--askpass"]
        {
            let helper = dir.join(format!("git-{name}"));
            fs::write(&helper, b"#!/bin/sh\necho ran > invoked\n")?;
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))?;
            let out = self.command(true)?.env("GIT_EXEC_PATH", &dir).arg(name).output()?;
            let expected = match name {
                "difftool--helper" | "sh-i18n--envsubst" => 0,
                "web--browse" => 1,
                _ => 128,
            };
            assert_eq!(out.status.code(), Some(expected), "{name}: {out:?}");
            assert!(!self.dir.join("invoked").exists());
        }
        Ok(())
    }

    fn menu(&self) -> Test {
        use std::io::Write;
        let choose = |args: &[&str], input: &[u8]| -> Test<Output> {
            let mut child = self
                .command(true)?
                .env("GIT_EDITOR", ":")
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()?;
            child.stdin.take().ok_or("missing menu stdin")?.write_all(input)?;
            Ok(child.wait_with_output()?)
        };
        self.write("a", b"changed\n")?;
        let abort = choose(&["commit", "--interactive"], b"u\n*\n\nq\n")?;
        assert!(!abort.status.success());
        assert_eq!(self.setup(&["show", ":a"])?.stdout, b"one\n");
        let commit = choose(&["commit", "-qm", "menu", "--interactive", "a"], b"2\n1\n\n7\n")?;
        assert!(commit.status.success(), "{commit:?}");
        assert_eq!(self.setup(&["show", "HEAD:a"])?.stdout, b"changed\n");
        for path in ["b", "c", "d"] {
            self.write(path, b"new\n")?;
        }
        let add = choose(&["add", "-i", "--", "[b-d]"], b"a\n2-\n")?;
        assert!(add.status.success(), "{add:?}");
        assert_eq!(self.setup(&["ls-files"])?.stdout, b"a\nc\nd\n");
        let revert = choose(&["add", "-i"], b"r\nc\n")?;
        assert!(revert.status.success(), "{revert:?}");
        assert_eq!(self.setup(&["ls-files"])?.stdout, b"a\nd\n");
        self.compare(&["status", "--porcelain", "--", "[b-c]"])?;

        // A later selection must not roll back the first action or take a peer lock.
        self.write("a", b"first action\n")?;
        self.install("post-index-change", "echo peer >.git/index.lock")?;
        let stopped = choose(&["add", "-i"], b"u\n*\na\n*\nq\n")?;
        assert_eq!(stopped.status.code(), Some(128), "{stopped:?}");
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"peer\n");
        assert_eq!(self.setup(&["show", ":a"])?.stdout, b"first action\n");
        assert_eq!(self.setup(&["ls-files"])?.stdout, b"a\nd\n");
        Ok(())
    }

    fn select_patch(&self) -> Test {
        use std::io::Write;
        let original = b"first\n2\n3\n4\n5\n6\n7\n8\n9\nlast\n";
        let modified = b"new\n2\n3\n4\n5\n6\n7\n8\n9\nend\n";
        self.write("a", original)?;
        self.setup(&["add", "a"])?;
        let index = fs::read(self.dir.join(".git/index"))?;
        for (setting, reply, status) in [("core.commentChar=+", b"e\n", 128), ("apply.whitespace=error", b"y\n", 0)] {
            self.write("a", b"changed  \n")?;
            let mut child = self
                .command(true)?
                .env("GIT_EDITOR", "f() { echo invoked >editor-ran; }; f")
                .args(["-c", setting, "add", "-p", "a"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            child.stdin.take().ok_or("missing patch stdin")?.write_all(reply)?;
            let result = child.wait_with_output()?;
            assert_eq!(result.status.code(), Some(status), "{setting}: {result:?}");
            if status == 0 {
                assert!(result.stderr.ends_with(b"error: 1 line adds whitespace errors.\nerror: 'git apply' failed\n"));
            }
            assert!(!self.dir.join("editor-ran").exists());
            assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
            assert_eq!(fs::read(self.dir.join("a"))?, b"changed  \n");
        }
        self.write("a", modified)?;
        let mut child = self
            .command(true)?
            .args(["add", "-p", "a"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("missing patch stdin")?.write_all(b"y\nn\n")?;
        let out = child.wait_with_output()?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(self.setup(&["show", ":a"])?.stdout, b"new\n2\n3\n4\n5\n6\n7\n8\n9\nlast\n");
        assert_eq!(fs::read(self.dir.join("a"))?, modified);
        let edited = self.command(true)?.env("GIT_EDITOR", ":").args(["add", "-e", "a"]).output()?;
        assert!(edited.status.success(), "{edited:?}");
        assert_eq!(self.setup(&["show", ":a"])?.stdout, modified);
        // Standalone -e behaves like apply --cached (zero stat), unlike
        // the refresh after accepting an entire file through -p.
        let unstatted = self.command(false)?.args(["diff-files", "--exit-code"]).output()?;
        assert_eq!(unstatted.status.code(), Some(1), "{unstatted:?}");
        self.write("empty", b"")?;
        self.setup(&["add", "empty"])?;
        fs::remove_file(self.dir.join("empty"))?;
        for accept in [false, true] {
            let mut child = self
                .command(true)?
                .args(["add", "-p", "empty"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()?;
            let mut input = child.stdin.take().ok_or("missing patch stdin")?;
            if accept {
                input.write_all(b"y\n")?;
            }
            drop(input);
            let out = child.wait_with_output()?;
            assert!(out.status.success(), "{out:?}");
            assert_eq!(self.setup(&["ls-files", "empty"])?.stdout.is_empty(), accept);
        }
        Ok(())
    }

    fn refusal_diagnostics(&self) -> Test {
        let head = self.setup(&["rev-parse", "HEAD"])?.stdout;
        let index = fs::read(self.dir.join(".git/index"))?;
        self.write("empty", b"")?;
        for args in [&["--shallow-file"][..], &["--trace"], &["rm"], &["rm", "--pathspec-from-file=empty"]] {
            let expected = self.command(false)?.args(args).output()?;
            assert!(!expected.status.success());
            assert_eq!(self.command(true)?.args(args).output()?, expected, "{args:?}");
        }
        for role in ["AUTHOR", "COMMITTER"] {
            let email = format!("GIT_{role}_EMAIL");
            let ident = format!("GIT_{role}_IDENT");
            let missing = |driver| -> Test<Output> {
                Ok(self
                    .command(driver)?
                    .env_remove(&email)
                    .args(["-c", "user.useConfigOnly=true", "var", &ident])
                    .output()?)
            };
            let expected = missing(false)?;
            assert_eq!(expected.status.code(), Some(128));
            assert_eq!(missing(true)?, expected, "{role} missing email");
            let key = format!("GIT_{role}_NAME");
            for name in [None, Some(""), Some(" ,;<>")] {
                let run = |driver| -> Test<Output> {
                    let mut cmd = self.command(driver)?;
                    cmd.env_remove(&key);
                    if let Some(name) = name {
                        cmd.env(&key, name);
                    }
                    Ok(cmd.args(["-c", "user.name=", "commit", "--allow-empty", "-m", "invalid"]).output()?)
                };
                let expected = run(false)?;
                assert_eq!(expected.status.code(), Some(128));
                assert_eq!(run(true)?, expected, "{role} {name:?}");
            }
            let list = self.command(true)?.env_remove(key).args(["-c", "user.name=", "var", "-l"]).output()?;
            assert!(list.status.success() && list.stderr.is_empty());
        }
        assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, head);
        assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
        assert!(!self.dir.join(".git/index.lock").exists());
        Ok(())
    }

    fn commit_noncharacters(&self) -> Test {
        self.write("message", "café\n\n\u{10fffe}\u{fdd0}\u{fdef}\u{1ffff}\n".as_bytes())?;
        let args = ["commit", "-q", "--allow-empty", "-F", "message"];
        let expected = self.setup(&args)?;
        let id = self.setup(&["rev-parse", "HEAD"])?.stdout;
        self.setup(&["reset", "--soft", "HEAD^"])?;
        let actual = self.driver(&args)?;
        assert_eq!(actual.stderr, expected.stderr);
        assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, id);
        Ok(())
    }

    fn commit_editor(&self) -> Test {
        self.write("draft", b"a draft\n# private\n")?;
        self.write("edit.sh", b"test -f \"$GIT_INDEX_FILE\" || exit 1\necho written >>\"$1\"\n")?;
        let unchanged =
            self.command(true)?.env("GIT_EDITOR", ":").args(["commit", "--allow-empty", "-t", "draft"]).output()?;
        assert_eq!(unchanged.status.code(), Some(1), "{unchanged:?}");
        assert_eq!(self.setup(&["log", "-1", "--format=%s"])?.stdout, b"first\n");
        for (args, expect) in
            [(["-t", "draft"], "a draft\n\nwritten\n\n"), (["-c", "HEAD"], "a draft\n\nwritten\n\nwritten\n\n")]
        {
            let edited = self
                .command(true)?
                .env("GIT_EDITOR", "sh edit.sh")
                .args(["commit", "--allow-empty"])
                .args(args)
                .output()?;
            assert!(edited.status.success(), "{edited:?}");
            assert_eq!(self.setup(&["log", "-1", "--format=%B"])?.stdout, expect.as_bytes());
        }
        self.write("a", b"staged\n")?;
        self.setup(&["add", "a"])?;
        self.write("a", b"unstaged\n")?;
        self.write("capture.sh", b"cp \"$1\" verbose.txt\n")?;
        let edited = self
            .command(true)?
            .env("GIT_EDITOR", "sh capture.sh")
            .args(["commit", "-vv", "-e", "-m", "keep\n\ndiff --git my own text"])
            .output()?;
        assert!(edited.status.success(), "{edited:?}");
        let draft = fs::read_to_string(self.dir.join("verbose.txt"))?;
        assert!(draft.contains("+staged\n") && draft.contains("+unstaged\n"), "{draft}");
        assert_eq!(self.setup(&["log", "-1", "--format=%B"])?.stdout, b"keep\n\ndiff --git my own text\n\n");
        self.driver(&[
            "-c",
            "trailer.ifexists=replace",
            "commit",
            "--allow-empty",
            "--cleanup=strip",
            "-m",
            "subject\n# ignored\n\nKey: old",
            "--trailer",
            "Key=new",
        ])?;
        assert_eq!(self.setup(&["log", "-1", "--format=%B"])?.stdout, b"subject\n\nKey: new\n\n");
        Ok(())
    }

    fn dry_run_tree(&self) -> Test {
        self.setup(&["update-ref", "-d", "refs/heads/main"])?;
        self.write("a", b"x\n")?;
        self.setup(&["add", "a"])?;
        let index = self.dir.join(".git/index");
        let before = fs::read(&index)?;
        let args = ["commit", "-m", "one", "--dry-run"];
        let expected = self.setup(&args)?;
        let after = fs::read(&index)?;
        let id = String::from_utf8(self.setup(&["write-tree"])?.stdout)?;
        let (dir, file) = id.trim().split_at(2);
        let tree = self.dir.join(".git/objects").join(dir).join(file);
        fs::remove_file(&tree)?;
        fs::write(&index, &before)?;
        // A dry run takes a mandatory lock before publishing any trees.
        self.write(".git/index.lock", b"foreign")?;
        let busy = self.command(true)?.args(args).output()?;
        assert_eq!(busy.status.code(), Some(128));
        assert!(!tree.exists());
        assert_eq!(fs::read(&index)?, before);
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"foreign");
        fs::remove_file(self.dir.join(".git/index.lock"))?;
        let actual = self.driver(&args)?;
        assert_eq!(actual.stdout, expected.stdout);
        assert!(tree.is_file());
        assert_eq!(fs::read(&index)?, after);
        assert!(!self.dir.join(".git/index.lock").exists());
        assert!(!self.command(false)?.args(["rev-parse", "--verify", "HEAD"]).output()?.status.success());
        self.driver(&["commit", "-s", "-m", "one"])?;
        self.compare(&["commit", "--amend", "--no-edit"])?;
        Ok(())
    }

    fn fixup_reword(&self) -> Test {
        self.write("a", b"staged\n")?;
        self.setup(&["add", "a"])?;
        for option in ["--fixup=reword:HEAD", "--fixup=amend:HEAD"] {
            let mut expected = Vec::new();
            for driver in [false, true] {
                let result = self
                    .command(driver)?
                    .env("GIT_EDITOR", "echo edited >>")
                    .args(["commit", "-q", option])
                    .output()?;
                assert!(result.status.success(), "{result:?}");
                let oid = self.setup(&["rev-parse", "HEAD"])?.stdout;
                if driver {
                    assert_eq!(oid, expected);
                } else {
                    expected = oid;
                    self.setup(&["reset", "--soft", "HEAD^"])?;
                }
            }
            if option.starts_with("--fixup=reword:") {
                assert_eq!(self.setup(&["show", "HEAD:a"])?.stdout, b"one\n");
                assert_eq!(self.setup(&["show", ":a"])?.stdout, b"staged\n");
            }
        }
        Ok(())
    }

    fn index_info(&self) -> Test {
        use std::io::Write;
        let id = String::from_utf8(self.setup(&["rev-parse", "HEAD:a"])?.stdout)?;
        let id = id.trim();
        self.driver(&["update-index", "--add", "--chmod=+x", "a"])?;
        assert!(self.setup(&["ls-files", "--stage", "a"])?.stdout.starts_with(b"100755 "));
        self.driver(&["update-index", "--chmod", "-x", "a"])?;
        assert!(self.setup(&["ls-files", "--stage", "a"])?.stdout.starts_with(b"100644 "));
        self.driver(&["update-index", "--add", "--cacheinfo", &format!("100755,{id},b")])?;
        self.driver(&["update-index", "--skip-worktree", "b"])?;
        assert_eq!(self.setup(&["ls-files", "-t", "b"])?.stdout, b"S b\n");
        self.driver(&["update-index", "--index-version=4"])?;
        assert_eq!(self.setup(&["update-index", "--show-index-version"])?.stdout, b"4\n");
        self.driver(&["update-index", "--index-version", "2"])?;
        // The skip-worktree bit requires an extended entry even with v2 requested.
        assert_eq!(self.driver(&["update-index", "--show-index-version"])?.stdout, b"3\n");
        let mut child =
            self.command(true)?.args(["update-index", "--index-info"]).stdin(std::process::Stdio::piped()).spawn()?;
        let mut pipe = child.stdin.take().ok_or("missing index-info stdin")?;
        writeln!(pipe, "0 {id}\ta\n100644 {id} 1\ta\n100755 {id} 2\ta\n100644 {id} 3\ta")?;
        drop(pipe);
        assert!(child.wait()?.success());
        let expected = format!("100644 {id} 1\ta\n100755 {id} 2\ta\n100644 {id} 3\ta\n");
        assert_eq!(self.setup(&["ls-files", "--unmerged"])?.stdout, expected.as_bytes());
        self.setup(&["add", "a"])?;
        assert_eq!(self.setup(&["ls-files", "--resolve-undo"])?.stdout, expected.as_bytes());
        self.driver(&["update-index", "--unresolve", "a", "absent"])?;
        assert!(self.setup(&["ls-files", "--resolve-undo"])?.stdout.is_empty());
        assert_eq!(self.setup(&["ls-files", "--unmerged"])?.stdout, expected.as_bytes());
        self.driver(&["update-index", "--force-remove", "a"])?;
        assert!(self.dir.join("a").exists());
        assert!(self.setup(&["ls-files", "--unmerged"])?.stdout.is_empty());
        Ok(())
    }

    fn partial_commit(&self, root: bool) -> Test {
        if root {
            self.setup(&["update-ref", "-d", "refs/heads/main"])?;
        }
        self.write("other", b"staged\n")?;
        self.setup(&["add", "other"])?;
        self.write("a", b"second\n")?;
        self.compare(&["commit", "--dry-run"])?;
        self.compare(&["commit", "--porcelain"])?;
        self.install(
            "post-index-change",
            r#"test -f .git/index.lock
private=no
for f in .git/next-index-*.lock; do if test -f "$f"; then private=yes; fi; done
echo "$* $private" >>.git/seen"#,
        )?;
        self.install(
            "post-commit",
            r#"test ! -f .git/index.lock
for f in .git/next-index-*.lock; do test ! -f "$f"; done
echo post >>.git/seen"#,
        )?;
        let missing = self.command(true)?.args(["commit", "--only", "-qm", "missing", "--", "never"]).output()?;
        assert_eq!(missing.status.code(), Some(1));
        assert_eq!(missing.stderr, b"error: pathspec 'never' did not match any file(s) known to git\n");
        assert!(!self.dir.join(".git/seen").exists());
        self.driver(&["commit", "--only", "-qm", "only a", "--", "a"])?;
        let expected = if root { b"0 0 no\n0 0 yes\npost\n" } else { b"0 0 no\n1 0 yes\npost\n" };
        assert_eq!(fs::read(self.dir.join(".git/seen"))?, expected);
        fs::remove_file(self.dir.join(".git/hooks/post-index-change"))?;
        fs::remove_file(self.dir.join(".git/hooks/post-commit"))?;
        assert_eq!(self.setup(&["ls-tree", "--name-only", "HEAD"])?.stdout, b"a\n");
        assert_eq!(self.setup(&["show", "HEAD:a"])?.stdout, b"second\n");
        assert_eq!(self.setup(&["status", "--porcelain"])?.stdout, b"A  other\n");
        self.write("a", b"third\n")?;
        self.driver(&["commit", "-qi", "--fixup=HEAD", "--trailer", "Test=ok", "a"])?;
        assert_eq!(self.setup(&["show", "HEAD:other"])?.stdout, b"staged\n");
        assert_eq!(self.setup(&["log", "-1", "--format=%B"])?.stdout, b"fixup! only a\n\nTest: ok\n\n");
        assert!(self.setup(&["status", "--porcelain"])?.stdout.is_empty());
        Ok(())
    }

    fn dispatch_and_status(&self) -> Test {
        self.compare(&["-c", "alias.one=two", "-c", "alias.two=rev-parse 'HEAD'", "one"])?;
        self.compare(&["-c", "alias.Print.command=!printf '%s\\n'", "Print", "two words", "b"])?;
        self.compare(&["-c", "alias.one=two", "-c", "alias.two=one", "one"])?;
        self.compare(&["not-a-real-fori-command"])?;
        self.write(".gitignore", b"*.out\n")?;
        self.write("a.out", b"ignored")?;
        fs::create_dir(self.dir.join("dir"))?;
        self.write("dir/b.out", b"ignored")?;
        self.write("new file", b"content")?;
        self.write("specs", b"new file\0a\0")?;
        self.driver(&["add", "--chmod=+x", "--pathspec-file-nul", "--pathspec-from-file=specs"])?;
        let index = self.setup(&["ls-files", "-s"])?;
        assert_eq!(index.stdout.split(|&c| c == b'\n').filter(|s| s.starts_with(b"100755 ")).count(), 2);
        self.compare(&["status", "-sb", "--ignored"])?;
        self.compare(&["status", "--porcelain=v2", "--ignored", "-uall", "-z"])?;
        self.compare(&["-c", "status.displayCommentPrefix=true", "status", "--ignored"])?;
        self.compare(&["-c", "color.ui=always", "status", "-sb"])?;
        let head = self.setup(&["rev-parse", "HEAD"])?.stdout;
        self.write(".git/MERGE_HEAD", &head)?;
        self.compare(&["status"])?;
        fs::remove_file(self.dir.join(".git/MERGE_HEAD"))?;
        self.write(".git/CHERRY_PICK_HEAD", &head)?;
        self.compare(&["status"])?;
        Ok(())
    }

    fn resolved_filter_peer(&self) -> Test {
        self.setup(&["checkout", "-qb", "side"])?;
        for name in ["b", "c"] {
            self.write(name, b"side\n")?;
        }
        self.setup(&["add", "b", "c"])?;
        self.setup(&["commit", "-qm", "side"])?;
        self.setup(&["checkout", "-q", "main"])?;
        for name in ["b", "c"] {
            self.write(name, b"main\n")?;
        }
        self.setup(&["add", "b", "c"])?;
        self.setup(&["commit", "-qm", "main"])?;
        let conflict = self.command(false)?.args(["merge", "side"]).output()?;
        assert_eq!(conflict.status.code(), Some(1));
        self.write("b", b"resolved\n")?;
        self.write(".gitattributes", b"b filter=peer\n")?;
        self.setup(&["config", "filter.peer.clean", "printf '<<<<<<< peer\\n' >c; cat"])?;
        let index = self.dir.join(".git/index");
        let before = fs::read(&index)?;
        for missing in [false, true] {
            if missing {
                fs::remove_file(self.dir.join("c"))?;
            } else {
                self.write("c", b"resolved\n")?;
            }
            let out = self.command(true)?.args(["add", "--resolved"]).output()?;
            assert_eq!(out.status.code(), Some(128), "{out:?}");
            assert_eq!(fs::read(&index)?, before);
            assert_eq!(fs::read(self.dir.join("c"))?, b"<<<<<<< peer\n");
            assert!(!self.dir.join(".git/index.lock").exists());
        }
        Ok(())
    }

    fn preflight_and_gitlink(&self, hash: &str) -> Test {
        self.setup(&["update-index", "--skip-worktree", "a"])?;
        fs::remove_file(self.dir.join("a"))?;
        let expected = self.command(false)?.args(["add", "a"]).output()?;
        let actual = self.command(true)?.args(["add", "a"]).output()?;
        assert_eq!(actual.status.code(), Some(1), "{actual:?}");
        assert_eq!(actual.stderr, expected.stderr);
        assert_eq!(self.setup(&["ls-files", "-v"])?.stdout, b"S a\n");
        self.setup(&["update-index", "--no-skip-worktree", "a"])?;
        // Use an intentionally unknown encoding: SHIFT-JIS is now supported.
        self.write(".gitattributes", b"a text working-tree-encoding=X-UNKNOWN\n")?;
        self.write("a", b"hi\n")?;
        let gitdir = fs::File::open(self.dir.join(".git"))?;
        gitdir.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))?;
        let before = gitdir.metadata()?.modified()?;
        for args in [["add", ".gitattributes", "a"], ["commit", "-am", "test"], ["commit", "-m", "test"]] {
            let out = self.command(true)?.args(args).output()?;
            assert_eq!(out.status.code(), Some(128), "{out:?}");
            assert!(
                out.stdout.is_empty() && String::from_utf8_lossy(&out.stderr).contains("not supported by fori yet"),
                "{out:?}"
            );
            assert_eq!(gitdir.metadata()?.modified()?, before, "{args:?}");
        }
        self.write(".gitattributes", b"a text working-tree-encoding=SHIFT-JIS\n")?;
        self.write("a", b"\x82\xa0\n")?;
        self.driver(&["add", ".gitattributes", "a"])?;
        assert_eq!(self.setup(&["show", ":a"])?.stdout, "あ\n".as_bytes());
        self.setup(&["reset", "-q", "HEAD", "--", ".gitattributes", "a"])?;
        fs::remove_file(self.dir.join(".gitattributes"))?;
        self.write("a", b"one\n")?;
        let oid = "1".repeat(if hash == "sha1" { 40 } else { 64 });
        self.setup(&["update-index", "--add", "--cacheinfo", "160000", &oid, "sub"])?;
        let expected = self.setup(&["commit", "-m", "link"])?;
        let head = self.setup(&["rev-parse", "HEAD"])?.stdout;
        self.setup(&["reset", "--soft", "HEAD^"])?;
        let actual = self.driver(&["-c", "core.fsmonitor=true", "commit", "-m", "link"])?;
        assert_eq!(actual.stdout, expected.stdout);
        assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, head);
        self.setup(&["update-index", "--force-remove", "sub"])?;
        self.driver(&["commit", "-m", "remove external link"])?;
        self.setup(&["fsck", "--no-dangling"])?;
        Ok(())
    }

    fn embedded(&self, hash: &str) -> Test {
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "sub"])?;
        self.setup(&["-C", "sub", "commit", "--allow-empty", "-qm", "one"])?;
        self.driver(&["add", "sub"])?;
        let sub_head = || self.setup(&["-C", "sub", "rev-parse", "HEAD"]).map(|o| o.stdout);
        assert_eq!(self.setup(&["rev-parse", ":sub"])?.stdout, sub_head()?);
        self.driver(&["-c", "core.fsmonitor=true", "commit", "-m", "add sub"])?;
        self.setup(&["-C", "sub", "commit", "--allow-empty", "-qm", "two"])?;
        // The editor runs after the prompt but before the parent index lock.
        let before = fs::read(self.dir.join(".git/index"))?;
        let reviewed = sub_head()?;
        self.write("peer", b"test ! -e .git/index.lock && \"$FORI_GIT\" -C sub commit -qm peer --allow-empty\n")?;
        let mut child = self
            .command(true)?
            .env("GIT_EDITOR", "sh peer")
            .args(["add", "-p", "--no-auto-advance", "sub"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        std::io::Write::write_all(&mut child.stdin.take().ok_or("missing input")?, b"e\nq\n")?;
        let out = child.wait_with_output()?;
        assert_eq!(out.status.code(), Some(128), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("submodule HEAD changed"), "{out:?}");
        assert_ne!(sub_head()?, reviewed);
        assert_eq!(fs::read(self.dir.join(".git/index"))?, before);
        assert!(!self.dir.join(".git/index.lock").exists());
        fs::remove_file(self.dir.join("peer"))?;
        self.driver(&["-c", "core.fsmonitor=true", "commit", "-am", "update sub"])?;
        assert_eq!(self.setup(&["rev-parse", "HEAD:sub"])?.stdout, sub_head()?);
        let id = sub_head()?;
        self.write("sub/extra", b"child\n")?;
        for staged in [false, true] {
            if staged {
                self.setup(&["-C", "sub", "add", "extra"])?;
            }
            for mode in ["--short", "--porcelain", "--porcelain=v2"] {
                self.compare(&["status", mode])?;
            }
        }
        self.setup(&["-C", "sub", "reset", "--hard", "HEAD"])?;
        fs::remove_file(self.dir.join("a"))?;
        fs::rename(self.dir.join("sub"), self.dir.join("a"))?;
        self.driver(&["add", "-u"])?;
        assert_eq!(self.setup(&["rev-parse", ":a"])?.stdout, id);
        assert!(self.setup(&["ls-files", "-s"])?.stdout.starts_with(b"160000 "));
        self.setup(&["fsck", "--no-dangling"])?;
        Ok(())
    }

    fn renames_and_vars(&self) -> Test {
        self.compare(&["var", "-z", "GIT_AUTHOR_IDENT"])?;
        self.compare(&["var", "-z", "GIT_AUTHOR_NAME", "GIT_COMMITTER_EMAIL", "GIT_AUTHOR_DATE", "GIT_CONFIG_GLOBAL"])?;
        fs::rename(self.dir.join("a"), self.dir.join("b"))?;
        self.driver(&["add", "-N", "b"])?;
        for stage in [false, true] {
            if stage {
                self.driver(&["add", "-A"])?;
            }
            for mode in ["--porcelain", "--porcelain=v2"] {
                self.compare(&["status", mode])?;
                self.compare(&["status", mode, "-z"])?;
                self.compare(&["status", mode, "--no-renames"])?;
            }
        }
        fs::rename(self.dir.join("b"), self.dir.join("c"))?;
        self.driver(&["add", "-N", "c"])?;
        self.compare(&["status", "--porcelain=v2", "-z", "-uno"])?;
        self.write("c", b"one\ntwo\n")?;
        self.compare(&["status", "--porcelain=v2", "-z", "-uno"])?;
        Ok(())
    }

    fn amend_hooks(&self) -> Test {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(self.dir.join(".git/hooks"))?;
        for hook in ["post-commit", "post-rewrite"] {
            let path = self.dir.join(".git/hooks").join(hook);
            fs::write(&path, format!("#!/bin/sh\necho {hook} >>events\n"))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
        self.write("newmsg", b"changed\n")?;
        self.driver(&["commit", "--no-post-rewrite", "-Fnewmsg", "--amend"])?;
        let events = self.dir.join("events");
        assert_eq!(fs::read(&events)?, b"post-commit\n");
        self.driver(&["commit", "--amend", "--no-post-rewrite", "--post-rewrite", "-m", "again"])?;
        assert_eq!(fs::read(events)?, b"post-commit\npost-commit\npost-rewrite\n");
        Ok(())
    }

    fn amend_notes(&self) -> Test {
        self.setup(&["config", "notes.rewriteRef", "refs/notes/*"])?;
        self.setup(&["notes", "add", "-m", "remember"])?;
        self.driver(&["commit", "--amend", "--author=Other <other@example.org>", "-m", "second"])?;
        assert_eq!(self.setup(&["notes", "show"])?.stdout, b"remember\n");
        assert_eq!(self.setup(&["log", "-1", "--format=%an", "refs/notes/commits"])?.stdout, b"Other\n");
        self.driver(&["commit", "--amend", "--no-post-rewrite", "-m", "third"])?;
        assert!(!self.command(false)?.args(["notes", "show"]).output()?.status.success());
        Ok(())
    }

    fn repair_conflicts(&self) -> Test {
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        let pointer = self.dir.join(".git/worktrees/linked/gitdir");
        let original = fs::read(&pointer)?;
        let link = fs::read(self.dir.join("linked/.git"))?;
        fs::rename(self.dir.join("linked"), self.dir.join("moved"))?;
        fs::create_dir(self.dir.join("second"))?;
        self.write("second/.git", &link)?;
        for paths in [["moved", "second"], ["second", "moved"]] {
            let out = self.command(true)?.args(["worktree", "repair"]).args(paths).output()?;
            assert_eq!(out.status.code(), Some(128));
            assert_eq!(fs::read(&pointer)?, original);
            for path in paths {
                assert_eq!(fs::read(self.dir.join(path).join(".git"))?, link);
            }
        }
        self.driver(&["worktree", "repair", "moved", "./moved"])?;
        assert_ne!(fs::read(pointer)?, original);
        Ok(())
    }

    fn worktree_search_parent(&self) -> Test {
        use std::os::unix::fs::PermissionsExt;
        self.setup(&["worktree", "add", "-q", "--detach", "source"])?;
        let parent = self.dir.join("parent");
        fs::create_dir(&parent)?;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o333))?;
        let moved = self.command(true)?.args(["worktree", "move", "source", "parent/moved"]).output();
        let added = self.command(true)?.args(["worktree", "add", "--detach", "parent/added"]).output();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))?;
        for out in [moved?, added?] {
            assert!(out.status.success(), "{out:?}");
        }
        for path in ["parent/moved", "parent/added"] {
            assert_eq!(self.setup(&["-C", path, "show", ":a"])?.stdout, b"one\n");
        }
        // Neither a same-parent rename with the same link nor an in-place
        // registration without a checkout requires writing the other directory.
        fs::set_permissions(parent.join("moved"), fs::Permissions::from_mode(0o555))?;
        self.driver(&["worktree", "move", "parent/moved", "parent/again"])?;
        fs::set_permissions(parent.join("again"), fs::Permissions::from_mode(0o755))?;
        fs::create_dir(parent.join("empty"))?;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555))?;
        let added = self.driver(&["worktree", "add", "--no-checkout", "--detach", "parent/empty"]);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))?;
        added?;
        assert!(parent.join("empty/.git").is_file());
        Ok(())
    }

    fn worktree_blocked_destination(&self) -> Test {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        self.setup(&["branch", "saved"])?;
        self.setup(&["commit", "--allow-empty", "-qm", "next"])?;
        self.setup(&["worktree", "add", "-q", "--detach", "parent/held"])?;
        self.setup(&["worktree", "add", "-q", "--detach", "from/source"])?;
        self.write("parent/held/pending", b"private staging\n")?;
        self.setup(&["-C", "parent/held", "add", "pending"])?;
        let parent = self.dir.join("parent");
        let target = parent.join("held");
        fs::rename(&target, self.dir.join("offline"))?;
        let files = [".git/config", ".git/worktrees/held/index", ".git/worktrees/held/gitdir", "from/source/.git"];
        let snapshot = || -> Test<Vec<_>> {
            files
                .iter()
                .map(|p| {
                    let file = self.dir.join(p);
                    Ok((file.metadata()?.ino(), fs::read(file)?))
                })
                .collect()
        };
        let before = snapshot()?;
        let tip = self.setup(&["rev-parse", "saved"])?.stdout;
        let refuse = |args: &[&str]| -> Test {
            let out = self.command(true)?.args(["-c", "core.configLockTimeout=0", "worktree"]).args(args).output()?;
            assert_eq!(out.status.code(), Some(128), "{args:?}: {out:?}");
            assert_eq!(snapshot()?, before, "{args:?}");
            assert_eq!(self.setup(&["rev-parse", "saved"])?.stdout, tip);
            Ok(())
        };
        let reset = ["add", "-f", "--relative-paths", "-B", "saved", "parent/held", "HEAD"];
        let moved = ["move", "-f", "--relative-paths", "from/source", "parent/held"];
        fs::remove_dir(&parent)?;
        symlink("missing", &parent)?;
        refuse(&reset)?;
        assert!(parent.is_symlink());
        fs::remove_file(&parent)?;
        fs::create_dir(&parent)?;
        self.write(".git/config.lock", b"peer\n")?;
        refuse(&reset)?;
        refuse(&["add", "-f", "--relative-paths", "--detach", "parent/held"])?;
        refuse(&moved)?;
        assert_eq!(fs::read(self.dir.join(".git/config.lock"))?, b"peer\n");
        fs::remove_file(self.dir.join(".git/config.lock"))?;
        let admin = self.dir.join(".git/worktrees");
        let fresh = ["add", "--relative-paths", "-B", "saved", "parent/fresh", "HEAD"];
        fs::rename(&admin, self.dir.join(".git/saved-trees"))?;
        symlink("saved-trees", &admin)?;
        refuse(&fresh)?;
        assert!(!parent.join("fresh").exists());
        assert!(admin.is_symlink());
        fs::remove_file(&admin)?;
        fs::rename(self.dir.join(".git/saved-trees"), &admin)?;
        for (name, args) in [
            (".git/worktrees", reset.as_slice()),
            (".git/worktrees", &moved),
            (".git/worktrees", &fresh),
            (".git/worktrees/held", &reset),
            ("parent", &reset),
            ("parent", &moved),
            ("from", &moved),
            ("from/source", &moved),
            (".git/config", &reset),
            ("parent/held", &reset),
        ] {
            let path = self.dir.join(name);
            if path == target {
                fs::create_dir(&path)?;
            }
            let original = path.metadata()?.permissions();
            fs::set_permissions(&path, fs::Permissions::from_mode(original.mode() & !0o222))?;
            if rustix::fs::access(&path, rustix::fs::Access::WRITE_OK).is_err() {
                refuse(args)?;
            }
            fs::set_permissions(&path, original)?;
        }
        fs::remove_dir(target)?;
        self.driver(&["worktree", "repair", "offline"])?;
        assert_eq!(self.setup(&["-C", "offline", "show", ":pending"])?.stdout, b"private staging\n");
        Ok(())
    }

    fn worktree_cross_device(&self) -> Test {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let other = std::path::Path::new("/dev/shm");
        if !other.is_dir() || other.metadata()?.dev() == self.dir.metadata()?.dev() {
            return Ok(());
        }
        let dir = other.join(self.dir.file_name().ok_or("missing fixture name")?);
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir) {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return Ok(());
            }
            return Err(e.into());
        }
        let temp = Self { dir, git: self.git.clone() };
        let target = temp.dir.join("held");
        let name = target.to_str().ok_or("invalid fixture path")?;
        self.setup(&["worktree", "add", "-q", "--detach", name])?;
        self.setup(&["worktree", "add", "-q", "--detach", "source"])?;
        temp.write("held/pending", b"staged\n")?;
        self.setup(&["-C", name, "add", "pending"])?;
        let offline = temp.dir.join("offline");
        fs::rename(&target, &offline)?;
        let snapshot = || -> Test<Vec<_>> {
            [".git/config", ".git/worktrees/held/index", ".git/worktrees/held/gitdir", "source/.git"]
                .map(|p| {
                    let file = self.dir.join(p);
                    Ok((file.metadata()?.ino(), fs::read(file)?))
                })
                .into_iter()
                .collect()
        };
        let before = snapshot()?;
        let out = self.command(true)?.args(["worktree", "move", "-f", "--relative-paths", "source", name]).output()?;
        assert_eq!(out.status.code(), Some(128), "{out:?}");
        assert_eq!(snapshot()?, before);
        assert!(!target.exists());
        // A writable empty root is insufficient if neither staging location works.
        fs::create_dir(&target)?;
        fs::set_permissions(&temp.dir, fs::Permissions::from_mode(0o500))?;
        let blocked = rustix::fs::access(&temp.dir, rustix::fs::Access::WRITE_OK).is_err();
        let mut cmd = self.command(true)?;
        let result =
            blocked.then(|| cmd.args(["worktree", "add", "-f", "--relative-paths", "--detach", name]).output());
        fs::set_permissions(&temp.dir, fs::Permissions::from_mode(0o700))?;
        if let Some(result) = result {
            let out = result?;
            assert_eq!(out.status.code(), Some(128), "{out:?}");
            assert_eq!(snapshot()?, before);
        }
        fs::remove_dir(&target)?;
        fs::rename(offline, &target)?;
        assert_eq!(self.setup(&["-C", name, "show", ":pending"])?.stdout, b"staged\n");
        // Moving between siblings does not require the metadata to be on their device.
        let next = temp.dir.join("next");
        self.driver(&["worktree", "move", name, next.to_str().ok_or("invalid fixture path")?])?;
        assert_eq!(temp.setup(&["-C", "next", "show", ":pending"])?.stdout, b"staged\n");
        Ok(())
    }

    fn worktree_move_preflight(&self) -> Test {
        self.setup(&["worktree", "add", "-q", "--detach", "source"])?;
        self.setup(&["worktree", "add", "-q", "--detach", "parent/held"])?;
        self.write("parent/held/staged", b"saved\n")?;
        self.setup(&["-C", "parent/held", "add", "staged"])?;
        fs::rename(self.dir.join("parent"), self.dir.join("offline"))?;
        let index = self.dir.join(".git/worktrees/held/index");
        let original = fs::read(&index)?;
        let config = fs::read(self.dir.join(".git/config"))?;
        for name in ["parent/held", "parent/held/", "parent/held/."] {
            let out =
                self.command(true)?.args(["worktree", "move", "-ff", "--relative-paths", "source", name]).output()?;
            assert_eq!(out.status.code(), Some(128), "{name}: {out:?}");
            assert_eq!(fs::read(&index)?, original);
            assert_eq!(fs::read(self.dir.join(".git/config"))?, config);
            assert!(self.dir.join("source/.git").is_file());
            assert!(!self.dir.join("parent").exists());
        }
        self.driver(&["worktree", "repair", "offline/held"])?;
        assert_eq!(self.setup(&["-C", "offline/held", "show", ":staged"])?.stdout, b"saved\n");
        Ok(())
    }

    fn worktree_add_preflight(&self) -> Test {
        use std::os::unix::fs::symlink;
        self.setup(&["branch", "saved"])?;
        self.setup(&["commit", "--allow-empty", "-qm", "second"])?;
        let tip = self.setup(&["rev-parse", "saved"])?.stdout;
        for name in ["saved", ".hidden"] {
            let out = self.command(true)?.args(["worktree", "add", "--orphan", "-b", name, "trial"]).output()?;
            assert_eq!(out.status.code(), Some(128), "{name}: {out:?}");
            assert!(!self.dir.join("trial").exists());
            assert!(!self.dir.join(".git/worktrees").exists());
        }
        fs::create_dir(self.dir.join("outside"))?;
        symlink("outside", self.dir.join("alias"))?;
        for path in ["", "alias", "alias/", "alias/.", "alias/./.", ".git/."] {
            let out = self.command(true)?.args(["worktree", "add", "-B", "saved", path]).output()?;
            assert_eq!(out.status.code(), Some(128), "{path}: {out:?}");
            assert_eq!(self.setup(&["rev-parse", "saved"])?.stdout, tip);
            assert!(fs::read_dir(self.dir.join("outside"))?.next().is_none());
            assert!(!self.dir.join(".git/worktrees").exists());
        }
        Ok(())
    }

    fn worktree_cutoff_range(&self) -> Test {
        use std::time::{Duration, SystemTime};
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        self.write("linked/pending", b"staged\n")?;
        self.setup(&["-C", "linked", "add", "pending"])?;
        fs::rename(self.dir.join("linked"), self.dir.join("moved"))?;
        let admin = self.dir.join(".git/worktrees/linked");
        let index = admin.join("index");
        fs::File::open(&index)?.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000))?;
        let original = fs::read(&index)?;
        for date in [
            "2100-01-01T00:00:00Z",
            "2100-01-01T00:00:00+01:00",
            "2099-12-31T23:59:59-01:00",
            "9999-12-31T23:59:59Z",
            "1969-12-31T23:59:59-02:00",
        ] {
            for action in ["list", "prune"] {
                let out = self.command(true)?.args(["worktree", action, "--expire", date, "--expire=all"]).output()?;
                assert_eq!(out.status.code(), Some(128), "{action} {date}: {out:?}");
                assert!(out.stdout.is_empty());
                assert_eq!(fs::read(&index)?, original);
                assert!(admin.join("HEAD").is_file());
            }
        }
        self.driver(&["worktree", "repair", "moved"])?;
        assert_eq!(self.setup(&["-C", "moved", "show", ":pending"])?.stdout, b"staged\n");
        Ok(())
    }

    fn worktree_expiry(&self) -> Test {
        use std::time::{Duration, SystemTime};
        for (name, seconds) in [("west", 1_700_000_001), ("east", 1_700_000_000), ("north", 1_699_999_999)] {
            self.setup(&["worktree", "add", "-q", "--detach", name])?;
            fs::rename(self.dir.join(name), self.dir.join(format!("missing-{name}")))?;
            let index = self.dir.join(".git/worktrees").join(name).join("index");
            fs::File::open(index)?.set_modified(SystemTime::UNIX_EPOCH + Duration::new(seconds, 500_000_000))?;
        }
        // Compare in the same directory: two fixtures need not have the same readdir order.
        for cutoff in [
            "@1700000000",
            "@1700000000 -0900",
            "1700000000 +1100",
            "2023-11-14 17:13:20 -0500",
            "2023-11-15T00:13:20+0200",
            "2023-11-14T22:13:20.999Z",
            "now",
            "never",
        ] {
            let dry = ["worktree", "prune", "-nv", "--expire", cutoff];
            let expected = self.setup(&dry)?;
            let actual = self.driver(&dry)?;
            assert_eq!(actual.stderr, expected.stderr);
            assert_eq!(actual.stdout, expected.stdout);
            self.compare(&["worktree", "list", "--porcelain", "-z", "--expire", cutoff])?;
        }
        for clock in ["invalid", "-1", "2147483648"] {
            for action in ["list", "prune"] {
                let out = self
                    .command(true)?
                    .env("GIT_TEST_DATE_NOW", clock)
                    .args(["worktree", action, "--expire=1.day.ago", "--expire=all"])
                    .output()?;
                assert_eq!(out.status.code(), Some(128), "{action} {clock}: {out:?}");
                assert!(out.stdout.is_empty());
            }
        }
        let report = self.driver(&["worktree", "prune", "-n", "--expire=@1700000000"])?;
        let report = String::from_utf8(report.stderr)?;
        assert!(report.contains("worktrees/east:") && report.contains("worktrees/north:"));
        assert!(!report.contains("worktrees/west:"));
        assert_eq!(fs::read_dir(self.dir.join(".git/worktrees"))?.count(), 3);
        Ok(())
    }

    fn remove_after_ignored_edit(&self) -> Test {
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        self.write(".git/info/exclude", b"local\n")?;
        self.write("linked/local", b"before\n")?;
        fs::File::open(self.dir.join("linked/a"))?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        self.install("post-index-change", "echo 'written by hook' >\"$HOME/linked/local\"")?;
        let out = self.command(true)?.args(["worktree", "remove", "linked"]).output()?;
        assert_eq!(out.status.code(), Some(128), "{out:?}");
        assert_eq!(fs::read(self.dir.join("linked/local"))?, b"written by hook\n");
        assert_eq!(self.setup(&["-C", "linked", "show", ":a"])?.stdout, b"one\n");
        assert!(self.setup(&["-C", "linked", "status", "--porcelain"])?.stdout.is_empty());
        Ok(())
    }

    fn blocked_worktree_removal(&self) -> Test {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        self.setup(&["worktree", "add", "-q", "--detach", "parent/linked"])?;
        let root = self.dir.join("parent/linked");
        let admin = self.dir.join(".git/worktrees/linked");
        let check = |path: &str, force: bool| -> Test {
            let snapshot = || -> Test<Vec<_>> {
                let mut files = vec![root.join(".git"), root.join("a"), admin.join("index"), admin.join("gitdir")];
                if force {
                    files.extend([root.join("private"), root.join("local/deep/change")]);
                }
                files.iter().map(|p| Ok((p.metadata()?.ino(), fs::read(p)?))).collect()
            };
            let before = snapshot()?;
            let path = self.dir.join(path);
            let mode = path.metadata()?.permissions();
            let mut cmd = self.command(true)?;
            cmd.args(["worktree", "remove"]);
            if force {
                cmd.arg("--force");
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o555))?;
            let blocked = rustix::fs::access(&path, rustix::fs::Access::WRITE_OK).is_err();
            let out = blocked.then(|| cmd.arg("parent/linked").output());
            fs::set_permissions(&path, mode)?;
            if let Some(out) = out {
                let out = out?;
                assert_eq!(out.status.code(), Some(128), "{path:?}: {out:?}");
                assert_eq!(snapshot()?, before, "{path:?}");
                for name in ["index.lock", "gitdir.lock", "HEAD.lock"] {
                    assert!(!admin.join(name).exists());
                }
            }
            Ok(())
        };
        fs::File::open(root.join("a"))?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        let dirs = ["parent", "parent/linked", ".git", ".git/worktrees"];
        for path in dirs {
            check(path, false)?;
        }
        self.write("parent/linked/a", b"only staged\n")?;
        self.setup(&["-C", "parent/linked", "add", "a"])?;
        self.write("parent/linked/a", b"unstaged\n")?;
        self.write("parent/linked/private", b"untracked\n")?;
        fs::create_dir_all(root.join("local/deep"))?;
        self.write("parent/linked/local/deep/change", b"nested\n")?;
        for path in dirs.into_iter().chain(["parent/linked/local", "parent/linked/local/deep"]) {
            check(path, true)?;
        }
        assert_eq!(self.setup(&["-C", "parent/linked", "show", ":a"])?.stdout, b"only staged\n");
        self.driver(&["worktree", "remove", "--force", "parent/linked"])?;
        assert!(!root.exists() && !admin.exists());
        Ok(())
    }

    fn remove_after_refresh(&self) -> Test {
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        fs::File::open(self.dir.join("linked/a"))?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        self.install("post-index-change", "echo peer >\"$HOME/linked/a\"")?;
        let result = self.command(true)?.args(["worktree", "remove", "linked"]).output()?;
        assert!(!result.status.success());
        assert_eq!(fs::read(self.dir.join("linked/a"))?, b"peer\n");
        assert!(self.dir.join(".git/worktrees/linked/index").is_file());
        Ok(())
    }

    fn module_template(&self) -> Test {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(self.dir.join("templates/hooks"))?;
        self.write("templates/hooks/post-checkout", b"#!/bin/sh\necho child >hook.run\nexit 1\n")?;
        fs::set_permissions(self.dir.join("templates/hooks/post-checkout"), fs::Permissions::from_mode(0o755))?;
        let template = self.dir.join("templates");
        let result = self
            .command(true)?
            .args([
                "-c",
                "protocol.file.allow=always",
                "-c",
                &format!("init.templateDir={}", template.display()),
                "submodule",
                "add",
                "./",
                "child",
            ])
            .output()?;
        assert!(!result.status.success());
        assert_eq!(fs::read(self.dir.join("child/hook.run"))?, b"child\n");
        assert!(self.setup(&["ls-files", "--", "child", ".gitmodules"])?.stdout.is_empty());
        Ok(())
    }

    fn remove_busy_checkout(&self) -> Test {
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        let outside = self
            .command(true)?
            .args(["--git-dir=.git/worktrees/linked", "--work-tree=linked", "submodule", "status"])
            .output()?;
        assert_eq!(outside.status.code(), Some(1));
        assert!(outside.stdout.is_empty());
        // Only the lock of a repository is a sign of work, not a lock file of another tool.
        self.setup(&["init", "-q", "linked/nested"])?;
        self.write("linked/HEAD", b"plain file")?;
        self.write("linked/Cargo.lock", b"plain file")?;
        self.write("linked/nested/.git/index.lock", b"peer")?;
        let remove = ["worktree", "remove", "--force", "linked"];
        assert!(!self.command(true)?.args(remove).output()?.status.success());
        assert_eq!(fs::read(self.dir.join("linked/nested/.git/index.lock"))?, b"peer");
        assert_eq!(
            self.setup(&["-C", "linked", "rev-parse", "HEAD"])?.stdout,
            self.setup(&["rev-parse", "HEAD"])?.stdout
        );
        fs::remove_file(self.dir.join("linked/nested/.git/index.lock"))?;
        self.driver(&remove)?;
        assert!(!self.dir.join("linked").exists());
        Ok(())
    }

    fn missing_module_reference(&self) -> Test {
        self.setup(&["-c", "protocol.file.allow=always", "submodule", "add", "./", "child"])?;
        self.setup(&["commit", "-qm", "child"])?;
        self.setup(&["clone", "-q", ".", "copy"])?;
        let copy = self.dir.join("copy");
        let config = fs::read(copy.join(".git/config"))?;
        let result = self
            .command(true)?
            .args([
                "-C",
                "copy",
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--reference",
                "..",
                "--reference",
                "missing",
            ])
            .output()?;
        assert_eq!(result.status.code(), Some(128));
        assert!(String::from_utf8_lossy(&result.stderr).contains("reference repository 'missing'"));
        assert_eq!(fs::read(copy.join(".git/config"))?, config);
        assert!(!copy.join(".git/modules").exists());
        assert!(fs::read_dir(copy.join("child"))?.next().is_none());
        Ok(())
    }

    fn locked_nested_sibling(&self, hash: &str) -> Test {
        self.setup(&["clone", "-q", ".", "leaf"])?;
        self.setup(&["submodule", "add", "./leaf", "leaf"])?;
        self.setup(&["commit", "-qm", "leaf"])?;
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "outer"])?;
        for path in ["left", "right"] {
            self.setup(&["-C", "outer", "-c", "protocol.file.allow=always", "submodule", "add", "../", path])?;
        }
        let args = ["-C", "outer", "-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive"];
        let modules = self.dir.join("outer/.git/modules");
        let left = fs::read(modules.join("left/config"))?;
        let right = fs::read(modules.join("right/config"))?;
        self.write("outer/.git/modules/right/config.lock", b"peer")?;
        let failed = self.command(true)?.args(args).output()?;
        assert_eq!(failed.status.code(), Some(128), "{failed:?}");
        assert!(String::from_utf8_lossy(&failed.stderr).contains("nested submodule config is locked"));
        assert_eq!(fs::read(modules.join("left/config"))?, left);
        assert_eq!(fs::read(modules.join("right/config"))?, right);
        assert_eq!(fs::read(modules.join("right/config.lock"))?, b"peer");
        for path in ["left", "right"] {
            assert!(!modules.join(path).join("modules").try_exists()?);
            assert!(fs::read_dir(self.dir.join("outer").join(path).join("leaf"))?.next().is_none());
        }
        fs::remove_file(modules.join("right/config.lock"))?;

        // The first checkout can invalidate the selection before the second starts.
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(self.dir.join("templates/hooks"))?;
        self.write("templates/hooks/post-checkout", b"#!/bin/sh\necho '  branch = peer' >>../../.gitmodules\n")?;
        fs::set_permissions(self.dir.join("templates/hooks/post-checkout"), fs::Permissions::from_mode(0o755))?;
        let failed = self.command(true)?.env("GIT_TEMPLATE_DIR", self.dir.join("templates")).args(args).output()?;
        assert_eq!(failed.status.code(), Some(128), "{failed:?}");
        assert!(String::from_utf8_lossy(&failed.stderr).contains("nested submodule inputs changed"));
        assert!(fs::read(self.dir.join("outer/.gitmodules"))?.ends_with(b"branch = peer\n"));
        assert_eq!(fs::read(self.dir.join("outer/left/leaf/a"))?, b"one\n");
        assert_eq!(fs::read(modules.join("right/config"))?, right);
        assert!(!modules.join("right/modules").try_exists()?);
        self.driver(&args)?;
        for path in ["left", "right"] {
            assert_eq!(fs::read(self.dir.join("outer").join(path).join("leaf/a"))?, b"one\n");
        }
        Ok(())
    }

    fn changed_module_inputs(&self, hash: &str) -> Test {
        use std::os::unix::fs::PermissionsExt;
        self.setup(&["clone", "-q", ".", "leaf"])?;
        self.setup(&["submodule", "add", "./leaf", "leaf"])?;
        self.setup(&["commit", "-qm", "middle"])?;
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "outer"])?;
        for name in ["first", "second"] {
            self.setup(&["-C", "outer", "-c", "protocol.file.allow=always", "submodule", "add", "../", name])?;
        }
        self.setup(&["-C", "outer", "commit", "-qm", "outer"])?;
        let template = self.dir.join("templates");
        fs::create_dir_all(template.join("hooks"))?;
        let run = |copy: &str, script: &str, recursive: bool| -> Test<Output> {
            self.setup(&["clone", "-q", "outer", copy])?;
            let hook = "templates/hooks/post-checkout";
            self.write(hook, format!("#!/bin/sh\ncase $PWD in */first) {script};; esac\n").as_bytes())?;
            fs::set_permissions(self.dir.join(hook), fs::Permissions::from_mode(0o755))?;
            let mut command = self.command(true)?;
            command.env("GIT_TEMPLATE_DIR", &template).args([
                "-C",
                copy,
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--quiet",
            ]);
            if recursive {
                command.arg("--recursive");
            }
            Ok(command.output()?)
        };

        // A checkout hook owns its edits. Do not register the original URL over them.
        let peer = "echo '[submodule \"leaf\"]' >>../.git/modules/first/config; echo ' url = peer' >>../.git/modules/first/config";
        for (copy, script, message) in [
            ("config", peer, "configuration changed"),
            ("manifest", "echo ' branch = peer' >>.gitmodules", "inputs changed"),
            ("index", "mv ../.git/modules/first/index ../.git/modules/first/saved", "index changed"),
        ] {
            let failed = run(copy, script, true)?;
            assert_eq!(failed.status.code(), Some(128), "{failed:?}");
            assert!(String::from_utf8_lossy(&failed.stderr).contains(message), "{failed:?}");
            let root = self.dir.join(copy);
            assert!(!root.join(".git/modules/first/modules").try_exists()?);
            assert!(!root.join("first/leaf/.git").try_exists()?);
            assert!(!root.join(".git/modules/second").try_exists()?);
            assert!(!root.join(".git/modules/first/config.lock").try_exists()?);
        }
        assert_eq!(self.setup(&["-C", "config/first", "config", "--get-all", "submodule.leaf.url"])?.stdout, b"peer\n");
        assert!(fs::read(self.dir.join("manifest/first/.gitmodules"))?.ends_with(b"branch = peer\n"));
        assert!(self.dir.join("index/.git/modules/first/saved").is_file());

        // Invalidate the next sibling without touching its destination.
        for (copy, script) in [
            ("changed", "echo ' branch = peer' >>../.gitmodules"),
            ("moved", "mv ../.git/index ../.git/saved"),
            ("local", "echo '[peer]' >>../.git/config"),
        ] {
            let failed = run(copy, script, false)?;
            assert_eq!(failed.status.code(), Some(128), "{failed:?}");
            assert!(String::from_utf8_lossy(&failed.stderr).contains("superproject changed"));
            let root = self.dir.join(copy);
            assert!(root.join("first/.git").is_file());
            assert!(!root.join(".git/modules/second").try_exists()?);
            assert!(!root.join("second/.git").try_exists()?);
        }
        assert!(self.dir.join("moved/.git/saved").is_file());
        assert!(fs::read(self.dir.join("local/.git/config"))?.ends_with(b"[peer]\n"));
        let clean = run("normal", "echo peer >note", true)?;
        assert!(clean.status.success(), "{clean:?}");
        assert_eq!(fs::read(self.dir.join("normal/first/note"))?, b"peer\n");
        assert_eq!(fs::read(self.dir.join("normal/second/leaf/a"))?, b"one\n");

        // A reference hook can run in the private clone before any child is visible.
        let url = format!("file://{}", self.dir.canonicalize()?.display());
        self.setup(&["clone", "-q", &url, "staged"])?;
        let hook = "templates/hooks/reference-transaction";
        self.write(
            hook,
            br#"#!/bin/sh
cd "$PARENT_REPO" || exit 1
if test ! -f ran; then
    echo ok >ran
    echo '[submodule "leaf"]' >>.git/config
    echo ' url = peer' >>.git/config
fi
"#,
        )?;
        fs::set_permissions(self.dir.join(hook), fs::Permissions::from_mode(0o755))?;
        let staged = self.dir.join("staged");
        let failed = self
            .command(true)?
            .env("GIT_TEMPLATE_DIR", template)
            .env("PARENT_REPO", &staged)
            .args(["-C", "staged", "-c", "protocol.file.allow=always", "submodule", "update", "--init", "--depth=1"])
            .output()?;
        assert_eq!(failed.status.code(), Some(128), "{failed:?}");
        assert!(String::from_utf8_lossy(&failed.stderr).contains("superproject changed"), "{failed:?}");
        assert!(staged.join("ran").is_file());
        assert!(!staged.join(".git/modules").try_exists()?);
        assert_eq!(self.setup(&["-C", "staged", "config", "--get-all", "submodule.leaf.url"])?.stdout, b"peer\n");
        Ok(())
    }

    fn retry_failed_module_checkout(&self) -> Test {
        // The tree is valid, but its last component cannot be checked out.
        let blob = String::from_utf8(self.setup(&["rev-parse", "HEAD:a"])?.stdout)?;
        let long = "z".repeat(300);
        self.setup(&["update-index", "--add", "--cacheinfo", "100644", blob.trim(), &long])?;
        self.setup(&["commit", "-qm", "unmaterializable path"])?;
        let args = ["-c", "protocol.file.allow=always", "submodule", "add", "--name", "libs/item", "./", "deps/child"];
        let config = fs::read(self.dir.join(".git/config"))?;
        let index = fs::read(self.dir.join(".git/index"))?;
        let failed = self.command(true)?.args(args).output()?;
        assert_eq!(failed.status.code(), Some(128), "{failed:?}");
        for name in ["deps/child", ".git/modules/libs/item", ".gitmodules", ".git/index.lock", ".git/config.lock"] {
            assert!(!self.dir.join(name).try_exists()?, "{name}");
        }
        assert_eq!(fs::read(self.dir.join(".git/config"))?, config);
        assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
        self.setup(&["read-tree", "HEAD^"])?;
        self.setup(&["commit", "-qm", "repair source"])?;
        let added = self.driver(&args)?;
        assert!(!String::from_utf8_lossy(&added.stderr).contains(".fori-stage-"));
        assert_eq!(fs::read(self.dir.join("deps/child/a"))?, b"one\n");
        assert_eq!(self.setup(&["rev-parse", ":deps/child"])?.stdout, self.setup(&["rev-parse", "HEAD"])?.stdout);
        assert!(self.setup(&["-C", "deps/child", "status", "--porcelain"])?.stdout.is_empty());
        self.setup(&["-C", "deps/child", "fsck", "--full", "--strict"])?;
        Ok(())
    }

    fn recursive_depth(&self, hash: &str) -> Test {
        self.setup(&["clone", "-q", ".", "leaf"])?;
        self.setup(&["submodule", "add", "./leaf", "leaf"])?;
        self.setup(&["commit", "-qm", "middle"])?;
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "outer"])?;
        let url = format!("file://{}", self.dir.canonicalize()?.display());
        self.setup(&["-C", "outer", "-c", "protocol.file.allow=always", "submodule", "add", &url, "middle"])?;
        self.setup(&["-C", "leaf", "commit", "--allow-empty", "-qm", "new tip"])?;
        let args = [
            "-C",
            "outer",
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
            "--depth=1",
        ];
        let admin = self.dir.join("outer/.git/modules/middle");
        let config = fs::read(admin.join("config"))?;
        let failed = self.command(true)?.args(args).arg("--no-fetch").output()?;
        assert_eq!(failed.status.code(), Some(128), "{failed:?}");
        assert!(String::from_utf8_lossy(&failed.stderr).contains("shallow pin requires a separate fetch"));
        assert_eq!(fs::read(admin.join("config"))?, config);
        assert!(!admin.join("modules").try_exists()?);
        assert!(fs::read_dir(self.dir.join("outer/middle/leaf"))?.next().is_none());
        self.driver(&args)?;
        assert_eq!(
            self.setup(&["-C", "outer/middle/leaf", "rev-parse", "HEAD"])?.stdout,
            self.setup(&["rev-parse", ":leaf"])?.stdout
        );
        assert_eq!(self.setup(&["-C", "outer/middle/leaf", "rev-list", "--count", "HEAD"])?.stdout, b"1\n");
        Ok(())
    }

    fn add_shallow(&self) -> Test {
        self.setup(&["commit", "--allow-empty", "-qm", "tip"])?;
        self.setup(&["branch", "side"])?;
        let url = format!("file://{}", self.dir.canonicalize()?.display());
        let add = self
            .command(true)?
            .args(["-c", "protocol.file.allow=always", "submodule", "add", "--progress", "--depth=1", &url, "child"])
            .output()?;
        assert!(add.status.success());
        assert!(add.stderr.contains(&b'%'));
        assert!(self.setup(&["-C", "child", "for-each-ref", "refs/remotes/origin/side"])?.stdout.is_empty());
        assert_eq!(self.setup(&["-C", "child", "rev-list", "--count", "HEAD"])?.stdout, b"1\n");
        assert_eq!(self.setup(&["rev-parse", ":child"])?.stdout, self.setup(&["rev-parse", "HEAD"])?.stdout);
        // Simulate an interrupted first add after both configuration files were published.
        self.setup(&["reset", "-q", "HEAD", "--", "child", ".gitmodules"])?;
        let retry = ["-c", "protocol.file.allow=always", "submodule", "add", "--depth=1", &url, "child"];
        let index = self.dir.join(".git/modules/child/index");
        let saved = fs::read(&index)?;
        fs::remove_file(&index)?;
        self.write("child/a", b"partial")?;
        let failed = self.command(true)?.args(retry).output()?;
        assert_eq!(failed.status.code(), Some(128));
        assert_eq!(fs::read(self.dir.join("child/a"))?, b"partial");
        assert!(self.setup(&["ls-files", "child", ".gitmodules"])?.stdout.is_empty());
        self.write("child/a", b"one\n")?;
        fs::write(index, saved)?;
        self.driver(&retry)?;
        assert_eq!(self.setup(&["rev-parse", ":child"])?.stdout, self.setup(&["rev-parse", "HEAD"])?.stdout);
        self.write(".git/modules/child/index.lock", b"peer")?;
        let result = self.command(true)?.args(["submodule", "deinit", "child"]).output()?;
        assert!(!result.status.success());
        assert_eq!(fs::read(self.dir.join(".git/modules/child/index.lock"))?, b"peer");
        assert_eq!(fs::read(self.dir.join("child/a"))?, b"one\n");
        Ok(())
    }

    fn absorb_nested(&self, hash: &str) -> Test {
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "parent"])?;
        self.setup(&["-C", "parent", "-c", "protocol.file.allow=always", "submodule", "add", "../", "nested"])?;
        self.setup(&["-C", "parent", "commit", "-qm", "nested"])?;
        self.setup(&["submodule", "add", "./parent", "parent"])?;
        let index = fs::read(self.dir.join("parent/.git/index"))?;
        let head = self.driver(&["-C", "parent/nested", "rev-parse", "HEAD"])?.stdout;
        self.driver(&["submodule", "absorbgitdirs"])?;
        assert_eq!(fs::read(self.dir.join(".git/modules/parent/index"))?, index);
        assert!(self.dir.join(".git/modules/parent/modules/nested/config").is_file());
        assert_eq!(self.driver(&["-C", "parent/nested", "rev-parse", "HEAD"])?.stdout, head);
        assert!(self.driver(&["-C", "parent", "status", "--porcelain"])?.stdout.is_empty());
        Ok(())
    }

    fn linked_paths(&self, hash: &str) -> Test {
        use std::os::unix::fs::MetadataExt;
        for existing in [false, true] {
            let root = self.dir.join("retry");
            if existing {
                fs::create_dir(&root)?;
            }
            // Reject reset's reference update after it wrote the linked index.
            self.install(
                "reference-transaction",
                "test \"$1\" != prepared || test ! -f \"$HOME/.git/worktrees/retry/index\"",
            )?;
            let add = ["worktree", "add", "--detach", "retry", "HEAD"];
            let failed = self.command(true)?.args(add).output()?;
            assert!(!failed.status.success(), "{failed:?}");
            assert_eq!(root.exists(), existing);
            assert!(!root.join("a").exists());
            assert!(!self.dir.join(".git/worktrees/retry").exists());
            fs::remove_file(self.dir.join(".git/hooks/reference-transaction"))?;
            self.driver(&add)?;
            assert_eq!(fs::read(root.join("a"))?, b"one\n");
            let meta = root.join("a").metadata()?;
            let debug = self.setup(&["-C", "retry", "ls-files", "--debug", "a"])?;
            assert!(String::from_utf8(debug.stdout)?.contains(&format!(
                "ctime: {}:{}\n",
                meta.ctime(),
                meta.ctime_nsec()
            )));
            self.setup(&["worktree", "remove", "retry"])?;
        }
        self.setup(&["worktree", "add", "-b", "linked", "linked"])?;
        // A same-depth move needs only the registration backlink to change.
        let pointer = fs::File::open(self.dir.join("linked/.git"))?;
        self.driver(&["worktree", "move", "linked", "moved"])?;
        assert_eq!(pointer.metadata()?.ino(), fs::metadata(self.dir.join("moved/.git"))?.ino());
        self.driver(&["worktree", "move", "moved", "linked"])?;
        self.compare(&["-C", "linked", "rev-parse", "--git-common-dir"])?;
        self.compare(&["-C", "linked", "rev-parse", "--path-format=relative", "--git-common-dir"])?;
        self.setup(&["init", "-q", &format!("--object-format={hash}"), "sub"])?;
        self.setup(&["-C", "sub", "commit", "--allow-empty", "-qm", "nested"])?;
        fs::rename(self.dir.join("sub/.git"), self.dir.join("sub/.real"))?;
        self.write("sub/.git", b"gitdir: .real\n")?;
        self.driver(&["update-index", "--add", "--", "sub"])?;
        assert!(self.setup(&["ls-files", "--stage", "sub"])?.stdout.starts_with(b"160000 "));
        Ok(())
    }

    fn manual_resolution(&self) -> Test {
        self.setup(&["switch", "-c", "topic"])?;
        self.write("a", b"topic\n")?;
        self.setup(&["commit", "-am", "topic"])?;
        self.setup(&["switch", "main"])?;
        self.write("a", b"main\n")?;
        self.setup(&["commit", "-am", "main"])?;
        let conflict = self.command(false)?.args(["rebase", "topic"]).output()?;
        assert_eq!(conflict.status.code(), Some(1));
        let stopped = self.dir.join(".git/rebase-merge/stopped-sha");
        let pick = fs::read(&stopped)?;
        self.write("a", b"resolved\n")?;
        self.driver(&["commit", "-am", "resolved"])?;
        assert_eq!(fs::read(&stopped)?, pick);
        assert!(!self.dir.join(".git/MERGE_MSG").exists());
        let resolved = self.setup(&["rev-parse", "HEAD"])?.stdout;
        self.setup(&["rebase", "--continue"])?;
        assert_eq!(self.setup(&["rev-parse", "main"])?.stdout, resolved);
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    fn commit_options(&self) -> Test {
        use std::os::unix::fs::PermissionsExt;
        self.write("sign", b"#!/bin/sh\ncat >.git/input\nprintf '[GNUPG:] SIG_CREATED D 1 10 00 123 KEY\\n' >&2\nprintf 'signature\\ncontinued\\n'\n")?;
        fs::set_permissions(self.dir.join("sign"), fs::Permissions::from_mode(0o755))?;
        self.setup(&["config", "gpg.program", "./sign"])?;
        for flags in [
            &["--author=Other <other@example.org>", "--date=@1500000000 +0900", "-m", "override"][..],
            &["-C", "HEAD"],
            &["--allow-empty-message", "-m", ""],
            &["-Stest", "-m", "signed"],
        ] {
            let mut args = vec!["commit", "--allow-empty", "-q"];
            args.extend_from_slice(flags);
            self.setup(&args)?;
            let expected = self.setup(&["rev-parse", "HEAD"])?.stdout;
            self.setup(&["reset", "--soft", "HEAD^"])?;
            self.driver(&args)?;
            assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, expected, "{flags:?}");
        }
        Ok(())
    }

    fn sparse_overlay(&self) -> Test {
        for dir in ["in", "out/sub"] {
            fs::create_dir_all(self.dir.join(dir))?;
        }
        self.write("in/a", b"base\n")?;
        self.write("out/sub/new", b"source\n")?;
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "source"])?;
        self.setup(&["rm", "-q", "out/sub/new"])?;
        fs::create_dir_all(self.dir.join("out/sub"))?;
        self.write("out/sub/keep", b"destination\n")?;
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "destination"])?;
        self.setup(&["sparse-checkout", "set", "--sparse-index", "in"])?;
        self.driver(&["restore", "--staged", "--overlay", "--source=HEAD^", "--", "."])?;
        assert!(!self.dir.join("out").exists());
        assert_eq!(self.setup(&["show", ":out/sub/keep"])?.stdout, b"destination\n");
        assert_eq!(self.setup(&["show", ":out/sub/new"])?.stdout, b"source\n");
        self.setup(&["write-tree"])?;
        self.setup(&["fsck", "--strict", "--no-dangling"])?;
        Ok(())
    }

    fn sparse_trees(&self) -> Test {
        for dir in ["in", "out/sub"] {
            fs::create_dir_all(self.dir.join(dir))?;
        }
        for name in ["in/a", "out/b", "out/sub/keep"] {
            self.write(name, b"base\n")?;
        }
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "base"])?;
        self.setup(&["checkout", "-qb", "other"])?;
        self.write("in/new", b"new\n")?;
        self.write("out/new", b"new\n")?;
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "incoming"])?;
        self.setup(&["checkout", "-q", "main"])?;
        self.write("out/b", b"local\n")?;
        self.setup(&["commit", "-qam", "local"])?;
        self.setup(&["sparse-checkout", "set", "--sparse-index", "in"])?;
        self.driver(&["read-tree", "-mu", "HEAD^", "HEAD", "other"])?;
        assert_eq!(fs::read(self.dir.join("in/new"))?, b"new\n");
        assert_eq!(self.setup(&["show", ":out/b"])?.stdout, b"local\n");
        assert_eq!(self.setup(&["show", ":out/new"])?.stdout, b"new\n");
        self.setup(&["fsck", "--strict", "--no-dangling"])?;
        self.setup(&["commit", "-qm", "combined"])?;
        self.driver(&["read-tree", "--prefix=in/sub", "-u", "HEAD:out"])?;
        assert_eq!(fs::read(self.dir.join("in/sub/b"))?, b"local\n");
        assert!(!self.dir.join("out").exists());
        self.setup(&["fsck", "--strict", "--no-dangling"])?;
        Ok(())
    }

    fn sparse_file_overlay(&self) -> Test {
        fs::create_dir_all(self.dir.join("in"))?;
        fs::create_dir_all(self.dir.join("out"))?;
        self.write("in/a", b"base\n")?;
        self.write("out/name", b"file\n")?;
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "file"])?;
        self.setup(&["rm", "-q", "out/name"])?;
        fs::create_dir_all(self.dir.join("out/name"))?;
        self.write("out/name/child", b"child\n")?;
        self.setup(&["add", "."])?;
        self.setup(&["commit", "-qm", "directory"])?;
        self.setup(&["sparse-checkout", "set", "--sparse-index", "in"])?;
        self.driver(&["checkout", "HEAD^", "--", "."])?;
        assert_eq!(fs::read(self.dir.join("out/name"))?, b"file\n");
        self.setup(&["fsck", "--strict", "--no-dangling"])?;
        Ok(())
    }

    fn racy_cache_tree(&self) -> Test {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        self.write("a", b"seed\n")?;
        fs::File::open(self.dir.join("a"))?.set_modified(time)?;
        self.setup(&["add", "a"])?;
        self.setup(&["commit", "-qm", "seed"])?;
        let index = self.dir.join(".git/index");
        let seed = fs::read(&index)?;
        for args in [
            &["add", "-u"][..],
            &["add", "-A"],
            &["stage", "--", "a"],
            &["add", "--refresh", "a"],
            &["update-index", "a"],
            &["status", "--porcelain=v2", "-z"],
        ] {
            let mut expected = Vec::new();
            for driver in [false, true] {
                fs::write(&index, &seed)?;
                fs::File::open(&index)?.set_modified(time)?;
                let out = self.command(driver)?.args(args).output()?;
                assert!(out.status.success(), "{out:?}");
                if driver {
                    assert_eq!(fs::read(&index)?, expected, "{args:?}");
                } else {
                    expected = fs::read(&index)?;
                }
            }
        }
        Ok(())
    }

    fn add_cases(&self) -> Test {
        self.write(".git/index.lock", b"foreign")?;
        self.compare(&["add", "--", "a"])?;
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"foreign");
        fs::remove_file(self.dir.join(".git/index.lock"))?;
        self.write(".gitattributes", b"a filter=test\n")?;
        self.setup(&["config", "filter.test.required", "true"])?;
        self.setup(&[
            "config",
            "filter.test.clean",
            "test -f .git/index.lock && echo yes >>.git/observed && tr a-z A-Z",
        ])?;
        self.write("a", b"changed\n")?;
        self.driver(&["add", "--", "a"])?;
        assert_eq!(fs::read(self.dir.join(".git/observed"))?, b"yes\n");
        assert_eq!(self.setup(&["show", ":a"])?.stdout, b"CHANGED\n");
        self.setup(&[
            "config",
            "filter.test.clean",
            r#"test ! -f .git/index.lock && echo extra >extra && "$FORI_GIT" add b extra && tr a-z A-Z"#,
        ])?;
        self.write("b", b"new")?;
        self.write("a", b"CHANGED\n")?;
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::File::open(self.dir.join("a"))?.set_modified(old)?;
        let status = self.driver(&["status", "--porcelain=v2", "-z"])?;
        assert!(status.stdout.split(|b| *b == 0).any(|line| line == b"? extra"), "{status:?}");
        assert_eq!(self.setup(&["show", ":extra"])?.stdout, b"extra\n");
        assert_eq!(self.setup(&["show", ":b"])?.stdout, b"new");
        fs::remove_file(self.dir.join(".gitattributes"))?;
        self.setup(&["config", "core.trustctime", "false"])?;
        self.setup(&["add", "a"])?;
        self.write("a", b"another\n")?;
        for file in ["a", ".git/index"] {
            fs::File::open(self.dir.join(file))?.set_modified(old)?;
        }
        self.write("b", b"changed b")?;
        self.driver(&["add", "--", "b"])?;
        assert_eq!(self.setup(&["diff", "--name-only"])?.stdout, b"a\n");
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    fn packed_abbreviation(&self) -> Test {
        use std::{io::Write, process::Stdio};
        // The first automatic width transition needs 2^14 packed objects, not a large worktree.
        let mut stream = Vec::new();
        for n in 0..16384u32 {
            stream.extend_from_slice(b"blob\ndata 4\n");
            stream.extend_from_slice(&n.to_be_bytes());
            stream.push(b'\n');
        }
        let mut child = self
            .command(false)?
            .args(["-c", "core.compression=0", "fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("fast-import stdin")?.write_all(&stream)?;
        assert!(child.wait()?.success());
        self.write("bench-input", b"xxxxxxxxxx")?;
        self.setup(&["add", "bench-input"])?;
        self.compare(&["diff", "--cached", "--raw", "-z"])?;
        self.compare(&["rev-parse", "--short", "HEAD"])?;
        // Exercise an ambiguous packed prefix without assuming a hash algorithm.
        let ids = self.setup(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"])?.stdout;
        let mut prefixes = std::collections::BTreeSet::new();
        let prefix = ids
            .split(|&b| b == b'\n')
            .filter_map(|id| id.get(..4))
            .find(|p| !prefixes.insert(*p))
            .ok_or("no ambiguous packed id")?;
        self.compare(&["rev-parse", &format!("--disambiguate={}", std::str::from_utf8(prefix)?)])?;
        Ok(())
    }

    fn replaced_ancestors(&self) -> Test {
        self.write("a", b"two\n")?;
        self.setup(&["commit", "-am", "second"])?;
        self.setup(&["tag", "-a", "tip", "-m", "tag"])?;
        self.setup(&["replace", "HEAD", "HEAD^"])?;
        for spec in ["HEAD^0", "HEAD^1", "HEAD~1", "tip^{}", "tip^{tree}", "HEAD:a"] {
            self.compare(&["rev-parse", "--verify", spec])?;
        }
        self.compare(&["--no-replace-objects", "rev-parse", "--verify", "HEAD^"])?;
        self.setup(&["replace", "-d", "HEAD"])?;
        self.setup(&["replace", "HEAD^", "HEAD"])?;
        self.compare(&["rev-parse", "HEAD~7"])?;
        Ok(())
    }

    fn read_commands(&self) -> Test {
        self.compare(&["rev-parse", "HEAD:./a", "HEAD", ":a", ":0:./a"])?;
        fs::create_dir(self.dir.join("inside"))?;
        self.compare(&["-C", "inside", "rev-parse", "HEAD:../a", ":../a", ":0:../a"])?;
        self.compare(&["rev-parse", "--verify", "HEAD:../a"])?;
        self.setup(&["tag", "main"])?;
        for spec in ["HEAD", "HEAD:a", "HEAD:a/", "HEAD@{0}", "HEAD~0", "HEAD^"] {
            self.compare(&["rev-parse", "--verify", spec])?;
        }
        self.compare(&["rev-parse", "--abbrev-ref", "HEAD"])?;
        self.compare(&["rev-parse", "--short", "HEAD"])?;
        self.compare(&["rev-parse", "--git-dir", "--show-toplevel", "--is-inside-work-tree"])?;
        self.write("a", b"two\n")?;
        self.write("odd\nname", b"untracked")?;
        self.write(".git/index.lock", b"not ours")?;
        for version in ["--porcelain=v2", "--porcelain"] {
            self.compare(&["status", version, "--branch", "-z"])?;
        }
        assert_eq!(fs::read(self.dir.join(".git/index.lock"))?, b"not ours");
        fs::remove_file(self.dir.join(".git/index.lock"))?;
        self.setup(&["add", "a"])?;
        for format in ["--no-abbrev", "--name-only", "--name-status", "--quiet", "--exit-code"] {
            self.compare(&["diff", "--cached", "--raw", "-z", format])?;
        }
        self.compare(&["--no-optional-locks", "status", "--porcelain=v2", "--untracked-files=no"])?;
        Ok(())
    }
}
