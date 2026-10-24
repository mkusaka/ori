use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

use ori_core::attributes::{
    AttributeFileProvider, AttributeOptions, AttributeValue, all_attributes, check_attributes,
};

#[derive(Default)]
struct MemoryFiles(BTreeMap<Vec<u8>, Vec<u8>>);

impl MemoryFiles {
    fn put(&mut self, path: &[u8], contents: &[u8]) {
        self.0.insert(path.to_vec(), contents.to_vec());
    }
}

impl AttributeFileProvider for MemoryFiles {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        self.0.get(path).cloned()
    }
}

#[test]
fn attributes_parse_states_values_and_quoted_patterns() {
    let mut files = MemoryFiles::default();
    files.put(
        b".gitattributes",
        b"*.txt enabled -disabled format=plain !cleared\n\"name\\040with\\040spaces\" quoted=yes\n\\!bang escaped=yes\n",
    );
    let options = AttributeOptions::default();

    let got = check_attributes(
        &files,
        b"readme.txt",
        &[b"enabled", b"disabled", b"format", b"cleared", b"unknown"],
        &options,
    );
    assert_eq!(got[b"enabled".as_slice()], AttributeValue::Set);
    assert_eq!(got[b"disabled".as_slice()], AttributeValue::Unset);
    assert_eq!(
        got[b"format".as_slice()],
        AttributeValue::Value(b"plain".to_vec())
    );
    assert_eq!(got[b"cleared".as_slice()], AttributeValue::Unspecified);
    assert_eq!(got[b"unknown".as_slice()], AttributeValue::Unspecified);

    assert_eq!(
        check_attributes(&files, b"name with spaces", &[b"quoted"], &options)[b"quoted".as_slice()],
        AttributeValue::Value(b"yes".to_vec())
    );
    assert_eq!(
        check_attributes(&files, b"!bang", &[b"escaped"], &options)[b"escaped".as_slice()],
        AttributeValue::Value(b"yes".to_vec())
    );
}

#[test]
fn precedence_is_per_attribute_and_custom_macros_expand_from_allowed_sources() {
    let mut files = MemoryFiles::default();
    files.put(b"global-attributes", b"*.txt global=low mark=global\n");
    files.put(
        b".gitattributes",
        b"[attr]portable text eol=lf\n*.txt portable mark=root\n*.bin binary\n",
    );
    files.put(
        b"sub/.gitattributes",
        b"*.txt -text mark=nested\n[attr]local custom\n",
    );
    files.put(b".git/info/attributes", b"sub/file.txt mark=info\n");
    let options = AttributeOptions {
        git_dir: b".git".to_vec(),
        global_attributes_file: Some(b"global-attributes".to_vec()),
    };

    let got = check_attributes(
        &files,
        b"sub/file.txt",
        &[
            b"portable",
            b"text",
            b"eol",
            b"mark",
            b"global",
            b"custom",
            b"local",
        ],
        &options,
    );
    assert_eq!(got[b"portable".as_slice()], AttributeValue::Set);
    assert_eq!(got[b"text".as_slice()], AttributeValue::Unset);
    assert_eq!(
        got[b"eol".as_slice()],
        AttributeValue::Value(b"lf".to_vec())
    );
    assert_eq!(
        got[b"mark".as_slice()],
        AttributeValue::Value(b"info".to_vec())
    );
    assert_eq!(
        got[b"global".as_slice()],
        AttributeValue::Value(b"low".to_vec())
    );
    assert_eq!(got[b"custom".as_slice()], AttributeValue::Unspecified);
    assert_eq!(got[b"local".as_slice()], AttributeValue::Unspecified);

    let binary = check_attributes(
        &files,
        b"asset.bin",
        &[b"binary", b"diff", b"merge", b"text"],
        &options,
    );
    assert_eq!(binary[b"binary".as_slice()], AttributeValue::Set);
    assert_eq!(binary[b"diff".as_slice()], AttributeValue::Unset);
    assert_eq!(binary[b"merge".as_slice()], AttributeValue::Unset);
    assert_eq!(binary[b"text".as_slice()], AttributeValue::Unset);
}

