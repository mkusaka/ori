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
            .args(env::args().filter(|arg| arg == "--nocapture"))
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
    fs::write("process-required", b"raw").unwrap();
    for setting in ["filter.upper.smudge=cat", "filter.upper.clean=false", "filter.upper.process=false"] {
        let failed = Repository::discover(Path::new("."), &[required.into(), setting.into()]).unwrap();
        let mut cleaner = Cleaner::new(&failed, &index).unwrap().for_add();
        let stat = cleaner.stat(b"process-required").unwrap().unwrap();
        let error = cleaner.read(b"process-required", &stat, &mut Vec::new()).err().unwrap();
        let upstream =
            Command::new(&git).args(["-c", required, "-c", setting, "add", "process-required"]).output().unwrap();
        assert!(!upstream.status.success());
        assert!(upstream.stderr.ends_with(format!("fatal: {error}\n").as_bytes()), "{setting}: {error}");
    }
    let config = Repository::discover(Path::new("."), &[proc.into(), required.into()]).unwrap();
    let mut worker = Cleaner::new(&config, &index).unwrap();
    for name in ["process1", "reject", "process2"] {
        fs::write(name, b"abc\0".repeat(40000)).unwrap();
        let m = fs::symlink_metadata(name).unwrap();
        let stat = FileStat { stat: (&m).into(), mode: m.mode(), nlink: m.nlink() };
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
    let output =
        Command::new(&git).args(["-c", proc, "-c", required, "hash-object", "process1", "process2"]).output().unwrap();
    assert!(output.status.success());
    let id = hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap();
    assert_eq!(output.stdout, format!("{id}\n{id}\n").as_bytes());
    let starts = fs::read("starts").unwrap();
    assert_eq!(starts, b"xx");
    eprintln!(
        "required process v2: clean, reject, clean; {} process starts total (one fori, one Git), both hashes {id}",
        starts.len()
    );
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
    early.read(b"process-early", &FileStat { stat: (&m).into(), mode: m.mode(), nlink: m.nlink() }, &mut data).unwrap();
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
    assert!(checker.read_raw(b"filtered", &mut data).unwrap());
    assert_eq!(data, b"raw");
    assert!(!Path::new("seen").exists());
    fs::create_dir("raw-dir").unwrap();
    fs::write("raw-dir/body", b"bytes\r\n").unwrap();
    std::os::unix::fs::symlink("raw-dir", "raw-link").unwrap();
    assert!(checker.read_raw(b"raw-dir/body", &mut data).unwrap());
    assert_eq!(data, b"bytes\r\n");
    for name in ["raw-dir/missing", "raw-dir", "raw-link", "raw-link/body", "absent/x"] {
        assert!(!checker.read_raw(name.as_bytes(), &mut data).unwrap());
        assert!(data.is_empty());
    }
    checker.read(b"filtered", &FileStat { stat: (&m).into(), mode: m.mode(), nlink: m.nlink() }, &mut data).unwrap();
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
    fs::write(".git/info/attributes",b"eolprobe text\nutf32 working-tree-encoding=UTF-32 text\nutf32be working-tree-encoding=UTF-32BE\nutf32le working-tree-encoding=UTF-32LE\nutfbom working-tree-encoding=UTF-16LE-BOM\nlatin working-tree-encoding=ISO-8859-1\nsjis working-tree-encoding=SHIFT-JIS\nnoencoding -working-tree-encoding\nunsupported working-tree-encoding=UNKNOWN-TEST\n").unwrap();
    for (name, encoding, input, reason) in [
        ("utf", "UTF-16", b"A\0".as_slice(), "required"),
        ("utf32", "UTF-32", b"A\0\0\0", "required"),
        ("utf32be", "UTF-32BE", b"\xff\xfe\0\0A\0\0\0", "prohibited"),
        ("utf32le", "UTF-32LE", b"\0\0\xfe\xff\0\0\0A", "prohibited"),
    ] {
        fs::write(name, input).unwrap();
        let mut checker = Cleaner::new(&configured, &index).unwrap().for_add();
        let expected = checker.stat(name.as_bytes()).unwrap().unwrap();
        let error = checker.read(name.as_bytes(), &expected, &mut data).err().unwrap().to_string();
        let git_error = Command::new(&git).args(["add", "--", name]).output().unwrap();
        assert!(!git_error.status.success());
        let message = format!("BOM is {reason} in '{name}' if encoded as {encoding}");
        assert!(error.contains(&message), "{error}");
        assert!(
            String::from_utf8_lossy(&git_error.stderr).contains(&message),
            "{}",
            String::from_utf8_lossy(&git_error.stderr)
        );
    }
    let mut sjis = Cleaner::new(&configured, &index).unwrap().for_add();
    for input in [
        b"hi\n".as_slice(),
        b"\x93\xfa\x96\x7b\x8c\xea\xa1\xdf",
        b"\\~\x81\x5c\x81\x60\x81\x61\x81\x7c\x81\x91\x81\x92\x81\xca",
        b"\x81",
        b"\x87\x40",
        b"\xfa\x40",
        b"\x80",
    ] {
        fs::write("sjis", input).unwrap();
        let stat = sjis.stat(b"sjis").unwrap().unwrap();
        let actual = sjis.read(b"sjis", &stat, &mut data);
        let upstream = Command::new(&git).args(["hash-object", "-w", "--path=sjis", "sjis"]).output().unwrap();
        assert_eq!(actual.is_ok(), upstream.status.success(), "{input:?}");
        if actual.is_ok() {
            let hash = hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap();
            assert_eq!(hash.hex().as_bytes(), upstream.stdout.trim_ascii_end(), "{input:?}");
        }
    }
    let roundtrip = "core.checkRoundtripEncoding=utf-16, UTF-32 UTF-16LE-BOM";
    let strict = Repository::discover(Path::new("."), &[roundtrip.into()]).unwrap();
    let mut checker = Cleaner::new(&strict, &index).unwrap().for_add();
    for (name, input) in [
        ("utf", b"\xfe\xff\0A".as_slice()),
        ("utf", b"\xff\xfeA\0"),
        ("utfbom", b"\xfe\xff\0A"),
        ("utf32", b"\xff\xfe\0\0A\0\0\0"),
        ("utf32", b"\0\0\xfe\xff\0\0\0A"),
    ] {
        fs::write(name, input).unwrap();
        let expected = checker.stat(name.as_bytes()).unwrap().unwrap();
        let actual = checker.read(name.as_bytes(), &expected, &mut data);
        let upstream = Command::new(&git)
            .args(["-c", roundtrip, "hash-object", "-w", &format!("--path={name}"), name])
            .output()
            .unwrap();
        assert_eq!(
            actual.is_ok(),
            upstream.status.success(),
            "{name} {input:?}: {}",
            String::from_utf8_lossy(&upstream.stderr)
        );
    }
    for eol in ["lf", "crlf"] {
        let setting = format!("core.eol={eol}");
        let safe = "core.safecrlf=true";
        let repo = Repository::discover(Path::new("."), &[setting.clone().into(), safe.into()]).unwrap();
        let mut cleaner = Cleaner::new(&repo, &index).unwrap().for_add();
        for (name, input) in [
            ("eolprobe", b"abc\n".as_slice()),
            ("eolprobe", b"abc\r\n"),
            ("eolprobe", b"a\nb\r\n"),
            ("forced", b"abc\r\n"),
            ("raw", b"abc\r\n"),
            ("auto", b"a\0b\r\n"),
        ] {
            fs::write(name, input).unwrap();
            let stat = cleaner.stat(name.as_bytes()).unwrap().unwrap();
            let result = cleaner.read(name.as_bytes(), &stat, &mut data);
            let reference = Command::new(&git)
                .args(["-c", &setting, "-c", safe, "hash-object", "-w", &format!("--path={name}"), name])
                .output()
                .unwrap();
            assert_eq!(reference.status.success(), result.is_ok(), "{name}, {eol}, {input:?}");
            eprintln!("{safe} {setting} {name} {input:?}: Git and fori accepted={}", result.is_ok());
            match result {
                Ok(_) => assert_eq!(
                    hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap().hex().as_bytes(),
                    reference.stdout.trim_ascii_end()
                ),
                Err(error) => assert!(reference.stderr.ends_with(format!("fatal: {error}\n").as_bytes())),
            }
        }
    }
    // The driver emits non-UTF-8. Both decoding before the driver and
    // normalizing line endings or ident too early would change the hash.
    fs::write(
        ".git/info/attributes",
        [
            fs::read(".git/info/attributes").unwrap(),
            b"pipeline filter=pipe working-tree-encoding=ISO-8859-1 text ident\n".to_vec(),
        ]
        .concat(),
    )
    .unwrap();
    fs::write("pipeline", b"raw").unwrap();
    let driver = r#"filter.pipe.clean=test "$(cat)" = raw && printf '\351\r\n$Id: expanded $\r\n'"#;
    let required = "filter.pipe.required=true";
    let pipeline = Repository::discover(Path::new("."), &[driver.into(), required.into()]).unwrap();
    let mut reader = Cleaner::new(&pipeline, &index).unwrap();
    let stat = reader.stat(b"pipeline").unwrap().unwrap();
    assert!(reader.read(b"pipeline", &stat, &mut data).unwrap().filter_ran);
    assert_eq!(data, "é\n$Id$\n".as_bytes());
    let reference = Command::new(&git)
        .args(["-c", driver, "-c", required, "hash-object", "--path=pipeline", "pipeline"])
        .output()
        .unwrap();
    assert!(reference.status.success(), "{}", String::from_utf8_lossy(&reference.stderr));
    assert_eq!(
        hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap().hex().as_bytes(),
        reference.stdout.trim_ascii_end()
    );
    eprintln!(
        "required clean -> ISO-8859-1 -> LF -> ident: git hash-object matched {}",
        String::from_utf8_lossy(reference.stdout.trim_ascii_end())
    );
    for mode in ["false", "input", "true"] {
        let setting = format!("core.autocrlf={mode}");
        let filter = "filter.example.clean=sed 's/abc/xyz/g'";
        let repo = Repository::discover(Path::new("."), &[setting.clone().into(), filter.into()]).unwrap();
        let mut cleaner = Cleaner::new(&repo, &index).unwrap();
        let error = cleaner.preflight(b"unsupported").unwrap_err();
        assert!(matches!(error.reason(), fori_core::Reason::Unsupported(_)));
        assert!(error.to_string().contains("UNKNOWN-TEST"));
        eprintln!("preflight refused before conversion: {error}");
        let mut cases = 0;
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
            let expected = FileStat { stat: (&m).into(), mode: m.mode(), nlink: m.nlink() };
            let cleaned = cleaner.read(name.as_bytes(), &expected, &mut data).unwrap();
            assert_eq!(cleaned.filter_ran, name == "filtered");
            let out = Command::new(&git)
                .args(["-c", &setting, "-c", filter, "hash-object", &format!("--path={name}"), name])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let hash = hash_object::<Sha1>(ObjectKind::Blob, &data).unwrap();
            assert_eq!(hash.hex().as_bytes(), out.stdout.trim_ascii_end(), "{name} {mode}");
            cases += 1;
        }
        eprintln!("git hash-object --path matched {cases} inputs for {setting}");
    }
}
