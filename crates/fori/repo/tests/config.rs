#![forbid(unsafe_code)]
use fori_repo::{Repository, Scope};
use std::{env, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};
#[test]
fn plain_values_borrow_the_input() {
    let input = b"[demo]\nv = plain # comment\n";
    let mut seen = false;
    fori_repo::parse(input, |key, value| {
        assert_eq!(key, b"demo.v");
        let value = value.unwrap();
        assert_eq!(value, b"plain");
        assert!(input.as_ptr_range().contains(&value.as_ptr()));
        seen = true;
        Ok(())
    })
    .unwrap();
    assert!(seen);
}

fn git() -> Command {
    Command::new(
        env::var_os("FORI_GIT")
            .map(Into::into)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")),
    )
}
#[test]
fn list() {
    if env::var_os("FORI_LIST_CHILD").is_some() {
        let cwd = env::current_dir().unwrap();
        let arg = "demo.v=last";
        let result =
            git().args(["-c", arg, "config", "--list", "-z", "--show-origin", "--show-scope"]).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let standalone = fori_repo::Config::standalone(&cwd, &[arg.into()]).unwrap();
        assert_eq!(
            standalone.all("demo.v").flatten().collect::<Vec<_>>(),
            [b"system".as_slice(), b"xdg", b"global", b"count", b"old", b"new", b"last"]
        );
        assert!(standalone.entries().all(|(src, _, _)| !matches!(src.scope, Scope::Local | Scope::Worktree)));
        let repo = Repository::discover(&cwd, &[arg.into()]).unwrap();
        let mut out = Vec::new();
        for (src, key, v) in repo.config.entries() {
            out.extend_from_slice(match src.scope {
                Scope::Local => b"local".as_slice(),
                Scope::Command => b"command",
                Scope::Worktree => b"worktree",
                Scope::System => b"system",
                Scope::Global => b"global",
            });
            out.push(0);
            if let Some(p) = &src.file {
                out.extend_from_slice(b"file:");
                let origin = if matches!(src.scope, Scope::Local | Scope::Worktree) {
                    p.strip_prefix(&cwd).unwrap_or(p)
                } else {
                    p
                };
                out.extend_from_slice(origin.as_os_str().as_bytes())
            } else {
                out.extend_from_slice(b"command line:")
            }
            out.push(0);
            out.extend_from_slice(key);
            if let Some(value) = v {
                out.push(b'\n');
                out.extend_from_slice(value)
            }
            out.push(0)
        }
        assert_eq!(out, result.stdout);
        assert_eq!(
            repo.config.all("DEMO.v").flatten().collect::<Vec<_>>(),
            [
                b"system".as_slice(),
                b"xdg",
                b"global",
                b"included",
                b"before",
                b"tree",
                b"count",
                b"old",
                b"new",
                b"last"
            ]
        );
        assert_eq!(repo.config.get("Demo.V"), Some(b"last".as_slice()));
        assert_eq!(repo.config.integer("demo.size", 0).unwrap(), -2 * 1024 * 1024);
        assert!(repo.config.boolean("demo.flag", false).unwrap());
        assert!(!repo.config.boolean("demo.empty", true).unwrap());
        assert_eq!(repo.config.path("demo.path").unwrap(), Some(cwd.join("folder")));
        for path in ["~", "~//sub", "~root/.config", "~fori-no-such-user/test"] {
            let setting = format!("demo.path={path}");
            let result = git().args(["-c", &setting, "config", "--path", "demo.path"]).output().unwrap();
            let repo = Repository::discover(&cwd, &[setting.into()]).unwrap();
            let actual = repo.config.path("demo.path");
            assert_eq!(actual.is_ok(), result.status.success(), "{path}");
            if let Ok(Some(value)) = actual {
                assert_eq!(value.as_os_str().as_bytes(), result.stdout.trim_ascii_end())
            }
        }
        fs::write(".git/more", b"[remote \"bad\"]\nurl=bad\n").unwrap();
        assert!(Repository::discover(&cwd, &[]).is_err());
        assert!(!git().args(["config", "--list"]).output().unwrap().status.success());
        return;
    }
    let root = env::temp_dir().join(format!("fori-list-[{}]", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let init = git()
        .env_clear()
        .env("HOME", &root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(&root)
        .args(["init", "-q", "-b", "main"])
        .status()
        .expect("set FORI_GIT to upstream git");
    assert!(init.success());
    fs::write(
        root.join(".git/config"),
        br#"[core]
 repositoryFormatVersion = 1
[extensions]
 worktreeConfig
[demo]
 flag
 empty =
 v = before
[include]
 path = more
[includeIf "gitdir:**/.git"]
 path = more
[includeIf "gitdir/i:**/.GIT"]
 path = more
[includeIf "gitdir:alias/"]
 path = more
[includeIf "gitdir/i:ALIAS/"]
 path = more
[includeIf "onbranch:ma*"]
 path = more
[includeIf "hasconfig:remote.*.url:https://example.org/**"]
 path = more
[remote "Origin"]
 url = https://example.org/a/b
"#,
    )
    .unwrap();
    fs::write(root.join(".git/more"), b"[Demo \"Case\"]\r\n V = a  b \"#;\" \\n \\t \\b \\\n continued ; comment\n")
        .unwrap();
    fs::write(root.join(".git/config.worktree"), b"[demo]\nv=tree\n").unwrap();
    fs::create_dir_all(root.join("xdg/git")).unwrap();
    fs::write(root.join("system"), b"[demo]\nv=system\nsize=-2M\n").unwrap();
    fs::write(root.join("xdg/git/config"), b"[demo]\nv=xdg\npath=~/folder\n").unwrap();
    fs::write(root.join(".gitconfig"), b"[demo]\nv=global\n[includeIf \"gitdir:./.git\"]\npath=~/extra\n").unwrap();
    fs::write(root.join("extra"), b"[demo]\nv=included\n").unwrap();
    std::os::unix::fs::symlink(".", root.join("alias")).unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .env_clear()
        .current_dir(&root)
        .env("PWD", root.join("alias"))
        .env("HOME", &root)
        .env("GIT_CONFIG_NOSYSTEM", "0")
        .env("GIT_CONFIG_SYSTEM", root.join("system"))
        .env("XDG_CONFIG_HOME", root.join("xdg"))
        .env("FORI_GIT", git().get_program())
        .env("FORI_LIST_CHILD", "1")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "demo.v")
        .env("GIT_CONFIG_VALUE_0", "count")
        .env("GIT_CONFIG_PARAMETERS", "'demo.v=old' 'demo.v'='new'")
        .args(["--exact", "list"])
        .status()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(status.success())
}
