//! Compares creating, signing, checking and converting commits and tags with
//! upstream git, and tests temporary object directories.

mod upstream;

use gitcore::commit::{
    CommitExtraHeader, check_commit_signature, commit_tree, commit_tree_extended, list_from, lookup_commit,
    set_merge_remote_desc,
};
use gitcore::gpg_interface::{SignatureCheck, TrustLevel, get_signing_key_id};
use gitcore::hash::{HashAlgo, ObjectId};
use gitcore::hex::{get_oid_hex, get_oid_hex_any};
use gitcore::object::ObjectType;
use gitcore::object_file_convert::repo_oid_to_algop;
use gitcore::repository::Repository;
use gitcore::tag::gpg_verify_tag;
use gitcore::tmp_objdir;
use gitcore::wrapper::setenv;
use std::process::Command;
use upstream::Repo;

/// The identity that upstream gets from the test harness.
fn use_identity() {
    for (who, name, email) in
        [("AUTHOR", "A U Thor", "author@example.com"), ("COMMITTER", "C O Mitter", "committer@example.com")]
    {
        setenv(&format!("GIT_{who}_NAME"), name.as_bytes());
        setenv(&format!("GIT_{who}_EMAIL"), email.as_bytes());
        setenv(&format!("GIT_{who}_DATE"), b"1112911993 -0700");
    }
}

fn use_ssh_signing(up: &Repo) {
    let key = up.dir.join(".git/key").to_str().unwrap().to_owned();
    let made = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", &key]).status();
    assert!(made.unwrap().success());
    let public = std::fs::read_to_string(format!("{key}.pub")).unwrap();
    up.write(".git/allowed", format!("\"c with o@example.com\" {public}"));
    up.git(&["config", "gpg.format", "ssh"]);
    up.git(&["config", "user.signingkey", &key]);
    up.git(&["config", "gpg.ssh.allowedSignersFile", up.dir.join(".git/allowed").to_str().unwrap()]);
}

fn oid(r: &Repository, hex: &str) -> ObjectId {
    get_oid_hex(hex.as_bytes(), r.hash_algo()).unwrap()
}

fn commits(format: &str) {
    let Some(up) = Repo::new("create-commits", format) else { return };
    use_ssh_signing(&up);
    up.write("f", "1");
    let first = up.commit("one", 1_000_000_000, 1_000_000_000);
    up.write("f", "2");
    let second = up.commit("two", 1_000_000_100, 1_000_000_100);
    up.git(&["tag", "-s", "-m", "signed", "signed", &first]);
    up.git(&["tag", "-a", "-m", "unsigned", "unsigned", &first]);
    let tree = up.text(&["rev-parse", "HEAD^{tree}"]);
    use_identity();
    let r = up.open();
    let tree_oid = oid(r, &tree);
    let parents = [&first, &second].map(|hex| lookup_commit(r, &oid(r, hex)).unwrap());

    for message in [&b"plain\n"[..], b"latin1 \xe9\xe8 \xff\n", "utf-8 \u{e9}\n".as_bytes(), b"", b"\xf4\x90\x80\x80\n"]
    {
        for sign in [false, true] {
            let mut args = vec!["commit-tree", &tree, "-p", &first, "-p", &second];
            if sign {
                args.push("-S");
            }
            let expect = String::from_utf8(up.git_with(&args, &[], message)).unwrap();
            let made = commit_tree(message, &tree_oid, list_from(parents), None, sign.then_some(b"")).unwrap();
            assert_eq!(made.to_string(), expect.trim_end());

            let mut sigc = SignatureCheck::default();
            assert_eq!(check_commit_signature(lookup_commit(r, &made).unwrap(), &mut sigc), sign);
            let expect = up.text(&["log", "-1", "--format=%G?%n%GS%n%GK%n%GF%n%GT", &made.to_string()]);
            let field = |f: &Option<Vec<u8>>| String::from_utf8(f.clone().unwrap_or_default()).unwrap();
            let trust = if sign { TrustLevel::Fully } else { TrustLevel::Undefined };
            assert_eq!(sigc.trust_level, trust);
            let actual = [
                char::from(sigc.result).to_string(),
                field(&sigc.signer),
                field(&sigc.key),
                field(&sigc.fingerprint),
                trust.name().to_owned(),
            ];
            assert_eq!(actual.join("\n"), expect);
        }
    }
    assert!(commit_tree(b"a\0b", &tree_oid, None, None, None).is_none());

    // A merged signed tag is kept in the commit.
    let tag = r.parse_object(&oid(r, &up.text(&["rev-parse", "signed"]))).unwrap();
    set_merge_remote_desc(parents[0], b"signed", Some(tag));
    let made = commit_tree(b"m\n", &tree_oid, list_from([parents[1], parents[0]]), None, None).unwrap();
    up.git(&["checkout", "-q", "--orphan", "other", &second]);
    up.git(&["commit", "-q", "-m", "unrelated"]);
    let raw = up.text(&["cat-file", "commit", &made.to_string()]);
    let tag_text = up.text(&["cat-file", "tag", "signed"]);
    assert!(raw.contains(&format!("\nmergetag {}\n", tag_text.replace('\n', "\n "))), "{raw}");
    up.git(&["fsck", "--strict"]);

    for (name, good) in [("signed", true), ("unsigned", false), ("main", false)] {
        assert_eq!(gpg_verify_tag(r, &oid(r, &up.text(&["rev-parse", name])), None, 0), good, "{name}");
        assert_eq!(up.run("git", &["verify-tag", name], &[], b"").status.success(), good, "{name}");
    }
    let fingerprint = get_signing_key_id().unwrap();
    assert!(fingerprint.starts_with(b"SHA256:"));
}

