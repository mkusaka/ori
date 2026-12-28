use crate::{Peel, RefName};
use fori_core::{Error, HashKind, Id, Result};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target<H: HashKind> {
    Direct(Id<H>, Peel<H>),
    Symbolic(Vec<u8>),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Resolved<H: HashKind> {
    /// Terminal name, even when the branch is unborn.
    pub name: Vec<u8>,
    pub id: Option<Id<H>>,
    pub peel: Peel<H>,
}

pub type References<H> = BTreeMap<Vec<u8>, Target<H>>;

pub trait RefStore<H: HashKind> {
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>>;
    /// Raw references under refs/, including symbolic targets.
    fn scan(&self, prefix: &[u8]) -> Result<References<H>>;

    fn resolve(&self, name: RefName<'_>) -> Result<Resolved<H>> {
        let mut current = name.as_bytes().to_vec();
        // Git counts the final direct read towards SYMREF_MAXDEPTH.
        for _ in 0..5 {
            match self.read(RefName::new(&current)?)? {
                Some(Target::Symbolic(next)) => current = next,
                Some(Target::Direct(id, peel)) => return Ok(Resolved { name: current, id: Some(id), peel }),
                None => return Ok(Resolved { name: current, id: None, peel: Peel::Unknown }),
            }
        }
        Err(Error::corrupt("too many symbolic reference levels"))
    }
}
