use super::*;

#[test]
fn batched_promisor_blobs_still_check_stored_types() -> Result<()> {
    use fori_core::{Sha1, hash_object};
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let store = ObjectStore::<Sha1>::open(root.path(), &Default::default())?;
    let boundary = Boundary { path: PathBuf::new(), original: Vec::new(), current: BTreeSet::new(), additions: None };
    let missing = hash_object(ObjectKind::Blob, b"missing")?;
    let blob = store.write(ObjectKind::Blob, b"present")?;
    let mut tree = b"100644 file\0".to_vec();
    tree.extend_from_slice(blob.as_bytes());
    let tree = store.write(ObjectKind::Tree, &tree)?;
    let mut links = boundary.links(&store);
    links.batch_blobs();
    links.check(&missing, ObjectKind::Blob)?;
    assert!(links.check(&missing, ObjectKind::Tree).is_err());
    links.check(&blob, ObjectKind::Blob)?;
    links.finish_blobs(&store)?;
    links.batch_blobs();
    links.check(&tree, ObjectKind::Blob)?;
    assert!(links.finish_blobs(&store).is_err());
    Ok(())
}

#[test]
fn only_complete_linear_received_paths_reach_external_stops() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let store = ObjectStore::<H>::standalone()?;
        let id = |byte| Id::<H>::from_bytes(&vec![byte; H::LEN]).expect("full width");
        let boundary =
            Boundary { path: PathBuf::new(), original: Vec::new(), current: BTreeSet::new(), additions: None };
        let send = |links: &mut Links<'_, H>, child, parents: &[u8]| {
            let mut body = format!("tree {}\n", id(250));
            for &parent in parents {
                body.push_str(&format!("parent {}\n", id(parent)));
            }
            body.push_str("author A <a@example.org> 1 +0000\ncommitter A <a@example.org> 1 +0000\n\nx\n");
            links.received(id(child), ObjectKind::Commit, Some(body.as_bytes()));
        };
        let tip = id(1);
        let stop = id(4);
        let start = || {
            let mut links = boundary.links(&store);
            links.track(&[tip]);
            links.frontier.as_mut().expect("tracking").insert((stop, Some(ObjectKind::Commit)));
            links
        };
        let mut links = start();
        send(&mut links, 3, &[4]);
        send(&mut links, 1, &[2]);
        send(&mut links, 7, &[4]);
        assert_eq!(links.linear_stop(tip, &[stop]), None);
        send(&mut links, 2, &[3]);
        assert_eq!(links.linear_stop(tip, &[stop]), Some(stop));
        assert_eq!(links.linear_stop(tip, &[id(7)]), None);
        assert_eq!(links.linear_stop(tip, &[id(2), stop]), None);
        links.frontier.as_mut().expect("tracking").remove(&(stop, Some(ObjectKind::Commit)));
        assert_eq!(links.linear_stop(tip, &[stop]), None);
        for parents in [&[3, 3][..], &[3, 4], &[4, 3], &[1], &[]] {
            let mut links = start();
            send(&mut links, 1, &[2]);
            send(&mut links, 2, parents);
            send(&mut links, 3, &[4]);
            assert_eq!(links.linear_stop(tip, &[stop]), None);
        }
        let mut links = start();
        for n in 1..=96 {
            send(&mut links, n, &[n + 1]);
        }
        assert_eq!(links.parents.len(), MAX_CHAIN);
        assert_eq!(links.linear_stop(tip, &[stop]), None);
        let mut broken = start();
        send(&mut broken, 1, &[2]);
        send(&mut broken, 2, &[4]);
        broken.received(id(5), ObjectKind::Commit, Some(b"invalid"));
        assert_eq!(broken.linear_stop(tip, &[stop]), None);
        let cut =
            Boundary { path: PathBuf::new(), original: vec![id(2)], current: BTreeSet::from([id(2)]), additions: None };
        let mut links = cut.links(&store);
        links.track(&[tip]);
        links.frontier.as_mut().expect("tracking").insert((stop, Some(ObjectKind::Commit)));
        for n in 1..4 {
            send(&mut links, n, &[n + 1]);
        }
        assert_eq!(links.linear_stop(tip, &[stop]), None);
        Ok(())
    }
    check::<fori_core::Sha1>()?;
    check::<fori_core::Sha256>()
}
