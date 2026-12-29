//! The zlib stream in a binary patch contains either a whole blob or
//! instructions in exactly the same representation as a pack delta.
use crate::{delta, loose::Decoder};
use fori_core::{Error, Result};
use std::io::Read;

pub struct BinaryPatch {
    data: Vec<u8>,
    delta: bool,
}
fn bad() -> Error {
    Error::corrupt("corrupt binary patch")
}
impl BinaryPatch {
    pub fn decode(compressed: &[u8], size: u64, delta: bool) -> Result<Self> {
        if size >= i32::MAX as u64 {
            return Err(bad());
        }
        let mut decoder = Decoder::new(compressed).take(size + 1);
        let mut data = Vec::new();
        decoder.read_to_end(&mut data).map_err(|_| bad())?;
        if data.len() as u64 != size || !decoder.into_inner().into_inner().is_empty() {
            return Err(bad());
        }
        if delta && delta::sizes(&mut data.as_slice())?.1 >= i32::MAX as u64 {
            return Err(bad());
        }
        Ok(Self { data, delta })
    }
    pub fn apply(&self, base: &[u8]) -> Result<Vec<u8>> {
        if !self.delta {
            return Ok(self.data.clone());
        }
        let mut out = Vec::new();
        delta::apply(base, &self.data, &mut out)?;
        Ok(out)
    }
}
