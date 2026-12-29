#![forbid(unsafe_code)]
use super::{Fixture, Test};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
};

impl Fixture {
    pub(super) fn install(&self, name: &str, body: &str) -> Test {
        let file = format!(".git/hooks/{name}");
        self.write(&file, format!("#!/bin/sh\nset -eu\n{body}\n").as_bytes())?;
        fs::set_permissions(self.dir.join(file), fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    pub(super) fn worktree_edits(&self) -> Test {
        self.write("a", b"unstaged\n")?;
        let original = fs::read(self.dir.join(".git/index"))?;
        for dest in ["missing/", "missing//"] {
            let out = self.command(true)?.args(["mv", "a", dest]).output()?;
            assert_eq!(out.status.code(), Some(128));
            assert!(!self.dir.join("missing").exists());
            assert!(self.dir.join("a").is_file());
            assert_eq!(fs::read(self.dir.join(".git/index"))?, original);
        }
        self.compare(&["mv", "-n", "a", "b"])?;
        self.driver(&["mv", "a", "b"])?;
        assert_eq!(self.setup(&["show", ":b"])?.stdout, b"one\n");
        assert_eq!(fs::read(self.dir.join("b"))?, b"unstaged\n");
        self.write("loose", b"untracked")?;
        self.write("remove.tmp", b"untracked")?;
        self.compare(&["clean", "-n", "*.tmp"])?;
        self.compare(&["clean", "-nx", "-e", "loose"])?;
        self.driver(&["clean", "-fx", "-e", "loose"])?;
        assert!(self.dir.join("loose").is_file());
        assert!(!self.dir.join("remove.tmp").exists());
        self.compare(&["clean", "-n"])?;
        self.driver(&["clean", "-f"])?;
        assert!(!self.dir.join("loose").exists());
        fs::create_dir_all(self.dir.join("empty/empty"))?;
        self.compare(&["clean", "-ndx"])?;
        assert!(self.dir.join("empty/empty").is_dir());
        let clean = self.driver(&["clean", "-fdx"])?;
        assert_eq!(clean.stdout, b"Removing empty/\n");
        assert!(!self.dir.join("empty").exists());
        // -C changes the selection root but must not let clean remove
        // the caller's directory or its otherwise empty ancestors.
        let cwd = self.dir.join("parent/cwd");
        fs::create_dir_all(&cwd)?;
        self.write("parent/cwd/untracked", b"data")?;
        let clean = self.command(true)?.current_dir(&cwd).args(["-C", "../..", "clean", "-fd", "."]).output()?;
        assert!(clean.status.success(), "{clean:?}");
        assert!(clean.stdout.starts_with(b"Refusing to remove current working directory\n"));
        assert!(cwd.is_dir());
        assert!(!cwd.join("untracked").exists());
        assert!(self.dir.join("b").exists());
        self.write("replaced", b"tracked")?;
        self.setup(&["add", "replaced"])?;
        fs::remove_file(self.dir.join("replaced"))?;
        fs::create_dir(self.dir.join("replaced"))?;
        self.write("replaced/file", b"preserve")?;
        self.compare(&["rm", "replaced"])?;
        assert_eq!(fs::read(self.dir.join("replaced/file"))?, b"preserve");
        self.setup(&["rev-parse", "--verify", ":replaced"])?;
        self.setup(&["rm", "--cached", "-f", "replaced"])?;
        self.install("post-index-change", r#"test ! -e .git/index.lock && test ! -e b && test -z "$("$FORI_GIT" ls-files)" && echo ok >.git/rm-order"#)?;
        self.driver(&["rm", "-f", "b"])?;
        assert_eq!(fs::read(self.dir.join(".git/rm-order"))?, b"ok\n");
        Ok(())
    }

    pub(super) fn hooks(&self) -> Test {
        self.install(
            "pre-commit",
            r#"test "$GIT_EDITOR" = :
case "$GIT_INDEX_FILE" in
    *.lock) test -f .git/index.lock ;;
    .git/index) test ! -e .git/index.lock ;;
    *) exit 2 ;;
esac
printf '%s' "$GIT_INDEX_FILE" >extra
"$FORI_GIT" add -- extra"#,
        )?;
        self.driver(&["commit", "-qm", "staged"])?;
        assert_eq!(self.setup(&["show", "HEAD:extra"])?.stdout, b".git/index");
        self.write("a", b"all\n")?;
        self.driver(&["commit", "-aqm", "all"])?;
        assert!(self.setup(&["show", "HEAD:extra"])?.stdout.ends_with(b"/.git/index.lock"));
        assert_eq!(self.setup(&["show", "HEAD:a"])?.stdout, b"all\n");
        assert_eq!(self.setup(&["diff", "--cached", "--name-only"])?.stdout, b"");
        fs::remove_file(self.dir.join(".git/hooks/pre-commit"))?;
        // Summary bytes must follow the hook's final object, not the
        // pre-hook content staged for the same path by -a.
        self.write("a", b"all\ncached\n")?;
        self.install("pre-commit", r#"printf 'all\nreplacement\nlines\n' >a && "$FORI_GIT" add a"#)?;
        let result = self.driver(&["commit", "-am", "hook summary"])?;
        assert!(result.stdout.ends_with(b" 1 file changed, 2 insertions(+)\n"), "{result:?}");
        fs::remove_file(self.dir.join(".git/hooks/pre-commit"))?;
        self.install(
            "reference-transaction",
            r#"echo "$1" >>.git/phases
cat >/dev/null
test "$1" != prepared"#,
        )?;
        let before = self.setup(&["rev-parse", "HEAD"])?.stdout;
        let index = fs::read(self.dir.join(".git/index"))?;
        self.write("a", b"refused\n")?;
        let refused = self.command(true)?.args(["commit", "-am", "refused"]).output()?;
        assert_eq!(refused.status.code(), Some(128), "{refused:?}");
        assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, before);
        assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
        assert_eq!(fs::read(self.dir.join(".git/phases"))?, b"preparing\nprepared\naborted\n");
        assert!(!self.dir.join(".git/index.lock").exists());
        fs::remove_file(self.dir.join(".git/hooks/reference-transaction"))?;
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    pub(super) fn changed_file(&self) -> Test {
        // The scan pins both stats before the filter on a replaces b. Never attach
        // b's original stat to bytes read from its replacement.
        self.write(".gitattributes", b"a filter=replace\n")?;
        self.setup(&["config", "filter.replace.clean", "echo replacement >new-b && mv new-b b && cat"])?;
        self.write("a", b"modified after commit")?;
        self.write("b", b"before replacement")?;
        self.driver(&["add", "a", "b"])?;
        assert_eq!(self.setup(&["show", ":b"])?.stdout, b"replacement\n");
        assert_eq!(self.setup(&["diff", "--name-only", "--", "b"])?.stdout, b"");
        self.setup(&[
            "config",
            "filter.replace.clean",
            "echo replacement >new-b && chmod +x new-b && mv new-b b && cat",
        ])?;
        self.write("a", b"second replacement")?;
        self.write("b", b"before mode change")?;
        let index = fs::read(self.dir.join(".git/index"))?;
        self.setup(&["add", "a", "b"])?;
        let expected = self.setup(&["ls-files", "--stage", "--", "b"])?.stdout;
        assert!(expected.starts_with(b"100755 "));
        self.write(".git/index", &index)?;
        fs::remove_file(self.dir.join("b"))?;
        self.write("b", b"before mode change")?;
        self.driver(&["add", "a", "b"])?;
        assert_eq!(fs::read(self.dir.join("b"))?, b"replacement\n");
        assert_eq!(self.setup(&["ls-files", "--stage", "--", "b"])?.stdout, expected);
        assert!(self.setup(&["diff", "--name-only", "--", "b"])?.stdout.is_empty());
        assert!(!self.dir.join(".git/index.lock").exists());
        fs::remove_file(self.dir.join(".gitattributes"))?;
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    pub(super) fn kill(&self) -> Test {
        self.install(
            "pre-commit",
            r#"test -s .git/index.lock
kill -KILL "$PPID""#,
        )?;
        let before = self.setup(&["rev-parse", "HEAD"])?.stdout;
        let index = fs::read(self.dir.join(".git/index"))?;
        let output = self.command(true)?.args(["commit", "-am", "interrupted"]).output()?;
        assert_eq!(output.status.signal(), Some(9), "{output:?}");
        assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
        assert_eq!(self.setup(&["rev-parse", "HEAD"])?.stdout, before);
        self.setup(&["fsck", "--full"])?;
        self.setup(&["ls-files", "--stage"])?;
        let stale = self.dir.join(".git/index.lock");
        let candidate = fs::read(&stale)?;
        let result = self.command(true)?.args(["add", "a"]).output()?;
        assert_eq!(result.status.code(), Some(128));
        assert_eq!(fs::read(&stale)?, candidate);
        fs::remove_file(stale)?;
        fs::remove_file(self.dir.join(".git/hooks/pre-commit"))?;
        self.setup(&["add", "a"])?;
        self.setup(&["commit", "-qm", "recovery"])?;
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }
}
