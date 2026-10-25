use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use ori_core::repo::Repository;
use ori_core::transport::{
    Bundle, FetchPackOptions, PushUpdate, create_bundle, fetch_from_child,
    fetch_from_child_with_options, fetch_from_v2_child, send_pack_to_child,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ori-transport-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = Command::new(git())
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", cwd.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(path: &Path, bare: bool) {
    std::fs::create_dir_all(path).unwrap();
    if bare {
        run_git(path, &["init", "--bare", "-q"]);
        run_git(path, &["config", "user.name", "Transport Test"]);
        run_git(path, &["config", "user.email", "transport@example.invalid"]);
    } else {
        run_git(path, &["init", "-q"]);
        run_git(path, &["config", "user.name", "Transport Test"]);
        run_git(path, &["config", "user.email", "transport@example.invalid"]);
    }
}

fn add_commit(path: &Path, message: &str, contents: &str) {
    std::fs::write(path.join("file.txt"), contents).unwrap();
    run_git(path, &["add", "file.txt"]);
    run_git(path, &["commit", "-q", "-m", message]);
}

fn git_server(repo: &Path) -> Child {
    Command::new(git())
        .arg("upload-pack")
        .arg(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", repo.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

#[test]
fn ori_fetch_client_talks_to_pinned_git_upload_pack() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "first content\n");
    add_commit(&source, "second", "second content\n");
    init_repo(&destination, true);

    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let destination_repo = Repository::open(destination.clone(), None).unwrap();
    let expected = source_repo.resolve_ref("HEAD").unwrap();
    let mut server = git_server(&source);
    let refs = fetch_from_child(&destination_repo, &mut server, &[], true, true).unwrap();
    assert!(
        refs.iter()
            .any(|reference| reference.name == "HEAD" && reference.oid == expected)
    );
    assert_eq!(
        destination_repo
            .read_object(&expected)
            .unwrap()
            .kind
            .as_str(),
        "commit"
    );

    run_git(&destination, &["fsck", "--full"]);
}

fn adapter_wrapper(temp: &Path, service: &str) -> PathBuf {
    let binary = std::env::var_os("CARGO_BIN_EXE_transport-test-server")
        .map(PathBuf::from)
        .expect("Cargo provides the transport test server binary");
    let wrapper = temp.join(format!("{service}-adapter"));
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexec '{}' '{}' \"$@\"\n",
            binary.display(),
            service
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    wrapper
}

