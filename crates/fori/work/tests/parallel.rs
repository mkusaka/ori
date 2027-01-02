#![forbid(unsafe_code)]
use fori_core::Sha1;
use fori_index::{Index, StatData};
use fori_repo::Repository;
use fori_work::{Untracked, scan};
use std::{env, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};
#[test]
fn ranges() {
    if env::var_os("FORI_RANGES_CHILD").is_some() {
        let mut repo = Repository::discover(Path::new("."), &[]).unwrap();
        let index = Index::<Sha1>::parse(fs::read(".git/index").unwrap()).unwrap();
        let mode = if env::var_os("FORI_RANGES_TRACKED").is_some() { Untracked::No } else { Untracked::All };
        let out = scan(&repo, &index, mode).unwrap();
        assert_eq!(out.tracked.len(), index.len());
        assert!(out.tracked.iter().all(Option::is_some));
        let main = repo.layout.git_dir.clone();
        repo.layout.git_dir = main.join("worktrees/linked");
        let linked = scan(&repo, &index, mode).unwrap();
        assert_eq!(out.tracked, linked.tracked);
        assert!(out.untracked.iter().eq(linked.untracked.iter()));
        repo.layout.git_dir = main;
        if env::var_os("FORI_RANGES_VERIFY").is_some() {
            use fori_work::{Observation, Selection, scan_pages};
            let image =
                fori_index::Image::<Sha1>::open(fs::read(".git/index").unwrap(), Default::default(), false).unwrap();
            let mut expected = out.untracked.iter();
            let mut n = 0;
            scan_pages(&repo, &image, Selection::All(mode), |page| {
                for (slot, observed) in page.tracked() {
                    assert_eq!(slot.index(), n);
                    assert_eq!(observed, Observation::Present(out.tracked[n].unwrap()));
                    n += 1;
                }
                for p in page.untracked() {
                    assert_eq!(Some(p), expected.next());
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(n, image.len());
            assert!(expected.next().is_none());
            let mut selected = image.slots().step_by(47).collect::<Vec<_>>();
            let mut seen = Vec::new();
            scan_pages(&repo, &image, Selection::Slots(&selected), |page| {
                for (slot, observed) in page.tracked() {
                    assert_eq!(observed, Observation::Present(out.tracked[slot.index()].unwrap()));
                    seen.push(slot)
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(seen, selected);
            let prefixes = [b"root/m/d09".to_vec(), b"root/a.c".to_vec()];
            let plan = fori_work::ScanPlan::literals(&repo, &image, &prefixes).unwrap();
            let scope = plan.scope();
            assert!(scope.active());
            let scoped = fori_work::scan_scoped(&repo, &index, mode, scope).unwrap();
            for (slot, observed) in image.slots().zip(&scoped.tracked) {
                let path = image.path(slot).unwrap();
                let expected = if path == b"root/a.c" || path.starts_with(b"root/m/d09/") {
                    out.tracked[slot.index()]
                } else {
                    None
                };
                assert_eq!(*observed, expected, "{}", String::from_utf8_lossy(path));
            }
            assert!(scoped.untracked.iter().eq(out.untracked.iter().filter(|p| p.starts_with(b"root/m/d09/"))));
            let listing = fori_work::scan_scoped(&repo, &index, mode, scope.untracked_only()).unwrap();
            assert_eq!(listing.tracked, out.tracked);
            assert!(listing.untracked.iter().eq(scoped.untracked.iter()));
            let other =
                fori_index::Image::<Sha1>::open(image.original_bytes().to_vec(), Default::default(), false).unwrap();
            let foreign = [other.slot(0).unwrap()];
            assert!(scan_pages(&repo, &image, Selection::Slots(&foreign), |_| unreachable!()).is_err());
            selected.reverse();
            assert!(scan_pages(&repo, &image, Selection::Slots(&selected), |_| unreachable!()).is_err());
            let mut cursor = index.cursor();
            for item in out.tracked {
                let name = cursor.advance().unwrap().unwrap().path;
                let file = Path::new(std::ffi::OsStr::from_bytes(name));
                let stat = fs::symlink_metadata(file).unwrap();
                assert_eq!(item.unwrap().stat, StatData::from(&stat))
            }
            if mode == Untracked::All {
                let listing = fori_work::scan_listing(
                    &repo,
                    &image,
                    fori_repo::Ignore::open(&repo).unwrap(),
                    true,
                    fori_work::Listing::default(),
                )
                .unwrap();
                assert!(listing.tracked.is_empty());
                assert!(listing.untracked.iter().eq(out.untracked.iter()));
                assert_eq!(
                    out.untracked.iter().collect::<Vec<_>>(),
                    [b"root/m/d09/untracked".as_slice(), b"root/z/d02/untracked"]
                )
            }
            assert!(fori_core::file_threads(index.len()) > 1);
            fs::rename("root/z", ".git/hidden").unwrap();
            std::os::unix::fs::symlink("../.git/hidden", "root/z").unwrap();
            let replaced = scan(&repo, &index, mode).unwrap();
            let mut cursor = index.cursor();
            let mut missing = 0;
            for observed in replaced.tracked {
                missing += usize::from(observed.is_none());
                let path = cursor.advance().unwrap().unwrap().path;
                assert_eq!(observed.is_none(), path.starts_with(b"root/z/"));
            }
            assert!(!replaced.untracked.iter().any(|path| path.starts_with(b"root/z/")));
            assert_eq!(missing, 64 + 11 * 24 + 1);
            eprintln!(
                "{mode:?}: {} workers, {} slots, leading symlink: {missing} missing, no descendants listed",
                fori_core::file_threads(index.len()),
                index.len()
            );
            fs::remove_file("root/z").unwrap();
            fs::rename(".git/hidden", "root/z").unwrap();
        }
        return;
    }
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let tmp = env::temp_dir().join(format!("fori-ranges-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let isolate = |cmd: &mut Command| {
        cmd.current_dir(&tmp)
            .env_clear()
            .env("HOME", &tmp)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
    };
    let run = |args: &[&str]| {
        let mut cmd = Command::new(&git);
        isolate(&mut cmd);
        assert!(cmd.args(args).status().expect("set FORI_GIT to upstream git").success())
    };
    run(&["init", "-q"]);
    run(&["config", "core.ignoreCase", "false"]);
    fs::write(tmp.join(".gitignore"), b"*.log\n").unwrap();
    for branch in ["a", "b", "m", "z"] {
        for n in 0..12 {
            let dir = tmp.join(format!("root/{branch}/d{n:02}"));
            fs::create_dir_all(&dir).unwrap();
            for k in 0..if n == 0 { 64 } else { 24 } {
                fs::write(dir.join(format!("file{k}")), []).unwrap()
            }
            fs::write(dir.join("junk.log"), []).unwrap()
        }
    }
    fs::write(tmp.join("root/m/.gitignore"), b"ignore*\n").unwrap();
    fs::write(tmp.join("root/z/file"), []).unwrap();
    fs::write(tmp.join("root/a.c"), []).unwrap();
    run(&["add", "."]);
    for p in ["root/m/d09/untracked", "root/z/d02/untracked", "root/m/d01/ignore-me"] {
        fs::write(tmp.join(p), []).unwrap()
    }
    for tracked in [false, true] {
        let mut c = Command::new(env::current_exe().unwrap());
        isolate(&mut c);
        if tracked {
            c.env("FORI_RANGES_TRACKED", "1");
        }
        assert!(
            c.env("FORI_RANGES_CHILD", "1")
                .env("FORI_RANGES_VERIFY", "1")
                .args(["--exact", "ranges"])
                .args(env::args().filter(|arg| arg == "--nocapture"))
                .status()
                .unwrap()
                .success()
        )
    }
    fs::remove_dir_all(tmp).unwrap();
}
