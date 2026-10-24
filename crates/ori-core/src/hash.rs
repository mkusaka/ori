use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HashKind {
    Sha1,
    Sha256,
}

impl HashKind {
    pub fn size(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }

    pub fn digest(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => Sha1::digest(bytes).to_vec(),
            Self::Sha256 => Sha256::digest(bytes).to_vec(),
        }
    }
}

pub fn hex_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdef";
    let mut hex = String::with_capacity(input.len() * 2);
    for &b in input {
        hex.push(ALPHABET[(b >> 4) as usize] as char);
        hex.push(ALPHABET[(b & 0x0f) as usize] as char);
    }
    hex
}

pub fn hex_decode(input: &str) -> Result<Vec<u8>> {
    if !input.len().is_multiple_of(2) {
        return Err("odd-length hexadecimal object id".into());
    }
    let mut result = Vec::with_capacity(input.len() / 2);
    for part in input.as_bytes().as_chunks::<2>().0 {
        let hi = (part[0] as char).to_digit(16).ok_or("invalid object id")?;
        let lo = (part[1] as char).to_digit(16).ok_or("invalid object id")?;
        result.push(((hi << 4) | lo) as u8);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_git_blob_hash() {
        let headered = b"blob 6\0hello\n";
        assert_eq!(
            hex_encode(&HashKind::Sha1.digest(headered)),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }

    #[test]
    fn hex_round_trip() {
        let raw = vec![0, 1, 15, 16, 128, 255];
        assert_eq!(hex_decode(&hex_encode(&raw)).unwrap(), raw);
    }
}
