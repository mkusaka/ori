//! The reftable backend. Ported from refs/reftable-backend.c.
use super::Refs;
use crate::repository::Repository;

pub(crate) fn reftable_be_init(
    _repo: &'static Repository,
    _payload: Option<&[u8]>,
    _gitdir: &[u8],
    _flags: u32,
) -> Refs {
    die!("not ported: the reftable backend of references")
}
