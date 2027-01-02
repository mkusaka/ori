use super::{Fixture, Test, fs};
use std::os::unix::fs::symlink;

impl Fixture {
    pub(super) fn prune_rechecks_late_candidate_changes(&self) -> Test {
        self.write("unreachable", b"kept after candidate inventory\n")?;
        let id = String::from_utf8(self.setup(&["hash-object", "-w", "unreachable"])?.stdout)?;
        let id = id.trim();
        let object = format!(".git/objects/{}/{}", &id[..2], &id[2..]);
        let marker = format!("{object}.keep");
        self.setup(&["config", "gc.recentObjectsHook", &format!(": > {marker}")])?;
        self.driver(&["prune", "--expire=now"])?;
        assert!(self.dir.join(&object).is_file());
        fs::remove_file(self.dir.join(marker))?;
        self.setup(&["update-index", "--add", "--cacheinfo", &format!("100644,{id},orphan")])?;
        let tree = String::from_utf8(self.setup(&["write-tree"])?.stdout)?;
        let tree = tree.trim();
        self.setup(&["update-index", "--force-remove", "orphan"])?;
        let parent = format!(".git/objects/{}/{}", &tree[..2], &tree[2..]);
        self.setup(&["config", "gc.recentObjectsHook", &format!("touch -t 200001020000 {parent}")])?;
        self.driver(&["prune", "--expire=now"])?;
        assert!(self.dir.join(&parent).is_file());
        assert!(self.dir.join(&object).is_file());
        self.setup(&["config", "--unset", "gc.recentObjectsHook"])?;
        self.driver(&["prune", "--expire=now"])?;
        assert!(!self.dir.join(object).exists());
        assert!(!self.dir.join(parent).exists());
        Ok(())
    }

    /// A tree with conflicting edge types must not authorize deletion.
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
        for args in [["prune", "--expire=now"], ["repack", "-ad"], ["gc", "--prune=now"]] {
            let result = self.command(true)?.args(args).output()?;
            assert!(!result.status.success(), "{args:?} accepted a tree declared as a blob");
            self.setup(&["cat-file", "-e", &blob])?;
        }
        Ok(())
    }

    pub(super) fn prune_validates_links_but_not_reachable_blob_bodies(&self) -> Test {
        let id = |args: &[&str]| -> Test<String> { Ok(String::from_utf8(self.setup(args)?.stdout)?.trim().into()) };
        self.setup(&["repack", "-ad"])?;
        let pack_dir = self.dir.join(".git/objects/pack");
        let pack_names = || -> Test<Vec<_>> {
            let mut names =
                fs::read_dir(&pack_dir)?.map(|entry| entry.map(|e| e.file_name())).collect::<Result<Vec<_>, _>>()?;
            names.sort();
            Ok(names)
        };
        let before = pack_names()?;
        self.write("root", &b"reachable leaf with a readable header\n".repeat(80))?;
        self.write("victim", b"otherwise unreachable\n")?;
        let root = id(&["hash-object", "-w", "root"])?;
        let victim = id(&["hash-object", "-w", "victim"])?;
        self.setup(&["update-index", "--add", "--cacheinfo", &format!("100644,{root},root")])?;
        let tree = id(&["write-tree"])?;
        let commit = id(&["commit-tree", &tree, "-m", "retained chain"])?;
        self.setup(&["tag", "-am", "retained chain", "guard", &commit])?;
        let tag = id(&["rev-parse", "refs/tags/guard"])?;
        let loose = |id: &str| self.dir.join(".git/objects").join(&id[..2]).join(&id[2..]);
        let replace = |path: &std::path::Path, bytes: &[u8]| -> Test {
            if path.exists() {
                fs::remove_file(path)?;
            }
            fs::write(path, bytes)?;
            Ok(())
        };
        for (object, missing) in [(&tag, false), (&commit, false), (&tree, false), (&root, true)] {
            let path = loose(object);
            let clean = fs::read(&path)?;
            let mut damaged = clean.clone();
            *damaged.last_mut().ok_or("empty object file")? ^= 1;
            if missing {
                fs::remove_file(&path)?;
            } else {
                replace(&path, &damaged)?;
            }
            for args in [["prune", "--expire=now"], ["repack", "-ad"], ["gc", "--prune=now"]] {
                let result = self.command(true)?.args(args).output()?;
                assert!(!result.status.success(), "{args:?} accepted damaged or missing {object}");
                assert!(loose(&victim).is_file());
                assert_eq!(pack_names()?, before);
            }
            replace(&path, &clean)?;
        }
        let path = loose(&root);
        let clean = fs::read(&path)?;
        let mut damaged = clean.clone();
        *damaged.last_mut().ok_or("empty object file")? ^= 1;
        replace(&path, &damaged)?;
        let result = self.command(true)?.args(["prune", "--expire=now"]).output()?;
        assert!(result.status.success() && result.stderr.is_empty(), "{result:?}");
        assert_eq!(fs::read(&path)?, damaged);
        assert!(!loose(&victim).exists());
        replace(&path, &clean)?;
        self.setup(&["hash-object", "-w", "victim"])?;
        self.setup(&["config", "gc.recentObjectsHook", &format!("printf '%s\\n' {victim}")])?;
        self.driver(&["repack", "-ad"])?;
        if loose(&victim).exists() {
            fs::remove_file(loose(&victim))?;
        }
        self.setup(&["cat-file", "-e", &victim])?;
        Ok(())
    }

    pub(super) fn prune_packed_checks_only_the_replacement(&self) -> Test {
        let objects = self.dir.join(".git/objects");
        let packed = |name, data| -> Test<String> {
            self.write(name, data)?;
            let id = String::from_utf8(self.setup(&["hash-object", "-w", name])?.stdout)?.trim().to_owned();
            self.setup(&["update-ref", &format!("refs/tags/{name}"), &id])?;
            Ok(id)
        };
        let good = packed("good", b"good copy")?;
        let bad = packed("bad", b"damaged copy")?;
        let loose = |id: &str| objects.join(&id[..2]).join(&id[2..]);
        let pack = self.setup(&["pack-objects", "--all", "--window=0", ".git/objects/pack/pack"])?;
        let digest = String::from_utf8(pack.stdout)?;
        let idx = format!(".git/objects/pack/pack-{}.idx", digest.trim());
        let rows = String::from_utf8(self.setup(&["verify-pack", "-v", &idx])?.stdout)?;
        let offset: usize = rows
            .lines()
            .find(|line| line.starts_with(&bad))
            .and_then(|line| line.split_whitespace().nth(4))
            .ok_or("no offset for damaged object")?
            .parse()?;
        let path = self.dir.join(idx).with_extension("pack");
        let mut bytes = fs::read(&path)?;
        *bytes.get_mut(offset).ok_or("invalid pack offset")? = 0;
        fs::remove_file(&path)?;
        fs::write(&path, bytes)?;
        let saved = fs::read(loose(&bad))?;
        fs::remove_file(loose(&bad))?;
        fs::File::open(loose(&good))?.set_modified(std::time::UNIX_EPOCH)?;
        self.driver(&["prune-packed"])?;
        assert!(!loose(&good).exists());
        let path = loose(&bad);
        fs::create_dir_all(path.parent().ok_or("missing fanout")?)?;
        fs::write(&path, &saved)?;
        assert!(!self.command(true)?.arg("prune-packed").output()?.status.success());
        assert_eq!(fs::read(path)?, saved);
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
