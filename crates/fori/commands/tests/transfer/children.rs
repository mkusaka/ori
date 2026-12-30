use super::{Decision, Plan, Prepared, Preview, Request, Row, Task};
use crate::{revision, submodule::children::context};
use fori_core::{Id, ObjectKind, Sha1};
use fori_net::session::push::Update;
use fori_repo::Repository;
use std::{collections::HashMap, fs};

#[test]
fn recursive_selection_binds_each_destination_to_its_preview() -> Result<(), Box<dyn std::error::Error>> {
    let mut preview = Preview::<Sha1>::default();
    let old = Id::parse("ab".repeat(20).as_bytes())?;
    let new = Id::parse("cd".repeat(20).as_bytes())?;
    let peer = Id::parse("ef".repeat(20).as_bytes())?;
    let main = b"refs/heads/main".as_slice();
    let topic = b"refs/heads/topic".as_slice();
    let row = |source, name, old, new| Row {
        source,
        peerless: false,
        change: Update { name, old, new },
        decision: Decision::Force,
        refusal: None,
    };
    let refs = HashMap::new();
    for changed in [
        vec![row(topic, main, old, peer)],
        vec![row(main, main, old, new)],
        vec![row(topic, topic, old, new)],
        vec![row(topic, main, peer, new)],
        vec![row(topic, main, old, new), row(main, topic, old, peer)],
        vec![],
    ] {
        preview.selection(&[row(topic, main, old, new)], &refs, true)?;
        assert!(preview.selection(&changed, &refs, false).is_err());
    }
    let mut rejected = row(topic, main, old, new);
    rejected.decision = Decision::Reject(b"stale info");
    preview.selection(&[rejected], &refs, true)?;
    assert!(preview.selection(&[row(topic, main, old, new)], &refs, false).is_err());
    preview.selection(&[row(b"", topic, old, Id::null())], &refs, true)?;
    assert!(preview.selection(&[row(b"", topic, peer, Id::null())], &refs, false).is_err());
    // Distinct URL advertisements and reordered rows, followed by a duplicate URL.
    preview.selection(&[row(topic, main, old, new), row(main, topic, peer, new)], &refs, true)?;
    preview.selection(&[row(topic, main, peer, new)], &refs, true)?;
    preview.selection(&[row(main, topic, peer, new), row(topic, main, old, new)], &refs, false)?;
    preview.selection(&[row(topic, main, new, new)], &refs, false)?;
    assert!(preview.selection(&[], &refs, false).is_err());
    Ok(())
}

#[test]
fn recursive_urls_keep_separate_previews_across_failed_targets() -> Result<(), Box<dyn std::error::Error>> {
    use super::super::{ExitStatus, Options, Receipts, push_many};
    let mut receipts = Receipts::default();
    let mut checks = Vec::new();
    let mut sent = Vec::new();
    let opts = Options::<Sha1> { recursion: super::Recursion::Demand, ..Options::default() };
    let targets = [b"first".as_slice(), b"failed", b"last"];
    let id = Id::parse("ab".repeat(20).as_bytes())?;
    let result = push_many(opts, targets.into_iter(), &mut receipts, &mut checks, false, |url, opts, _, saved| {
        let preview = saved.recursive.as_deref_mut().expect("recursive URL preview");
        if url == b"failed" {
            assert!(opts.preview);
            return Ok(ExitStatus::Failure);
        }
        let row = Row {
            source: b"refs/heads/main",
            peerless: false,
            change: Update { name: b"refs/heads/main", old: Id::null(), new: id },
            decision: if url == b"first" { Decision::Reject(b"stale info") } else { Decision::Force },
            refusal: None,
        };
        preview.selection(&[row], &HashMap::new(), opts.preview)?;
        if !opts.preview {
            sent.push(url);
        }
        Ok(ExitStatus::Success)
    })?;
    assert_eq!(result, ExitStatus::Failure);
    assert_eq!(sent, [targets[0], targets[2]]);
    assert!(checks.is_empty());
    Ok(())
}

