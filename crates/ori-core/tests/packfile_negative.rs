use std::io::Cursor;
use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use ori_core::hash::HashKind;
use ori_core::object::ObjectKind;
use ori_core::packfile::{PackInputObject, PackParser, PackWriteOptions, PackWriter};

fn finish_pack(mut pack: Vec<u8>, hash: HashKind) -> Vec<u8> {
    let checksum = hash.digest(&pack);
    pack.extend_from_slice(&checksum);
    pack
}

fn malformed_ofs_pack() -> Vec<u8> {
    let mut pack = Vec::from(&b"PACK\0\0\0\x02\0\0\0\x01"[..]);
    pack.extend_from_slice(&[0x62, 0x7f]); // two-byte delta, impossible backward distance
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&[0, 0]).unwrap();
    pack.extend_from_slice(&encoder.finish().unwrap());
    finish_pack(pack, HashKind::Sha1)
}

#[test]
fn rejects_truncated_pack_bad_trailer_and_invalid_delta_base() {
    let object = PackInputObject::new(ObjectKind::Blob, b"small object".to_vec());
    let valid = PackWriter::new(HashKind::Sha1, PackWriteOptions::default())
        .write(&[object])
        .unwrap()
        .bytes;
    assert!(
        PackParser::new(HashKind::Sha1)
            .parse(Cursor::new(&valid[..valid.len() - 3]), |_| Ok(None))
            .is_err()
    );

    let mut bad_trailer = valid;
    *bad_trailer.last_mut().unwrap() ^= 0x80;
    assert!(
        PackParser::new(HashKind::Sha1)
            .parse(Cursor::new(bad_trailer), |_| Ok(None))
            .is_err()
    );

    assert!(
        PackParser::new(HashKind::Sha1)
            .parse(Cursor::new(malformed_ofs_pack()), |_| Ok(None))
            .is_err()
    );
}

#[test]
fn rejects_pack_object_size_overflow() {
    let mut pack = Vec::from(&b"PACK\0\0\0\x02\0\0\0\x01"[..]);
    pack.push(0xbf); // blob type with a continued 4-bit size
    pack.extend(std::iter::repeat_n(0xff, 12));
    pack.push(0);
    let pack = finish_pack(pack, HashKind::Sha1);
    assert!(
        PackParser::new(HashKind::Sha1)
            .parse(Cursor::new(pack), |_| Ok(None))
            .is_err()
    );
}
