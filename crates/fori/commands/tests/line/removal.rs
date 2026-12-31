use super::{Fixture, Test, fs};
use std::os::unix::fs::symlink;

impl Fixture {
    /// One tree names another both as a blob and as a tree. Whatever prune
    /// makes of that, the objects inside must survive.
    pub(super) fn prune_blob_mode_tree(&self) -> Test {
        let id = |args: &[&str]| -> Test<String> { Ok(String::from_utf8(self.setup(args)?.stdout)?.trim().into()) };
        self.write("inner", b"only inside the tree\n")?;
        let blob = id(&["hash-object", "-w", "inner"])?;
        self.setup(&["update-index", "--add", "--cacheinfo", &format!("100644,{blob},d/x")])?;
        let tree = id(&["write-tree", "--prefix=d/"])?;
        self.setup(&["update-index", "--force-remove", "d/x"])?;
        let raw = (0..tree.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&tree[at..at + 2], 16))
            .collect::<Result<Vec<_>, _>>()?;
        self.write("outer", &[b"40000 a\0", &raw[..], b"100644 b\0", &raw[..]].concat())?;
        let outer = id(&["hash-object", "-t", "tree", "--literally", "-w", "outer"])?;
        let commit = id(&["commit-tree", &outer, "-m", "mixed modes"])?;
        self.setup(&["update-ref", "refs/heads/mixed", &commit])?;
        self.command(true)?.args(["prune", "--expire=now"]).output()?;
        self.setup(&["cat-file", "-e", &blob])?;
        Ok(())
    }

    pub(super) fn nested_clean(&self) -> Test {
        self.setup(&["init", "-q", "nested"])?;
        self.write("nested/item", b"child\n")?;
        symlink("../.git", self.dir.join("nested/link"))?;
        self.write(".git/canary", b"superproject\n")?;
        self.write("ordinary", b"before\n")?;
        self.compare(&["clean", "-ndff"])?;
        self.write("nested/.git/index.lock", b"foreign")?;
        let out = self.command(true)?.args(["clean", "-ffd"]).output()?;
        assert!(!out.status.success());
        assert_eq!(fs::read(self.dir.join("ordinary"))?, b"before\n");
        assert_eq!(fs::read(self.dir.join("nested/.git/index.lock"))?, b"foreign");
        fs::remove_file(self.dir.join("nested/.git/index.lock"))?;
        self.driver(&["clean", "-fd"])?;
        assert!(self.dir.join("nested/item").is_file());
        self.driver(&["clean", "-ffd"])?;
        assert!(!self.dir.join("nested").exists());
        assert_eq!(fs::read(self.dir.join(".git/canary"))?, b"superproject\n");
        fs::create_dir_all(self.dir.join("damaged/.git/objects"))?;
        self.write("damaged/.git/HEAD", b"not a ref\n")?;
        self.write("damaged/.git/objects/keep", b"payload")?;
        self.driver(&["clean", "-fd"])?;
        assert_eq!(fs::read(self.dir.join("damaged/.git/objects/keep"))?, b"payload");
        self.setup(&["fsck", "--full"])?;
        Ok(())
    }

    pub(super) fn remove_gitlink(&self) -> Test {
        let oid = String::from_utf8(self.setup(&["rev-parse", "HEAD"])?.stdout)?;
        self.setup(&["update-index", "--add", "--cacheinfo", "160000", oid.trim(), "sub"])?;
        fs::create_dir(self.dir.join("sub"))?;
        let original = b"[submodule \"child\"]\n\tpath = sub\n\turl = ./child\n";
        self.write(".gitmodules", original)?;
        self.setup(&["add", ".gitmodules"])?;
        self.setup(&["commit", "-qm", "register"])?;
        let index = fs::read(self.dir.join(".git/index"))?;
        self.driver(&["rm", "-n", "sub"])?;
        self.write(".gitmodules.lock", b"foreign")?;
        assert!(!self.command(true)?.args(["rm", "sub"]).output()?.status.success());
        assert_eq!(fs::read(self.dir.join(".gitmodules.lock"))?, b"foreign");
        fs::remove_file(self.dir.join(".gitmodules.lock"))?;
        self.write("sub/untracked", b"child")?;
        assert!(!self.command(true)?.args(["rm", "-f", "sub"]).output()?.status.success());
        assert_eq!(fs::read(self.dir.join("sub/untracked"))?, b"child");
        fs::remove_file(self.dir.join("sub/untracked"))?;
        assert_eq!(fs::read(self.dir.join(".git/index"))?, index);
        assert_eq!(fs::read(self.dir.join(".gitmodules"))?, original);
        self.driver(&["rm", "sub"])?;
        assert!(!self.dir.join("sub").exists());
        assert!(fs::read(self.dir.join(".gitmodules"))?.is_empty());
        assert!(self.setup(&["show", ":.gitmodules"])?.stdout.is_empty());
        assert_eq!(self.setup(&["status", "--porcelain", "-uno"])?.stdout, b"M  .gitmodules\nD  sub\n");
        self.setup(&["fsck", "--full"])?;

        // Force does not prove ownership of an embedded or stranded child repository.
        self.setup(&["worktree", "add", "-q", "--detach", "linked"])?;
        self.setup(&["init", "-q", "linked/sub"])?;
        self.write("linked/sub/valuable", b"keep")?;
        let remove = ["worktree", "remove", "--force", "linked"];
        assert!(!self.command(true)?.args(remove).output()?.status.success());
        assert_eq!(fs::read(self.dir.join("linked/sub/valuable"))?, b"keep");
        fs::rename(self.dir.join("linked"), self.dir.join("gone"))?;
        self.write(".git/worktrees/stray", b"keep")?;
        fs::create_dir(self.dir.join(".git/worktrees/no-link"))?;
        self.setup(&["worktree", "add", "-q", "--detach", "other"])?;
        let backlink = fs::read(self.dir.join(".git/worktrees/linked/gitdir"))?;
        fs::copy(self.dir.join(".git/worktrees/other/gitdir"), self.dir.join(".git/worktrees/linked/gitdir"))?;
        let out = self.driver(&["worktree", "prune", "--verbose"])?;
        let reasons = String::from_utf8(out.stderr)?;
        for reason in ["stray: not a valid directory", "no-link: gitdir file does not exist", "linked: duplicate entry"]
        {
            assert!(reasons.contains(reason), "{reasons}");
        }
        assert_eq!(fs::read(self.dir.join(".git/worktrees/stray"))?, b"keep");
        assert!(self.dir.join(".git/worktrees/no-link").is_dir());
        self.write(".git/worktrees/linked/gitdir", &backlink)?;
        let retained = ".git/worktrees/linked/modules/child";
        fs::create_dir_all(self.dir.join(retained))?;
        self.write(&format!("{retained}/valuable"), b"keep")?;
        assert!(!self.command(true)?.args(remove).output()?.status.success());
        self.driver(&["worktree", "prune", "--expire", "now"])?;
        assert_eq!(fs::read(self.dir.join(retained).join("valuable"))?, b"keep");
        Ok(())
    }
}
