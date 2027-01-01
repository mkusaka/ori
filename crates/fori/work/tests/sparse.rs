#![forbid(unsafe_code)]
use fori_core::Sha1;
use fori_index::Image;
use fori_repo::Repository;
use fori_work::{Literal, Observation, Selection, Untracked, literal, scan, scan_pages};
use std::{env, fs, path::Path, process::Command};
#[test]
fn collapsed() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_SPARSE_CHILD").is_none() {
        let root = env::temp_dir().join(format!("fori-sparse-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .env_clear()
            .current_dir(&root)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git)
            .env("FORI_SPARSE_CHILD", "1")
            .args(["--exact", "collapsed"])
            .status()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(status.success());
        return;
    }
    let run = |args: &[&str]| {
        let out = Command::new(&git).args(args).output().expect("set FORI_GIT to upstream git");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    run(&["init", "-q"]);
    for d in ["keep", "skip"] {
        fs::create_dir(d).unwrap();
        fs::write(format!("{d}/file"), d).unwrap()
    }
    run(&["add", "."]);
    run(&["-c", "user.name=A", "-c", "user.email=a@b", "commit", "-qm", "base"]);
    run(&["sparse-checkout", "set", "--sparse-index", "--cone", "keep"]);
    fs::write("keep/new", []).unwrap();
    let repo = Repository::discover(Path::new("."), &[]).unwrap();
    let image = Image::<Sha1>::open(fs::read(".git/index").unwrap(), Default::default(), false).unwrap();
    assert!(image.extension(b"sdir").is_some());
    assert_eq!(run(&["status", "--porcelain=v2", "-z", "-uall"]), b"? keep/new\0");
    for mode in [Untracked::No, Untracked::All, Untracked::Normal] {
        let result = scan(&repo, &image, mode).unwrap();
        assert_eq!(result.tracked.len(), 2);
        assert!(result.tracked[0].is_some());
        assert!(result.tracked[1].is_none());
        let mut count = 0;
        scan_pages(&repo, &image, Selection::All(mode), |page| {
            for (s, o) in page.tracked() {
                assert_eq!(s.index(), count);
                assert_eq!(o == Observation::Missing, count == 1);
                count += 1;
            }
            for p in page.untracked() {
                assert_eq!(p, b"keep/new");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(result.untracked.len(), usize::from(mode != Untracked::No));
    }
    assert!(matches!(literal(&repo, &image, b"keep/file", Untracked::All).unwrap(), Literal::Tracked { .. }));
    assert!(literal(&repo, &image, b"skip/file", Untracked::All).is_err());
    // Exercise the worker path independently of the filesystem's clock
    // resolution. Reusing this slot also tests ordering across partitions.
    let slots = vec![image.slot(0).unwrap(); 512];
    let policy = repo.policies().unwrap().stat;
    let compare = || fori_work::compare_racy(&repo, &image, policy, &slots, |slot| (*slot, None), true);
    assert_eq!(compare(), Some(vec![true; slots.len()]));
    fs::write("keep/.gitattributes", b"file filter=custom\n").unwrap();
    assert!(compare().is_none());
    fs::create_dir("skip").unwrap();
    assert!(scan(&repo, &image, Untracked::All).is_err());
}
