//! Bitmap sidecars are optional. Verification must not silently turn a
//! damaged sidecar into an ordinary cache miss.
mod anchor;
mod write;
use fori_core::{Error, FileDigest, HashKind, Id, Result};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
pub use write::{
    BitmapEncoding, encode_bitmap, encode_bitmap_layer, encode_bitmap_rows, encode_grouped_bitmap,
    encode_grouped_bitmap_layer, encode_midx_bitmap_layer,
};

/// Only the file checksum is checked by fsck. Readers must additionally
/// validate the header and its binding to the exact pack or MIDX.
pub fn verify_checksum<H: HashKind>(path: &Path) -> Result<()> {
    let io = |e| Error::io("read bitmap", path, e);
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(io(err)),
    };
    let mut digest = H::File::default();
    let len = file.metadata().map_err(io)?.len();
    let body = len.checked_sub(H::LEN as u64).ok_or_else(|| Error::corrupt("short bitmap"))?;
    let mut input = file.by_ref().take(body);
    let mut buf = [0; 32768];
    loop {
        let n = input.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        digest.update(buf.get(..n).ok_or_else(|| Error::corrupt("bad bitmap length"))?);
    }
    let mut trailer = H::Bytes::default();
    file.read_exact(trailer.as_mut()).map_err(io)?;
    if Id::from_bytes(trailer.as_ref()) != Some(digest.finish()) || file.read(&mut buf).map_err(io)? != 0 {
        return Err(Error::corrupt("invalid bitmap checksum"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::{FileMode, Sha1, Sha256, TempFile};
    use std::io::Write;

    fn boundaries<H: HashKind>() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        assert!(verify_checksum::<H>(file.path()).is_err());
        let payload = [0x35; 32769];
        let mut digest = H::File::default();
        digest.update(&payload);
        file.write_all(&payload)?;
        file.write_all(digest.finish().as_bytes())?;
        verify_checksum::<H>(file.path())?;
        file.write_all(&[0])?;
        assert!(verify_checksum::<H>(file.path()).is_err());
        Ok(())
    }

    #[test]
    fn checksum_across_read_boundary() -> std::result::Result<(), Box<dyn std::error::Error>> {
        boundaries::<Sha1>()?;
        boundaries::<Sha256>()
    }
}