#[test]
fn descendants_use_each_url_preflight_once() -> Result<(), Box<dyn std::error::Error>> {
    let mut preview = Preview::<Sha1>::default();
    let unexpected = || panic!("repeated descendant discovery");
    assert!(preview.descendants(false, unexpected).is_err());
    for spec in [b"first".as_slice(), b"second"] {
        let request = Request {
            name: Some(b"origin".to_vec()),
            specs: vec![spec.to_vec()],
            options: vec![b"forwarded".to_vec()],
            depth: 2,
        };
        let plan = Plan::Ready(Prepared { tasks: Vec::new(), checks: Vec::new(), request });
        assert!(preview.descendants(true, || Ok(plan))?.is_none());
    }
    for spec in [b"first".as_slice(), b"second"] {
        let Plan::Ready(plan) = preview.descendants(false, unexpected)?.ok_or("missing saved plan")? else {
            return Err("unexpected refusal".into());
        };
        assert_eq!(plan.request.specs, [spec]);
        assert_eq!(plan.request.options, [b"forwarded"]);
    }
    assert!(preview.descendants(false, unexpected).is_err());
    Ok(())
}

fn repositories(case: &str) -> std::io::Result<std::path::PathBuf> {
    let root = std::env::temp_dir().join(format!("fori-push-child-{case}-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let child = root.join("sub");
    for dir in [&root, &child] {
        let git = dir.join(".git");
        fs::create_dir_all(git.join("objects"))?;
        fs::create_dir_all(git.join("refs/heads"))?;
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n")?;
    }
    Ok(root)
}

#[test]
fn child_consumes_the_original_url_check_before_contact() -> Result<(), Box<dyn std::error::Error>> {
    let root = repositories("url")?;
    let child = root.join("sub");
    let mut sink = std::io::sink();
    let parent = context(Repository::discover_child(&root, &[])?, root.clone(), &[], &mut sink);
    fs::create_dir(child.join(".git/remotes"))?;
    let legacy = child.join(".git/remotes/origin");
    fs::write(&legacy, b"URL: ../original\n")?;
    let mut output = std::io::sink();
    let ctx = context(Repository::discover_child(&child, &[])?, child.clone(), &[], &mut output);
    let objects = ctx.objects::<Sha1>()?;
    let tree = objects.write(ObjectKind::Tree, b"")?;
    let id = objects.write(ObjectKind::Commit, format!("tree {tree}\n\nsubject\n").as_bytes())?;
    fs::write(child.join(".git/refs/heads/main"), format!("{id}\n"))?;
    let mut task = Task {
        path: b"sub".to_vec(),
        head: Some(revision::head(&ctx.repo.layout)?),
        repo: ctx.repo,
        preview: Preview { required: vec![id], ..Preview::default() },
        urls: vec![super::super::Check {
            name: b"../original".to_vec(),
            status: Ok(super::ExitStatus::Success),
            nested: super::super::Preflight { targets: Vec::new(), recursive: None },
        }],
    };
    let request =
        Request { name: Some(b"origin".to_vec()), specs: vec![b"main".to_vec()], options: Vec::new(), depth: 1 };
    for changed in ["URL: ../other\n", "URL: ../original\nURL: ../other\n"] {
        fs::write(&legacy, changed)?;
        let error = request.run(&parent, &mut task, false, false).unwrap_err();
        assert_eq!(error.to_string(), "push destination changed after preflight");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn child_preview_cannot_authorize_a_different_repository_state() -> Result<(), Box<dyn std::error::Error>> {
    let root = repositories("state")?;
    let child = root.join("sub");
    let mut sink = std::io::sink();
    let parent = context(Repository::discover_child(&root, &[])?, root.clone(), &[], &mut sink);
    let config = child.join(".git/config");
    let original = b"[remote \"origin\"]\nurl = ../peer\n";
    fs::write(&config, original)?;
    let repo = Repository::discover_child(&child, &[])?;
    let task = Task {
        path: b"sub".to_vec(),
        head: Some(revision::head::<Sha1>(&repo.layout)?),
        repo,
        preview: Default::default(),
        urls: Vec::new(),
    };
    task.open(&parent)?;
    fs::write(&config, b"[remote \"origin\"]\nurl = ../other\n")?;
    assert!(task.open(&parent).is_err());
    fs::write(&config, b"[remote \"origin\"]\nurl = ../peer\n# comment\n")?;
    task.open(&parent)?;
    fs::write(child.join(".git/HEAD"), b"ref: refs/heads/other\n")?;
    assert!(task.open(&parent).is_err());
    fs::write(child.join(".git/HEAD"), b"ref: refs/heads/main\n")?;
    fs::write(child.join(".git/refs/heads/main"), format!("{}\n", "ab".repeat(20)))?;
    assert!(task.open(&parent).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
