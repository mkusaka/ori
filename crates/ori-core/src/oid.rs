use std::fmt;

use crate::Result;
use crate::hash::HashKind;

/// A Git object name. The hash kind travels with the bytes so no code path
/// assumes SHA-1 lengths.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId {
    kind: HashKind,
    bytes: [u8; 32],
}

impl ObjectId {
    pub fn from_bytes(kind: HashKind, raw: &[u8]) -> Result<Self> {
        if raw.len() != kind.size() {
            return Err("object id length mismatch".into());
        }
        let mut bytes = [0; 32];
        bytes[..raw.len()].copy_from_slice(raw);
        Ok(Self { kind, bytes })
    }

    pub fn from_hex(kind: HashKind, hex: &str) -> Result<Self> {
        if hex.len() != kind.size() * 2 {
            return Err(format!("invalid object name: {hex}").into());
        }
        Self::from_bytes(kind, &crate::hash::hex_decode(hex)?)
    }

    pub fn null(kind: HashKind) -> Self {
        Self {
            kind,
            bytes: [0; 32],
        }
    }

    pub fn is_null(&self) -> bool {
        self.as_bytes().iter().all(|&b| b == 0)
    }

    pub fn kind(&self) -> HashKind {
        self.kind
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.kind.size()]
    }

    pub fn to_hex(&self) -> String {
        crate::hash::hex_encode(self.as_bytes())
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({})", self.to_hex())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip_keeps_kind_length() {
        let sha1 = "ce013625030ba8dba906f756967f9e9ca394464a";
        let id = ObjectId::from_hex(HashKind::Sha1, sha1).unwrap();
        assert_eq!(id.to_hex(), sha1);
        assert_eq!(id.as_bytes().len(), 20);
        assert!(ObjectId::from_hex(HashKind::Sha256, sha1).is_err());
        assert!(ObjectId::null(HashKind::Sha256).is_null());
    }
}