#[test]
fn commits_sha1() {
    commits("sha1");
}

#[test]
fn commits_sha256() {
    commits("sha256");
}

#[test]
fn gpg() {
    let Some(up) = Repo::new("gpg", "sha1") else { return };
    // The path of a socket in the directory has to be short.
    let home = format!("/tmp/ori-gpg-{}", std::process::id());
    std::fs::create_dir(&home).unwrap();
    setenv("GNUPGHOME", home.as_bytes());
    Command::new("chmod").args(["700", &home]).status().unwrap();
    let user = "C O Mitter <committer@example.com>";
    let args = ["--batch", "--quiet", "--passphrase", "", "--quick-gen-key", user, "ed25519", "sign"];
    let made = Command::new("gpg").args(args).output();
    if !made.is_ok_and(|o| o.status.success()) {
        eprintln!("SKIPPED: gpg cannot create a key");
        let _ = std::fs::remove_dir_all(&home);
        return;
    }
    up.write("f", "1");
    up.git(&["add", "f"]);
    up.git(&["commit", "-q", "-S", "-m", "signed by upstream"]);
    use_identity();
    let r = up.open();
    let head = lookup_commit(r, &oid(r, &up.text(&["rev-parse", "HEAD"]))).unwrap();
    let ours = commit_tree(
        b"m\n",
        &head.tree_oid(r).unwrap_or_else(|| {
            head.parse(r);
            head.tree_oid(r).unwrap()
        }),
        list_from([head]),
        None,
        Some(b""),
    );
    let ours = lookup_commit(r, &ours.unwrap()).unwrap();
    let mut results = Vec::new();
    for commit in [head, ours] {
        let mut sigc = SignatureCheck::default();
        let good = check_commit_signature(commit, &mut sigc);
        let field = |f: &Option<Vec<u8>>| String::from_utf8(f.clone().unwrap_or_default()).unwrap();
        let actual = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            char::from(sigc.result),
            field(&sigc.signer),
            field(&sigc.key),
            field(&sigc.fingerprint),
            field(&sigc.primary_key_fingerprint),
            sigc.trust_level.name()
        );
        let name = commit.object.oid.to_string();
        results.push((good, actual, up.text(&["log", "-1", "--format=%G?%n%GS%n%GK%n%GF%n%GP%n%GT", &name])));
    }
    let _ = Command::new("gpgconf").args(["--kill", "all"]).status();
    let _ = std::fs::remove_dir_all(&home);
    for (good, actual, expect) in results {
        assert!(good);
        assert_eq!(actual, expect);
    }
}

