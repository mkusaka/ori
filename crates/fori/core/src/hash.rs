use std::fmt::{self, Debug};
use std::hash::Hash;

use sha1::Digest as _;

use crate::{Error, Reason, Result};

/// The hash of a repository as a type, chosen once when the repository is opened.
pub trait HashKind: Copy + Ord + Hash + Debug + Default + Send + Sync + 'static {
    /// `[u8; LEN]`.
    type Bytes: Copy + Ord + Hash + Default + Send + Sync + AsRef<[u8]> + AsMut<[u8]>;
    /// For names of objects and data from outside: SHA-1 looks for collision attacks.
    type Object: ObjectDigest<Self>;
    /// For checksums of files that only guard against accidents, such as the index: as fast as possible.
    type File: FileDigest<Self>;
    const FORMAT: Format;
    const LEN: usize;
}

pub trait ObjectDigest<H: HashKind>: Default + Clone + Send {
    fn update(&mut self, data: &[u8]);
    fn finish(self) -> Result<Id<H>>;
}

pub trait FileDigest<H: HashKind>: Default + Clone + Send {
    fn update(&mut self, data: &[u8]);
    fn finish(self) -> Id<H>;
}

/// The hash of a repository as a value, as `extensions.objectFormat` has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Sha1,
    Sha256,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }

    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"sha1" => Some(Self::Sha1),
            b"sha256" => Some(Self::Sha256),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Sha1;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Sha256;

impl HashKind for Sha1 {
    type Bytes = [u8; 20];
    type Object = sha1dc::Hasher;
    type File = sha1::Sha1;
    const FORMAT: Format = Format::Sha1;
    const LEN: usize = 20;
}

impl HashKind for Sha256 {
    type Bytes = [u8; 32];
    type Object = sha2::Sha256;
    type File = sha2::Sha256;
    const FORMAT: Format = Format::Sha256;
    const LEN: usize = 32;
}

impl ObjectDigest<Sha1> for sha1dc::Hasher {
    fn update(&mut self, data: &[u8]) {
        self.update(data);
    }

    fn finish(self) -> Result<Id<Sha1>> {
        self.finalize().map(|digest| Id(digest.into())).map_err(|_| Reason::Collision.into())
    }
}

impl ObjectDigest<Sha256> for sha2::Sha256 {
    fn update(&mut self, data: &[u8]) {
        sha2::Digest::update(self, data);
    }

    fn finish(self) -> Result<Id<Sha256>> {
        Ok(Id(self.finalize().into()))
    }
}

impl FileDigest<Sha1> for sha1::Sha1 {
    fn update(&mut self, data: &[u8]) {
        sha1::Digest::update(self, data);
    }

    fn finish(self) -> Id<Sha1> {
        Id(self.finalize().into())
    }
}

impl FileDigest<Sha256> for sha2::Sha256 {
    fn update(&mut self, data: &[u8]) {
        sha2::Digest::update(self, data);
    }

    fn finish(self) -> Id<Sha256> {
        Id(self.finalize().into())
    }
}

/// The name of an object, or a checksum of the same kind.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Id<H: HashKind>(H::Bytes);

/// The name is a hash already; its first bytes are enough for a table.
impl<H: HashKind> Hash for Id<H> {
    fn hash<S: std::hash::Hasher>(&self, state: &mut S) {
        state.write_u64(self.as_bytes().first_chunk().map_or(0, |bytes| u64::from_ne_bytes(*bytes)));
    }
}

impl<H: HashKind> Id<H> {
    /// All zero: "no object" in references and in the index.
    pub fn null() -> Self {
        Self(H::Bytes::default())
    }

    pub fn is_null(&self) -> bool {
        self.as_bytes().iter().all(|&b| b == 0)
    }

