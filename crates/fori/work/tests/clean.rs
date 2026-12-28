#![forbid(unsafe_code)]
use fori_core::{ObjectKind, Sha1, hash_object};
use fori_index::Index;
use fori_repo::Repository;
use fori_work::{Cleaner, FileStat};
use std::{env, fs, os::unix::fs::MetadataExt, path::Path, process::Command};
#[test]
fn matrix() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_CLEAN_CHILD").is_none() {
        let tmp = env::temp_dir().join(format!("fori-clean-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .current_dir(&tmp)
            .env_clear()
            .env("HOME", &tmp)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git)
            .env("FORI_CLEAN_CHILD", "1")
            .args(["--exact", "matrix"])
            .status()
            .unwrap();
        fs::remove_dir_all(tmp).unwrap();
        assert!(status.success());
        return;
    }
    assert!(Command::new(&git).args(["init", "-q"]).status().expect("set FORI_GIT to upstream Git").success());
    fs::write(".gitattributes",format!("forced text eol=lf ident\nauto text=auto\nraw binary\nfiltered filter=example ident text\nutf working-tree-encoding=UTF-16 text\nlong {}text\n"," ".repeat(2050))).unwrap();
    let index = Index::<Sha1>::empty();
    let mut data = Vec::new();
    fs::write("filter.py", include_bytes!("filter.py")).unwrap();
    fs::write(".git/info/attributes", b"process* filter=upper\nreject filter=upper\n").unwrap();
    let proc = "filter.upper.process=python3 filter.py";
    let required = "filter.upper.required=true";
    let config = Repository::discover(Path::new("."), &[proc.into(), required.into()]).unwrap();
    let mut worker = Cleaner::new(&config, &index).unwrap();
    for name in ["process1", "reject", "process2"] {
        fs::write(name, b"abc\0".repeat(40000)).unwrap();
        let m = fs::symlink_metadata(name).unwrap();
        let stat = FileStat { stat: (&m).into(), mode: m.mode() };
        let result = worker.read(name.as_bytes(), &stat, &mut data);
        if name == "reject" {
            assert!(result.is_err());
            continue;
        }
        assert!(result.unwrap().filter_ran);
        assert_eq!(data, b"ABC\0".repeat(40000));
    }
    drop(worker);
    assert_eq!(fs::read("starts").unwrap(), b"x");
    let output = Command::new(&git)
        .args(["-c", proc, "-c", required, "hash-object", "--path=process2", "process2"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap().hex().as_bytes(), output.stdout.trim_ascii_end());
    let mut smudge = fori_work::SmudgeFilters::default();
    let meta = fori_work::FilterMeta {
        reference: Some(b"refs/heads/main"),
        treeish: Some(&[b'1'; 40]),
        blob: Some(&[b'2'; 40]),
    };
    for _ in 0..2 {
        data = b"ABC\0".repeat(40000);
        assert!(smudge.apply(&config, b"upper", b"smudged", meta, &mut data).unwrap());
        assert_eq!(data, b"abc\0".repeat(40000));
    }
    drop(smudge);
    assert_eq!(fs::read("starts").unwrap(), b"xxx");
    let oneshot = Repository::discover(Path::new("."), &["filter.test.smudge=sed 's/old/new/g'".into()]).unwrap();
    let mut src = b"old".to_vec();
    assert!(fori_work::SmudgeFilters::default().apply(&oneshot, b"test", b"a", Default::default(), &mut src).unwrap());
    assert_eq!(src, b"new");
    assert!(fori_work::CheckoutEol::Auto.convert(b"text\n"));
    assert!(!fori_work::CheckoutEol::Auto.convert(b"mixed\r\nlf\n"));
    assert!(!fori_work::CheckoutEol::Auto.convert(b"\0\n"));
    let mut optional =
        Repository::discover(Path::new("."), &["filter.upper.process=python3 filter.py exit".into()]).unwrap();
    optional.optional_locks = false;
    let mut early = Cleaner::new(&optional, &index).unwrap();
    fs::write("process-early", vec![42; 1024 * 1024]).unwrap();
    let m = fs::symlink_metadata("process-early").unwrap();
    early.read(b"process-early", &FileStat { stat: (&m).into(), mode: m.mode() }, &mut data).unwrap();
    assert_eq!(data, vec![42; 1024 * 1024]);
    let check = "filter.example.clean=env | grep -E '^GIT_(CONFIG_PARAMETERS|OPTIONAL_LOCKS|PREFIX|DIR|WORK_TREE)=' | sort >seen; cat";
    let config = [check.into(), "foo.bar=baz'!".into()];
    let mut configured = Repository::discover_with(
        Path::new("."),
        &fori_repo::DiscoverOptions {
            git_dir: Some(Path::new(".git")),
            worktree: Some(Path::new(".")),
            overrides: &config,
        },
    )
    .unwrap();
    configured.optional_locks = false;
    fs::write("filtered", b"raw").unwrap();
    let m = fs::symlink_metadata("filtered").unwrap();
    let mut checker = Cleaner::new(&configured, &index).unwrap();
    checker.read(b"filtered", &FileStat { stat: (&m).into(), mode: m.mode() }, &mut data).unwrap();
    let actual = fs::read_to_string("seen").unwrap();
    fs::remove_file("seen").unwrap();
    let result = Command::new(&git)
        .args([
            "--no-optional-locks",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            check,
            "-c",
            "foo.bar=baz'!",
            "hash-object",
            "--path=filtered",
            "filtered",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(actual, fs::read_to_string("seen").unwrap());
    let rewrite = Repository::discover(
        Path::new("."),
        &["filter.example.clean=cat; printf xyz >filtered; touch -r reference filtered".into()],
    )
    .unwrap();
    fs::write("reference", b"abc").unwrap();
    fs::copy("reference", "filtered").unwrap();
    let mut rewritten = Cleaner::new(&rewrite, &index).unwrap().for_add();
    let expected = rewritten.stat(b"filtered").unwrap().unwrap();
    let read = rewritten.read(b"filtered", &expected, &mut data).unwrap();
    assert_eq!(data, b"abc");
    assert_eq!(fs::read("filtered").unwrap(), b"xyz");
    assert_eq!(read.stat.stat.size, 0);
    fs::write(".git/info/attributes",b"utf32 working-tree-encoding=UTF-32 text\nutf32be working-tree-encoding=UTF-32BE\nutf32le working-tree-encoding=UTF-32LE\nutfbom working-tree-encoding=UTF-16LE-BOM\nlatin working-tree-encoding=ISO-8859-1\nnoencoding -working-tree-encoding\nunsupported working-tree-encoding=UNKNOWN-TEST\n").unwrap();
    for mode in ["false", "input", "true"] {
        let setting = format!("core.autocrlf={mode}");
        let filter = "filter.example.clean=sed 's/abc/xyz/g'";
        let repo = Repository::discover(Path::new("."), &[setting.clone().into(), filter.into()]).unwrap();
        let mut cleaner = Cleaner::new(&repo, &index).unwrap();
        assert!(cleaner.preflight(b"unsupported").is_err());
        for (name, input) in [
            ("forced", b"$Id: here $\r\n$Id: \n$\r\n".as_slice()),
            ("auto", b"a\r\nb\n"),
            ("auto", b"\0\r\n"),
            ("raw", b"a\r\n"),
            ("long", b"abc\r\n"),
            ("plain", b"hello\r\n"),
            ("filtered", b"abc\r\n$Id: abc $\n"),
            ("utf", b"\xff\xfeA\0\r\0\n\0"),
            ("utfbom", b"\xff\xfeA\0"),
            ("utf32", b"\xff\xfe\0\0A\0\0\0\r\0\0\0\n\0\0\0"),
            ("utf32be", b"\0\x01\xf9\x80"),
            ("utf32le", b"\x80\xf9\x01\0"),
            ("latin", b"\xfc\xe9"),
            ("noencoding", b"\xfe\xff"),
        ] {
            fs::write(name, input).unwrap();
            let m = fs::symlink_metadata(name).unwrap();
            let expected = FileStat { stat: (&m).into(), mode: m.mode() };
            let cleaned = cleaner.read(name.as_bytes(), &expected, &mut data).unwrap();
            assert_eq!(cleaned.filter_ran, name == "filtered");
            let out = Command::new(&git)
                .args(["-c", &setting, "-c", filter, "hash-object", &format!("--path={name}"), name])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let hash = hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap();
            assert_eq!(hash.hex().as_bytes(), out.stdout.trim_ascii_end(), "{name} {mode}");
        }
    }
}
