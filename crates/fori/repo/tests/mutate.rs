#![forbid(unsafe_code)]
use fori_repo::{Config, Scope, Source};
use std::os::unix::ffi::OsStrExt;
use std::{env, fs, path::Path, process::Command};

#[test]
fn mutations() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let root = env::temp_dir().join(format!("fori-mutate-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let check = |input: &[u8], valid: bool| {
        fs::write(root.join("fixture"), input).unwrap();
        let out = Command::new(&git)
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["config", "--file=fixture", "--no-includes", "--list", "-z", "--show-origin", "--show-scope"])
            .output()
            .expect("set FORI_GIT to upstream git");
        let mut values = Vec::new();
        let mut config = Config::default();
        let result = config.parse(Source { scope: Scope::Command, file: Some("fixture".into()) }, input);
        for (source, k, v) in config.entries() {
            assert!(matches!(source.scope, Scope::Command));
            values.extend_from_slice(b"command\0file:");
            values.extend_from_slice(source.file.as_ref().unwrap().as_os_str().as_bytes());
            values.push(0);
            values.extend_from_slice(k);
            if let Some(v) = v {
                values.push(b'\n');
                values.extend_from_slice(v)
            }
            values.push(0);
        }
        assert_eq!(out.status.success(), result.is_ok(), "{}", String::from_utf8_lossy(input));
        if valid {
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr))
        }
        if result.is_ok() && out.stdout != values {
            let i =
                values.iter().zip(&out.stdout).position(|(a, b)| a != b).unwrap_or(values.len().min(out.stdout.len()));
            panic!(
                "at {i}: {:?} instead of {:?}",
                values.get(i.saturating_sub(25)..i + 25),
                out.stdout.get(i.saturating_sub(25)..i + 25)
            )
        }
    };
    for (syntax, input) in [
        ("BOM CRLF legacy subsection", b"\xef\xbb\xbf[CoRe.SubPart]\r\n Foo-2 = bar\r\n".as_slice()),
        ("partial BOM", b"\xef\xbb[demo]\nflag"),
        ("escaped subsection", b"[demo \"a\\\"b\\\\c\\q\"]\nk=v"),
        ("empty subsection", b"[demo \"\"]\nk=\n"),
        ("empty section", b"[]\nflag"),
        ("section whitespace", b"[demo ]\nflag"),
        ("unclosed section", b"[demo\nk=v"),
        ("missing section", b"key=value"),
        ("implicit bool at EOF", b"[demo]flag"),
        ("bare key comment", b"[demo]\nflag # trailing"),
        ("invalid key", b"[demo]\n1key=x"),
        ("mixed comments", b"; skip\n# skip\n[demo]key= a # b\nother=a;b"),
        ("quoted comment and spaces", b"[demo]\nkey = \" #; \" b \" \" ;x"),
        ("invalid escape", b"[demo]\nkey=\\q"),
        ("unterminated quote", b"[demo]\nkey=\"value"),
        ("embedded NUL", b"[demo]\nkey=a\0b\nnext=z"),
        ("escaped EOF", b"[demo]\nkey=a\\"),
        ("continuation after empty value", b"[demo]\nkey=\\\r\n  second"),
        ("whitespace and escapes", b"[demo]\nkey= a  b\\t\\b\\n\\\\\\\" "),
        ("non-UTF8", b"[demo \"\xff\"]\nkey=\xfe"),
    ] {
        check(input, false);
        eprintln!("config syntax matched: {syntax}");
    }
    let mut seed = 0x871d01u32;
    let mut pick = |len: usize| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as usize % len
    };
    // Valid mutations can share one invocation: a section resets parser state,
    // and -z preserves each boundary. Invalid mutations need isolated commands.
    let chunks = [
        "a",
        " ",
        "\t",
        "\\n",
        "\\t",
        "\\b",
        "\\\\",
        "\\\"",
        "\"#;\"",
        "\" \"",
        "\\\n",
        "\\\r\n",
        "0",
        "=",
        "\"\"",
        "\" a b \"",
    ];
    for _ in 0..8 {
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        for _ in 0..384 {
            let mut line = String::from("[A.B \"Key\\\"Case\"]\r\n Foo-1 = ");
            for _ in 0..1 + pick(12) {
                line.push_str(chunks[pick(chunks.len())])
            }
            line.push_str(if pick(2) == 0 { " # comment\n" } else { "; tail\r\n" });
            bytes.extend_from_slice(line.as_bytes())
        }
        check(&bytes, true)
    }
    let base = b"[a \"B\"]\n key = \"a#b\" \\t\\\n c\n flag\n";
    let alphabet = b"[]\t\n\r\\#;=\"!_$A00 -\xff";
    let count = if env::var_os("FORI_EXTENDED_MUTATIONS").is_some() { 3072 } else { 32 };
    for _ in 0..count {
        let mut data = base.to_vec();
        for _ in 0..1 + pick(4) {
            let pos = pick(data.len());
            let byte = alphabet[pick(alphabet.len())];
            match pick(3) {
                0 => data[pos] = byte,
                1 => data.insert(pos, byte),
                _ => {
                    data.remove(pos);
                }
            }
        }
        check(&data, false)
    }
    // Exercise actual insertions, deletions and substitutions in bulk on
    // developer machines too. Keep the edits inside a quoted value so a
    // single syntax error cannot hide later comparisons in the batch.
    let alphabet = b"[]\t#;=!_$A00 -\xff";
    let mut batch = Vec::new();
    let mut edits = 0;
    for _ in 0..3072 {
        let mut value = b"a#b c;0".to_vec();
        let pos = pick(value.len());
        let byte = alphabet[pick(alphabet.len())];
        match pick(3) {
            0 if value[pos] != byte => value[pos] = byte,
            1 => value.insert(pos, byte),
            _ => {
                value.remove(pos);
            }
        }
        batch.extend_from_slice(b"[a \"B\"]\n key = \"");
        batch.extend_from_slice(&value);
        batch.extend_from_slice(b"\"\n");
        edits += 1;
    }
    check(&batch, true);
    eprintln!(
        "git config --list -z --show-origin --show-scope matched {edits} random byte mutations, 3072 generated sections and {count} isolated unrestricted mutations"
    );
    fs::remove_dir_all(root).unwrap();
}
