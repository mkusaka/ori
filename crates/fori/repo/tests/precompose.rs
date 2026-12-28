#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]
use fori_repo::{Config, Precompose, Scope, Source, precompose_args};
use std::{env, ffi::OsString, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};
use unicode_normalization::char::decompose_canonical;

#[test]
fn mac_spellings() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let root = env::temp_dir().join(format!("fori-unicode-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str], names: &[OsString]| {
        let output = Command::new(&git)
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .args(args)
            .args(names)
            .output()
            .expect("set FORI_GIT to upstream git");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    };
    run(&["init", "-q"], &[]);
    let mut names = Vec::<OsString>::new();
    let mut push = |s: &str| names.push(format!("{:06}{s}", names.len()).into());
    for s in [
        "が",
        "か\u{3099}",
        "パ",
        "ハ\u{309a}",
        "ﾊﾟ",
        "神",
        "\u{fa19}",
        "e\u{301}",
        "a\u{301}\u{323}",
        "A\u{30a}\u{301}",
        "\u{212b}",
        "\u{2126}",
        "\u{2329}",
    ] {
        push(s)
    }
    if env::var_os("FORI_EXTENDED_MUTATIONS").is_some() {
        let mut decomposed = String::new();
        for c in '\0'..=char::MAX {
            decomposed.clear();
            decompose_canonical(c, |x| decomposed.push(x));
            let mut buf = [0; 4];
            let single: &str = c.encode_utf8(&mut buf);
            if decomposed != single {
                push(single);
                push(&decomposed)
            }
        }
    }
    for name in &names {
        fs::write(root.join(name), []).unwrap()
    }
    for setting in ["true", "false"] {
        run(&["config", "core.precomposeUnicode", setting], &[]);
        let mut config = Config::default();
        config
            .parse(
                Source { scope: Scope::Local, file: None },
                format!("[core]\nprecomposeUnicode={setting}\n").as_bytes(),
            )
            .unwrap();
        let policy = Precompose::new(&config).unwrap();
        let mut scratch = String::new();
        let actual = run(&["ls-files", "--others", "-z"], &[]);
        let paths = actual.split(|b| *b == 0).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        assert_eq!(paths.len(), names.len());
        for (name, path) in names.iter().zip(paths) {
            assert_eq!(policy.name(name.as_bytes(), &mut scratch), path, "readdir: {name:?}")
        }
        for batch in names.chunks(1024) {
            let output = run(&["check-attr", "-z", "probe", "--"], batch);
            let mut fields = output.split(|&b| b == 0).step_by(3);
            for arg in precompose_args(&config, batch).unwrap().iter() {
                assert_eq!(Some(arg.as_bytes()), fields.next(), "argument: {arg:?}")
            }
        }
        println!("core.precomposeUnicode={setting}: {} names matched readdir and argv", names.len());
    }
    fs::remove_dir_all(root).unwrap();
}