#[test]
fn ori_fetch_pack_client_negotiates_and_records_shallow_depth() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    init_repo(&source, false);
    add_commit(&source, "first", "first shallow content\n");
    add_commit(&source, "second", "second shallow content\n");
    add_commit(&source, "third", "third shallow content\n");
    init_repo(&destination, false);
    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let destination_repo =
        Repository::open(destination.join(".git"), Some(destination.clone())).unwrap();
    let expected = source_repo.resolve_ref("HEAD").unwrap();
    let mut server = git_server(&source);
    let fetched = fetch_from_child_with_options(
        &destination_repo,
        &mut server,
        &FetchPackOptions {
            depth: Some(1),
            ..FetchPackOptions::default()
        },
    )
    .unwrap();
    assert_eq!(fetched.shallow, vec![expected]);
    assert_eq!(
        destination_repo
            .read_object(&expected)
            .unwrap()
            .kind
            .as_str(),
        "commit"
    );
    assert!(destination.join(".git/shallow").is_file());
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn ori_fetch_pack_v2_client_talks_to_pinned_git_upload_pack() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    init_repo(&source, false);
    add_commit(&source, "first", "first v2 content\n");
    add_commit(&source, "second", "second v2 content\n");
    init_repo(&destination, false);
    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let destination_repo =
        Repository::open(destination.join(".git"), Some(destination.clone())).unwrap();
    let expected = source_repo.resolve_ref("HEAD").unwrap();
    let mut server = Command::new(git())
        .arg("upload-pack")
        .arg(&source)
        .env("GIT_PROTOCOL", "version=2")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let result =
        fetch_from_v2_child(&destination_repo, &mut server, &FetchPackOptions::default()).unwrap();
    assert!(
        result
            .refs
            .iter()
            .any(|reference| reference.name == "HEAD" && reference.oid == expected)
    );
    assert_eq!(
        destination_repo
            .read_object(&expected)
            .unwrap()
            .kind
            .as_str(),
        "commit"
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn ori_send_pack_client_talks_to_pinned_git_receive_pack() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "first push object\n");
    add_commit(&source, "second", "second push object\n");
    init_repo(&destination, true);
    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let destination_repo = Repository::open(destination.clone(), None).unwrap();
    let tip = source_repo.resolve_ref("HEAD").unwrap();
    let mut server = Command::new(git())
        .arg("receive-pack")
        .arg(&destination)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let report = send_pack_to_child(
        &source_repo,
        &mut server,
        &[PushUpdate {
            name: "refs/heads/from-ori".into(),
            new: Some(tip),
            force: false,
        }],
        false,
        &[],
    )
    .unwrap();
    assert_eq!(report.unpack, "ok");
    assert_eq!(
        report.references,
        vec![("refs/heads/from-ori".into(), Ok(()))]
    );
    assert_eq!(
        destination_repo.resolve_ref("refs/heads/from-ori").unwrap(),
        tip
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn reference_git_fetches_from_ori_upload_pack_service() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "first source object\\n");
    add_commit(&source, "second", "second source object\\n");
    init_repo(&destination, true);
    let adapter = adapter_wrapper(temp.path(), "upload-pack");
    let url = format!("file://{}", source.display());
    let output = Command::new(git())
        .current_dir(&destination)
        .args([
            "fetch",
            "--no-tags",
            &format!("--upload-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/from-ori",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git fetch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn reference_git_fetches_from_ori_upload_pack_v1_service() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "first v1 object\n");
    add_commit(&source, "second", "second v1 object\n");
    init_repo(&destination, true);
    let adapter = adapter_wrapper(temp.path(), "upload-pack");
    let url = format!("file://{}", source.display());
    let output = Command::new(git())
        .current_dir(&destination)
        .args([
            "fetch",
            "--no-tags",
            &format!("--upload-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/from-ori-v1",
        ])
        .env("GIT_PROTOCOL", "version=1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git fetch v1 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn reference_git_fetches_shallow_history_from_ori_upload_pack() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    init_repo(&source, false);
    add_commit(&source, "first", "old source object\n");
    add_commit(&source, "second", "new source object\n");
    init_repo(&destination, false);
    let adapter = adapter_wrapper(temp.path(), "upload-pack");
    let url = format!("file://{}", source.display());
    let output = Command::new(git())
        .current_dir(&destination)
        .args([
            "fetch",
            "--depth=1",
            "--no-tags",
            &format!("--upload-pack={}", adapter.display()),
            &url,
            "HEAD:refs/remotes/test/main",
        ])
        .env("GIT_PROTOCOL", "version=0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git shallow fetch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        destination.join(".git/shallow").is_file(),
        "shallow boundary must be recorded"
    );
}

#[test]
fn reference_git_fetches_from_ori_upload_pack_v2_service() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "first source object\n");
    add_commit(&source, "second", "second source object\n");
    init_repo(&destination, true);
    let adapter = adapter_wrapper(temp.path(), "upload-pack");
    let url = format!("file://{}", source.display());
    let output = Command::new(git())
        .current_dir(&destination)
        .args([
            "fetch",
            "--depth=1",
            "--no-tags",
            &format!("--upload-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/from-ori-v2",
        ])
        .env("GIT_PROTOCOL", "version=2")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git fetch v2 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        destination.join("shallow").is_file(),
        "v2 shallow boundary must be recorded"
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn reference_git_pushes_to_ori_receive_pack_service() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(
        &source,
        "first",
        "shared base object\nrepeated content repeated content repeated content\n",
    );
    run_git(
        &source,
        &["clone", "--bare", ".", destination.to_str().unwrap()],
    );
    run_git(&destination, &["config", "user.name", "Test User"]);
    run_git(&destination, &["config", "user.email", "test@example.com"]);
    add_commit(
        &source,
        "second",
        "shared base object\nrepeated content repeated content changed\n",
    );
    let adapter = adapter_wrapper(temp.path(), "receive-pack");
    let url = format!("file://{}", destination.display());
    let output = Command::new(git())
        .current_dir(&source)
        .args([
            "push",
            &format!("--receive-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/from-ori",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git push failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    run_git(&destination, &["fsck", "--full"]);
    let source_tip = Command::new(git())
        .current_dir(&source)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let remote_tip = Command::new(git())
        .current_dir(&destination)
        .args(["rev-parse", "refs/heads/from-ori"])
        .output()
        .unwrap();
    assert_eq!(source_tip.stdout, remote_tip.stdout);
}

#[test]
fn sha256_v3_bundle_is_verified_by_reference_git() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("empty.git");
    std::fs::create_dir_all(&source).unwrap();
    let init = Command::new(git())
        .current_dir(&source)
        .args(["init", "--object-format=sha256", "-q"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .status()
        .unwrap();
    assert!(init.success());
    run_git(&source, &["config", "user.name", "Transport Test"]);
    run_git(
        &source,
        &["config", "user.email", "transport@example.invalid"],
    );
    add_commit(&source, "sha256 commit", "sha256 payload\n");
    std::fs::create_dir_all(&destination).unwrap();
    let init = Command::new(git())
        .current_dir(&destination)
        .args(["init", "--bare", "--object-format=sha256", "-q"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .status()
        .unwrap();
    assert!(init.success());
    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let tip = source_repo.resolve_ref("HEAD").unwrap();
    let bytes = create_bundle(&source_repo, &[("refs/heads/main".into(), tip)], &[], 3).unwrap();
    let bundle = temp.path().join("sha256.bundle");
    std::fs::write(&bundle, bytes).unwrap();
    let output = Command::new(git())
        .current_dir(&destination)
        .args(["bundle", "verify", bundle.to_str().unwrap()])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git sha256 bundle verify failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ori_receive_pack_rejects_all_refs_when_atomic_update_hook_fails() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "atomic reject object\n");
    init_repo(&destination, true);
    let hook = destination.join("hooks/update");
    std::fs::write(&hook, "#!/bin/sh\ntest \"$1\" != refs/heads/reject\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let adapter = adapter_wrapper(temp.path(), "receive-pack");
    let url = format!("file://{}", destination.display());
    let output = Command::new(git())
        .current_dir(&source)
        .args([
            "push",
            "--atomic",
            &format!("--receive-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/accepted",
            "HEAD:refs/heads/reject",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "an atomic push with a rejected ref must fail"
    );
    assert!(!destination.join("refs/heads/accepted").exists());
    assert!(!destination.join("refs/heads/reject").exists());
}

#[test]
fn reference_git_atomic_push_delivers_push_options_to_hooks() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination.git");
    init_repo(&source, false);
    add_commit(&source, "first", "atomic push object\n");
    init_repo(&destination, true);
    let hooks = destination.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let pre_receive = hooks.join("pre-receive");
    std::fs::write(&pre_receive, "#!/bin/sh\ntest \"$GIT_PUSH_OPTION_COUNT\" = 1 && test \"$GIT_PUSH_OPTION_0\" = ticket=123\n").unwrap();
    let post_receive = hooks.join("post-receive");
    std::fs::write(&post_receive, "#!/bin/sh\ntest \"$GIT_PUSH_OPTION_COUNT\" = 1 && test \"$GIT_PUSH_OPTION_0\" = ticket=123 && touch \"$GIT_DIR/post-hook-ran\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for hook in [&pre_receive, &post_receive] {
            std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let adapter = adapter_wrapper(temp.path(), "receive-pack");
    let url = format!("file://{}", destination.display());
    let output = Command::new(git())
        .current_dir(&source)
        .args([
            "push",
            "--atomic",
            "--push-option=ticket=123",
            &format!("--receive-pack={}", adapter.display()),
            &url,
            "HEAD:refs/heads/one",
            "HEAD:refs/heads/two",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "atomic push failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        destination.join("post-hook-ran").is_file(),
        "post-receive hook did not run with push options"
    );
    run_git(&destination, &["fsck", "--full"]);
}

#[test]
fn ori_bundle_is_verified_by_reference_git() {
    let temp = TempDir::new();
    let source = temp.path().join("source");
    let destination = temp.path().join("empty.git");
    init_repo(&source, false);
    add_commit(&source, "first", "bundle payload\n");
    add_commit(&source, "second", "updated bundle payload\n");
    init_repo(&destination, true);

    let source_repo = Repository::open(source.join(".git"), Some(source.clone())).unwrap();
    let tip = source_repo.resolve_ref("HEAD").unwrap();
    let bytes = create_bundle(&source_repo, &[("refs/heads/main".into(), tip)], &[], 2).unwrap();
    let bundle = temp.path().join("ori.bundle");
    std::fs::write(&bundle, &bytes).unwrap();
    let model = Bundle::parse(&bytes, source_repo.hash).unwrap();
    let empty_repo = Repository::open(destination.clone(), None).unwrap();
    model.verify(&empty_repo).unwrap();
    assert_eq!(model.list_heads(&[]), vec![("refs/heads/main".into(), tip)]);
    model.unbundle(&empty_repo).unwrap();
    assert_eq!(
        empty_repo.read_object(&tip).unwrap().kind.as_str(),
        "commit"
    );
    let output = Command::new(git())
        .current_dir(&destination)
        .args(["bundle", "verify", bundle.to_str().unwrap()])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", temp.path().join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git bundle verify failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