    /// `None` unless there are exactly `H::LEN` bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != H::LEN {
            return None;
        }
        let mut id = H::Bytes::default();
        id.as_mut().copy_from_slice(bytes);
        Some(Self(id))
    }

    /// `None` unless there are exactly `2 * H::LEN` hexadecimal digits, in either case as in Git.
    pub fn from_hex(digits: &[u8]) -> Option<Self> {
        if digits.len() != 2 * H::LEN {
            return None;
        }
        let mut id = H::Bytes::default();
        // Test the accumulated high bits once per name. Testing after
        // shifting would lose the invalid marker on the high nibble.
        let mut check = 0;
        for (byte, &[high, low]) in id.as_mut().iter_mut().zip(digits.as_chunks().0) {
            let hi = *HEX_VALUE.get(usize::from(high))?;
            let lo = *HEX_VALUE.get(usize::from(low))?;
            check |= hi | lo;
            *byte = hi << 4 | lo;
        }
        (check < 16).then_some(Self(id))
    }

    pub fn parse(digits: &[u8]) -> Result<Self> {
        Self::from_hex(digits).ok_or_else(|| Error::corrupt("malformed object name"))
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    pub fn hex(&self) -> Hex {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut hex = Hex { digits: [0; 64], len: 2 * H::LEN };
        for (pair, byte) in hex.digits.as_chunks_mut().0.iter_mut().zip(self.as_bytes()) {
            *pair = [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]];
        }
        hex
    }

    /// The error that this object is not there.
    pub fn missing(&self) -> Error {
        Reason::Missing(self.to_string()).into()
    }
}

const HEX_VALUE: [u8; 256] = {
    let mut values = [u8::MAX; 256];
    let mut i = 0;
    while i < 256 {
        values[i] = match i as u8 {
            c @ b'0'..=b'9' => c - b'0',
            c @ b'a'..=b'f' => c - b'a' + 10,
            c @ b'A'..=b'F' => c - b'A' + 10,
            _ => u8::MAX,
        };
        i += 1;
    }
    values
};

impl<H: HashKind> fmt::Display for Id<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.hex().as_str())
    }
}

impl<H: HashKind> Debug for Id<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The digits of an ID, without a block of memory of their own.
#[derive(Clone, Copy)]
pub struct Hex {
    digits: [u8; 64],
    len: usize,
}

impl Hex {
    pub fn as_bytes(&self) -> &[u8] {
        &self.digits[..self.len]
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<H: HashKind>() {
        let bytes: Vec<u8> = (0..H::LEN as u8).map(|i| i.wrapping_mul(37)).collect();
        let id = Id::<H>::from_bytes(&bytes).unwrap();
        assert_eq!(Id::from_hex(id.hex().as_bytes()), Some(id));
        assert_eq!(Id::from_hex(id.to_string().to_uppercase().as_bytes()), Some(id));
        assert_eq!(id.hex().as_bytes().len(), 2 * H::LEN);
        assert_eq!(Id::<H>::from_bytes(&bytes[1..]), None);
        assert_eq!(Id::<H>::from_hex(&id.hex().as_bytes()[2..]), None);
        let mut wrong = id.hex().as_bytes().to_vec();
        wrong[3] = b'g';
        assert_eq!(Id::<H>::from_hex(&wrong), None);
        assert!(Id::<H>::null().is_null() && !id.is_null());
    }

    #[test]
    fn hexadecimal_digits_and_back() {
        round_trip::<Sha1>();
        round_trip::<Sha256>();
    }

    #[test]
    fn every_hex_position_rejects_non_digits() {
        fn check<H: HashKind>() {
            let mut digits = vec![b'0'; 2 * H::LEN];
            for pos in 0..digits.len() {
                for c in 0..=u8::MAX {
                    digits[pos] = c;
                    let id = Id::<H>::from_hex(&digits);
                    assert_eq!(id.is_some(), c.is_ascii_hexdigit());
                    if let Some(id) = id {
                        assert_eq!(id.hex().as_bytes()[pos], c.to_ascii_lowercase());
                    }
                }
                digits[pos] = b'0';
            }
        }
        check::<Sha1>();
        check::<Sha256>();
    }

    #[test]
    fn both_digests_of_sha1_agree() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(i) >> 7) as u8).collect();
        for len in [0, 1, 55, 56, 63, 64, 65, 4096, data.len()] {
            let (mut object, mut file) = (<Sha1 as HashKind>::Object::default(), <Sha1 as HashKind>::File::default());
            for part in data[..len].chunks(977) {
                ObjectDigest::update(&mut object, part);
                FileDigest::update(&mut file, part);
            }
            assert_eq!(object.finish().unwrap(), file.finish());
        }
    }
}
