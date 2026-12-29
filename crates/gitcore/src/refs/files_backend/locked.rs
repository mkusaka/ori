//! Split A to B, then check B with both locks held. Acquisition, name-to-lock
//! lookup and release are outside this harness.
use super::*;

fn null_oid(_: &RefTransaction) -> ObjectId {
    HashAlgo::Sha1.null_oid()
}

fn lock(name: u8, old_oid: ObjectId) -> RefLock {
    RefLock { ref_name: vec![name], lk: LockFile::new(), old_oid, count: 1 }
}

crate::proofs::reporting! {
    // As for s09_old_value, memcmp may visit all 32 storage bytes.
    #[kani::unwind(34)]
    #[kani::stub(crate::refs::internal::RefTransaction::null_oid, null_oid)]
    #[kani::stub(crate::strbuf::addf, crate::proofs::addf)]
    fn s09_split() {
        let refs: Refs = crate::proofs::never_read();
        let mut tx = refs.transaction_begin(0);
        tx.updates.reserve_exact(2);
        tx.refnames.items.reserve_exact(2);
        let expected = ObjectId::from_raw(&[2; 20], HashAlgo::Sha1);
        let matches: bool = kani::any();
        let actual = if matches { expected } else { ObjectId::from_raw(&[3; 20], HashAlgo::Sha1) };
        tx.add_update(&NewUpdate {
            refname: b"A", flags: REF_HAVE_OLD | REF_SKIP_CREATE_REFLOG, old_oid: Some(&expected),
            new_oid: None, peeled: None, new_target: None, old_target: None, committer_info: None, msg: None,
        });
        let mut err = Vec::new();
        let mut locks = std::mem::ManuallyDrop::new([Some(lock(b'A', null_oid(&tx))), Some(lock(b'B', actual))]);
        tx.updates[0].lock = Some(0);
        tx.updates[0].type_ = REF_ISSYMREF;
        assert!(split_symref_update(&mut tx, 0, b"B", &mut err).is_ok());
        assert!(tx.updates.len() == 2 && tx.updates[1].parent_update == Some(0));
        assert!(tx.updates[1].refname == held_lock(&mut *locks, 1).ref_name);
        tx.updates[1].lock = Some(1);
        let result = check_locked_oid(&tx, 1, &mut *locks, 1, b"", &mut err);
        assert!(result.is_ok() == matches, "compare under appended lock");
        let parent = held_lock(&mut *locks, 0);
        assert!(parent.old_oid == if matches { expected } else { null_oid(&tx) }, "propagate only on success");
        kani::cover!(result.is_ok(), "target matches");
        kani::cover!(result.is_err(), "target differs");
        kani::cover!(true, "the end is reached");
    }
}
