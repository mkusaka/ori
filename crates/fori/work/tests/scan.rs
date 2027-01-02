#![forbid(unsafe_code)]
use fori_core::Sha1;
use fori_index::{Index, StatData};
use fori_repo::Repository;
use fori_work::{Untracked, scan};
use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::Path,
    process::Command,
};
fn random_ignores(repo: &Repository, index: &Index<Sha1>, run: impl Fn(&[&str]) -> Vec<u8>, mut seed: u32) {
    assert!(fs::create_dir_all(".git/info").is_ok());
    let patterns = [
        "*.txt",
        "*.bin",
        "!f1*",
        "**/s1/",
        "d[2-4]/",
        "!d2/",
        "**/f?0.*",
        "/new/d0/",
        "tracked/",
        "!*.txt",
        "!*.bin",
        "s?/f[0-9].*",
        "!**/s2/f*",
        ".gitignore",
    ];
    for _ in 0..12 {
        for file in [".gitignore", "tracked/.gitignore", ".git/info/exclude"] {
            let mut rules = String::new();
            for _ in 0..6 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                rules.push_str(patterns[(seed >> 8) as usize % patterns.len()]);
                rules.push('\n')
            }
            fs::write(file, rules).expect("write generated ignore rules");
        }
        for (mode, flag) in [(Untracked::All, "-uall"), (Untracked::Normal, "-unormal")] {
            let status = run(&["status", "--porcelain=v2", "-z", flag]);
            let expected = status.split(|b| *b == 0).filter_map(|r| r.strip_prefix(b"? ")).collect::<Vec<_>>();
            let result = scan(repo, index, mode).expect("scan generated tree");
            assert_eq!(result.untracked.iter().collect::<Vec<_>>(), expected, "{flag} seed {seed}");
            eprintln!("status --porcelain=v2 -z {flag} matched {} untracked, seed={seed}", expected.len());
        }
    }
}
#[test]
fn porcelain() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_SCAN_CHILD").is_none() {
        let tmp = env::temp_dir().join(format!("fori-scan-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .current_dir(&tmp)
            .env_clear()
            .env("HOME", &tmp)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git)
            .env("FORI_SCAN_CHILD", "1")
            .args(["--exact", "porcelain"])
            .args(env::args().filter(|arg| arg == "--nocapture"))
            .status()
            .unwrap();
        fs::remove_dir_all(tmp).unwrap();
        assert!(status.success());
        return;
    }
    let run = |args: &[&str]| {
        let result = Command::new(&git).args(args).output().expect("set FORI_GIT to upstream Git");
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        result.stdout
    };
    run(&["init", "-q"]);
    fs::create_dir_all("tracked/deep").unwrap();
    fs::create_dir_all("moved/sub").unwrap();
    for p in ["tracked/a", "tracked/deep/b", "moved/sub/secret"] {
        fs::write(p, p).unwrap()
    }
    symlink("deep/b", "tracked/link").unwrap();
    fs::write("replaced", []).unwrap();
    run(&["add", "tracked", "moved", "replaced"]);
    fs::remove_file("replaced").unwrap();
    fs::create_dir("replaced").unwrap();
    fs::write("replaced/sub", []).unwrap();
    fs::rename("moved", ".git/hidden").unwrap();
    symlink(".git/hidden", "moved").unwrap();
    fs::create_dir_all("dummy/.git").unwrap();
    fs::create_dir_all("nothing/.git").unwrap();
    fs::write("dummy/file", []).unwrap();
    run(&["init", "-q", "nested"]);
    fs::write("nested/child", []).unwrap();
    let index = Index::<Sha1>::parse(fs::read(".git/index").unwrap()).unwrap();
    let folder = "か\u{3099}";
    fs::create_dir(folder).unwrap();
    for name in ["ハ\u{309a}", "ﾊﾟ", "\u{fa19}", "e\u{301}"] {
        fs::write(format!("{folder}/{name}"), []).unwrap();
    }
    for setting in ["false", "true"] {
        run(&["config", "core.precomposeUnicode", setting]);
        let cwd = Repository::discover(Path::new(folder), &[]).unwrap();
        let expected = run(&["-C", folder, "rev-parse", "--show-prefix"]);
        assert_eq!(cwd.layout.prefix, expected.strip_suffix(b"\n").unwrap());
        let scan = scan(&cwd, &index, Untracked::All).unwrap();
        let porcelain = run(&["status", "--porcelain=v2", "-z", "-uall"]);
        assert_eq!(
            scan.untracked.iter().collect::<Vec<_>>(),
            porcelain.split(|b| *b == 0).filter_map(|p| p.strip_prefix(b"? ")).collect::<Vec<_>>()
        );
    }
    let repo = Repository::discover(Path::new("."), &[]).unwrap();
    let image = fori_index::Image::<Sha1>::open_for_scan(fs::read(".git/index").unwrap(), Default::default(), |_| {
        unreachable!("ordinary index fixture")
    })
    .unwrap();
    let mut pages = Vec::new();
    fori_work::scan_pages(&repo, &image, fori_work::Selection::All(Untracked::No), |page| {
        pages.extend(page.tracked().map(|(_, fact)| match fact {
            fori_work::Observation::Missing => None,
            fori_work::Observation::Present(stat) => Some(stat),
        }));
        Ok(())
    })
    .unwrap();
    assert_eq!(pages, scan(&repo, &index, Untracked::No).unwrap().tracked);
    assert_eq!(fori_core::file_threads(index.len()), 1);
    for dir in ["tracked/empty", "blank/leaf", "hidden", "occupied"] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write("occupied/ignored", []).unwrap();
    fs::write(".gitignore", b"hidden/\nignored\n").unwrap();
    for mode in [Untracked::All, Untracked::Unfiltered] {
        let (files, empty) = fori_work::scan_with_empty(&repo, &index, mode).unwrap();
        let mut expected = vec![b"blank/leaf".as_slice(), b"tracked/empty"];
        if mode == Untracked::Unfiltered {
            expected.insert(1, b"hidden");
        }
        assert_eq!(empty.iter().collect::<Vec<_>>(), expected);
        assert!(files.untracked.iter().eq(scan(&repo, &index, mode).unwrap().untracked.iter()));
    }
    fs::remove_dir_all("blank").unwrap();
    fs::remove_dir_all("occupied").unwrap();
    fs::remove_dir("tracked/empty").unwrap();
    fs::remove_dir("hidden").unwrap();
    fs::remove_file(".gitignore").unwrap();
    let mut folders = std::collections::BTreeSet::new();
    let mut seed = 9382u32;
    for i in 0..75 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let dir = if i % 3 == 0 { "tracked" } else { "new" };
        let mut folder = format!("{dir}/d{}/s{}", seed % 5, (seed >> 8) % 3);
        for depth in 0..((seed >> 16) % 4) {
            folder.push_str(&format!("/leaf{}", (seed >> (depth * 3)) % 5));
        }
        folders.insert(folder.clone());
        fs::create_dir_all(&folder).unwrap();
        fs::write(format!("{folder}/f{i}.{}", if seed.is_multiple_of(3) { "bin" } else { "txt" }), []).unwrap()
    }
    eprintln!(
        "random tree seed 9382: 75 files in {} directories, {} tracked slots, {} worker",
        folders.len(),
        index.len(),
        fori_core::file_threads(index.len())
    );
    use fori_work::{Literal, literal};
    let probe = |p: &[u8]| literal(&repo, &index, p, Untracked::All).unwrap();
    assert!(matches!(probe(b"tracked/a"), Literal::Tracked { stat: Some(_), .. }));
    assert!(matches!(probe(b"moved/sub/secret"), Literal::Tracked { stat: None, .. }));
    assert!(matches!(probe(b"tracked"), Literal::Walk));
    assert!(matches!(probe(b"dummy/file"), Literal::Untracked(_)));
    assert!(matches!(probe(b"missing"), Literal::Unmatched));
    assert!(matches!(probe(b"nested/child"), Literal::Walk));
    fs::write(".gitignore", b"dummy/\n").unwrap();
    assert!(matches!(probe(b"dummy/file"), Literal::Unmatched));
    assert!(fori_work::ignored_directory(&repo, b"dummy").unwrap());
    assert!(!fori_work::ignored_directory(&repo, b"dummy/file").unwrap());
    assert!(!fori_work::ignored_directory(&repo, b"moved/sub").unwrap());
    fs::create_dir_all("witness/child").unwrap();
    fs::write("witness/.gitignore", b"*\n!child/\n!child/visible\n").unwrap();
    fs::write("witness/child/hidden", []).unwrap();
    let hidden = scan(&repo, &index, Untracked::Normal).unwrap();
    assert!(!hidden.untracked.iter().any(|p| p == b"witness/"));
    fs::write("witness/child/visible", []).unwrap();
    let visible = scan(&repo, &index, Untracked::Normal).unwrap();
    assert!(visible.untracked.iter().any(|p| p == b"witness/"));
    fs::remove_dir_all("witness").unwrap();
    for (mode, flag) in [(Untracked::All, "-uall"), (Untracked::Normal, "-unormal")] {
        let out = scan(&repo, &index, mode).unwrap();
        let nested = out.untracked.iter().filter(|p| p.starts_with(b"nested/")).collect::<Vec<_>>();
        assert_eq!(nested, [b"nested/".as_slice()]);
        let porcelain = run(&["status", "--porcelain=v2", "-z", flag]);
        assert!(porcelain.split(|b| *b == 0).any(|r| r == b"? nested/"));
        eprintln!("{flag}: nested repository matched Git as nested/ without nested/child");
    }
    // t7300.33: a gitfile we cannot inspect might protect an entire
    // submodule. Do not hand its individual files to recursive clean.
    {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir("possible_sub").unwrap();
        fs::write("possible_sub/.git", b"gitdir: foo\n").unwrap();
        fs::write("possible_sub/keep", []).unwrap();
        fs::set_permissions("possible_sub/.git", fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read("possible_sub/.git").is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
            let out = scan(&repo, &index, Untracked::All).unwrap();
            let paths = out.untracked.iter().filter(|p| p.starts_with(b"possible_sub/")).collect::<Vec<_>>();
            assert_eq!(paths, [b"possible_sub/".as_slice()]);
        }
        fs::remove_dir_all("possible_sub").unwrap();
    }
    random_ignores(&repo, &index, run, seed);
    // The same repository first appeared as an untracked directory. Once
    // represented by a gitlink its untracked child belongs to the submodule.
    run(&[
        "-C",
        "nested",
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--allow-empty",
        "-qm",
        "child",
    ]);
    let commit = run(&["-C", "nested", "rev-parse", "HEAD"]);
    run(&["update-index", "--add", "--cacheinfo", "160000", std::str::from_utf8(&commit).unwrap().trim(), "nested"]);
    let index = Index::<Sha1>::parse(fs::read(".git/index").unwrap()).unwrap();
    fs::write(".gitignore", b"*.bin\n**/s2/\nnew/d1/\n").unwrap();
    fs::write("tracked/.gitignore", b"!*.bin\nd3/*\n").unwrap();
    fs::write(".git/info/exclude", b"**/f2*\n").unwrap();
    for (mode, flag) in [(Untracked::All, "-uall"), (Untracked::Normal, "-unormal"), (Untracked::No, "-uno")] {
        let out = scan(&repo, &index, mode).unwrap();
        let porcelain = run(&["status", "--porcelain=v2", "-z", flag]);
        let expected = porcelain.split(|b| *b == 0).filter_map(|r| r.strip_prefix(b"? ")).collect::<Vec<_>>();
        assert_eq!(out.untracked.iter().collect::<Vec<_>>(), expected);
        assert!(!expected.iter().any(|p| p.starts_with(b"nested/")));
        eprintln!("{flag}: tracked mode 160000 gitlink matched Git; no nested untracked entries");
        let mut cleaner = fori_work::Cleaner::new(&repo, &index).unwrap();
        let mut bytes = Vec::new();
        let mut cursor = index.cursor();
        for actual in out.tracked {
            let entry = cursor.advance().unwrap().unwrap();
            if entry.path.starts_with(b"moved/") {
                assert!(actual.is_none())
            } else {
                let meta = fs::symlink_metadata(OsStr::from_bytes(entry.path)).unwrap();
                let stat = actual.unwrap();
                assert_eq!(stat.stat, StatData::from(&meta));
                if meta.is_dir() {
                    continue;
                }
                assert!(!cleaner.read(entry.path, &stat, &mut bytes).unwrap().filter_ran);
                if meta.is_symlink() {
                    assert_eq!(bytes, b"deep/b")
                } else {
                    assert_eq!(bytes, entry.path)
                }
                assert!(cleaner.read(b"moved/sub/secret", &stat, &mut bytes).is_err());
            }
        }
    }
}