fn conversion(format: &str, compat_format: &str) {
    let Some(up) = Repo::new("convert", format) else { return };
    up.git(&["config", "core.repositoryformatversion", "1"]);
    up.git(&["config", "extensions.compatObjectFormat", compat_format]);
    use_ssh_signing(&up);
    up.write("d/f", "1");
    up.write("g", "2");
    let first = up.commit("one", 1_000_000_000, 1_000_000_000);
    up.git(&["tag", "-s", "-m", "signed", "signed"]);
    up.git(&["tag", "-a", "-m", "unsigned", "unsigned"]);
    up.git(&["checkout", "-q", "-b", "side"]);
    up.git(&["commit", "-q", "--allow-empty", "-S", "-m", "two"]);
    up.git(&["tag", "-s", "-m", "of side", "stag"]);
    up.git(&["checkout", "-q", "main"]);
    up.git(&["merge", "-q", "--no-ff", "-S", "-m", "merged", "stag"]);
    use_identity();
    let r = up.open();
    let compat = r.compat_hash_algo().unwrap();
    let compat_flag = format!("--output-object-format={compat_format}");

    let names = ["main", "side", "main^{tree}", "main:d", "main:g", "signed", "unsigned", "stag"];
    for name in names {
        let ours = oid(r, &up.text(&["rev-parse", name]));
        let theirs = up.text(&["rev-parse", &compat_flag, name]);
        let mapped = repo_oid_to_algop(r, &ours, compat).unwrap();
        assert_eq!(mapped.to_string(), theirs, "{name}");
        assert_eq!(repo_oid_to_algop(r, &mapped, r.hash_algo()), Some(ours));
        // The converted contents have the converted name.
        let (ty, content) = r.objects().read_object(&mapped).unwrap();
        assert_eq!(gitcore::object_file::hash_object_file(compat, &content, ty), mapped, "{name}");
        assert_eq!(content, up.git(&["cat-file", ty.name(), &theirs]), "{name}");
    }

    // New objects, including one that another process adds to the map.
    let tree = up.text(&["rev-parse", "main:d"]);
    let extra = [CommitExtraHeader { key: b"HG:x".to_vec(), value: b"a\nb\n".to_vec() }];
    let parent = lookup_commit(r, &oid(r, &first)).unwrap();
    for (sign, extra) in [(None, &extra[..]), (Some(&b""[..]), &[])] {
        let made =
            commit_tree_extended(b"new\n", &oid(r, &tree), list_from([parent]), None, None, sign, extra).unwrap();
        let mapped = repo_oid_to_algop(r, &made, compat).unwrap();
        assert_eq!(up.text(&["rev-parse", &compat_flag, &made.to_string()]), mapped.to_string());
        if sign.is_some() {
            let expect = up.git_with(&["commit-tree", &tree, "-p", &first, "-S"], &[], b"new\n");
            assert_eq!(String::from_utf8(expect).unwrap().trim_end(), made.to_string());
        }
    }
    let blob = r.objects().write_object(b"ours", ObjectType::Blob).unwrap();
    let mapped = up.text(&["rev-parse", &compat_flag, &blob.to_string()]);
    assert_eq!(repo_oid_to_algop(r, &blob, compat).unwrap().to_string(), mapped);
    let blob = String::from_utf8(up.git_with(&["hash-object", "-w", "--stdin"], &[], b"theirs")).unwrap();
    let mapped = repo_oid_to_algop(r, &oid(r, blob.trim_end()), compat).unwrap();
    assert_eq!(up.text(&["rev-parse", &compat_flag, blob.trim_end()]), mapped.to_string());
    let unknown = get_oid_hex_any("1".repeat(r.hash_algo().hexsz()).as_bytes()).unwrap();
    assert_eq!(repo_oid_to_algop(r, &unknown, compat), None);

    // The maps are merged when objects leave the quarantine.
    let quarantine = tmp_objdir::create(r, "test", false).unwrap();
    let blob = r.objects().write_object(b"quarantined", ObjectType::Blob).unwrap();
    assert_eq!(quarantine.migrate(), 0);
    let mapped = up.text(&["rev-parse", &compat_flag, &blob.to_string()]);
    assert_eq!(repo_oid_to_algop(r, &blob, compat).unwrap().to_string(), mapped);
    up.text(&["rev-parse", &compat_flag, "main"]);
}

#[test]
fn conversion_sha1() {
    conversion("sha1", "sha256");
}

#[test]
fn conversion_sha256() {
    conversion("sha256", "sha1");
}

#[test]
fn temporary_object_directories() {
    let Some(up) = Repo::new("quarantine", "sha1") else { return };
    let r = up.open();
    assert_eq!(r.hash_algo(), HashAlgo::Sha1);
    let objects = up.dir.join(".git/objects");
    let quarantines = || {
        let entries = std::fs::read_dir(&objects).unwrap();
        entries.filter(|e| e.as_ref().unwrap().file_name().to_str().unwrap().starts_with("tmp_objdir-in-")).count()
    };
    let old = r.objects().write_object(b"old", ObjectType::Blob).unwrap();

    let t = tmp_objdir::create(r, "in", true).unwrap();
    assert!(r.disable_ref_updates.get());
    let new = r.objects().write_object(b"new", ObjectType::Blob).unwrap();
    let env: Vec<(String, String)> = t
        .env()
        .iter()
        .map(|e| {
            let (key, value) = std::str::from_utf8(e).unwrap().split_once('=').unwrap();
            (key.to_owned(), value.to_owned())
        })
        .collect();
    let env: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    for oid in [&old, &new] {
        assert!(r.objects().has_object(oid, 0));
        up.git_with(&["cat-file", "-e", &oid.to_string()], &env, b"");
    }
    assert!(!up.run("git", &["cat-file", "-e", &new.to_string()], &[], b"").status.success());
    assert_eq!(quarantines(), 1);
    t.discard_objects();
    assert_eq!(quarantines(), 1);
    assert_eq!(t.destroy(), 0);
    assert_eq!(quarantines(), 0);
    assert!(!r.disable_ref_updates.get());

    let t = tmp_objdir::create(r, "in", false).unwrap();
    let new = r.objects().write_object(b"new", ObjectType::Blob).unwrap();
    assert_eq!(t.migrate(), 0);
    assert_eq!((quarantines(), up.git(&["cat-file", "blob", &new.to_string()])), (0, b"new".to_vec()));
}