#[test]
fn all_mode_lists_only_defined_attributes_in_name_order() {
    let mut files = MemoryFiles::default();
    files.put(
        b".gitattributes",
        b"[attr]bundle text -diff\n*.dat bundle answer=42 !hidden\n",
    );
    let attrs = all_attributes(&files, b"file.dat", &AttributeOptions::default());
    let names: Vec<Vec<u8>> = attrs.keys().cloned().collect();
    assert_eq!(
        names,
        [
            b"answer".to_vec(),
            b"bundle".to_vec(),
            b"diff".to_vec(),
            b"text".to_vec()
        ]
    );
    assert_eq!(
        attrs[b"answer".as_slice()],
        AttributeValue::Value(b"42".to_vec())
    );
    assert_eq!(attrs[b"bundle".as_slice()], AttributeValue::Set);
    assert_eq!(attrs[b"diff".as_slice()], AttributeValue::Unset);
    assert_eq!(attrs[b"text".as_slice()], AttributeValue::Set);
    assert!(!attrs.contains_key(b"hidden".as_slice()));
}

struct AttributeOracleRepo {
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    work: std::path::PathBuf,
    git: std::path::PathBuf,
}

impl AttributeOracleRepo {
    fn new() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ori-match-attr-{}-{nonce}", std::process::id()));
        let home = root.join("home");
        let work = root.join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let git = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.build/git-install/bin/git");
        let repo = Self {
            root,
            home,
            work,
            git,
        };
        assert!(repo.run(&["init", "-q", "-b", "main"]).status.success());
        repo
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(&self.git)
            .args(args)
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap()
    }

    fn write(&self, path: &str, data: &[u8]) {
        let full = self.work.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, data).unwrap();
    }
}

impl Drop for AttributeOracleRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl AttributeFileProvider for AttributeOracleRepo {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
        std::fs::read(self.work.join(path)).ok()
    }
}

fn git_attribute_value(value: &AttributeValue) -> String {
    match value {
        AttributeValue::Unspecified => "unspecified".to_owned(),
        AttributeValue::Set => "set".to_owned(),
        AttributeValue::Unset => "unset".to_owned(),
        AttributeValue::Value(bytes) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

#[test]
fn attributes_match_reference_check_attr_all_output() {
    let repo = AttributeOracleRepo::new();
    repo.write("global-attributes", b"*.txt global=yes\n");
    repo.write(
        ".gitattributes",
        b"[attr]portable text eol=lf\n*.txt portable status=root\n*.bin binary\n\"space name\" quote=ok\n",
    );
    repo.write("sub/.gitattributes", b"*.txt -text status=deep\n");
    repo.write(".git/info/attributes", b"sub/deep.txt status=info\n");
    for path in ["readme.txt", "sub/deep.txt", "archive.bin", "space name"] {
        repo.write(path, b"x");
    }
    let global_path = repo.work.join("global-attributes");
    assert!(
        repo.run(&[
            "config",
            "core.attributesFile",
            global_path.to_str().unwrap()
        ])
        .status
        .success()
    );
    let options = AttributeOptions {
        git_dir: b".git".to_vec(),
        global_attributes_file: Some(global_path.as_os_str().as_bytes().to_vec()),
    };
    let cases = [
        b"readme.txt".as_slice(),
        b"sub/deep.txt",
        b"archive.bin",
        b"space name",
    ];
    for path in cases {
        let path_text = std::str::from_utf8(path).unwrap();
        let output = repo.run(&["check-attr", "-a", "--", path_text]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut expected = all_attributes(&repo, path, &options)
            .iter()
            .map(|(name, value)| {
                format!(
                    "{}: {}: {}",
                    path_text,
                    String::from_utf8_lossy(name),
                    git_attribute_value(value)
                )
            })
            .collect::<Vec<_>>();
        let mut actual = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        expected.sort();
        actual.sort();
        assert_eq!(actual, expected, "path {path_text}");
    }
}
