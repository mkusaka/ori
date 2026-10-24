/// IEEE CRC-32, as used by zlib and pack-index CRC tables.
#[cfg(test)]
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = crc32_start();
    for &byte in bytes {
        crc = crc32_update(crc, byte);
    }
    crc32_finish(crc)
}

pub(crate) const fn crc32_start() -> u32 {
    !0_u32
}

pub(crate) fn crc32_update(mut crc: u32, byte: u8) -> u32 {
    crc ^= u32::from(byte);
    for _ in 0..8 {
        crc = if crc & 1 == 1 {
            (crc >> 1) ^ 0xedb8_8320
        } else {
            crc >> 1
        };
    }
    crc
}

pub(crate) const fn crc32_finish(crc: u32) -> u32 {
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_zlib_crc32() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
}
