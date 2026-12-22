//! Base85 encoding of binary patches. Ported from base85.c.

use crate::cstdlib::at;
use crate::usage::b;

/// The number of input bytes encoded on one line.
pub const BASE85_CHUNK_SIZE: usize = 52;

const EN85: &[u8; 85] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";

static DE85: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < EN85.len() {
        table[EN85[i] as usize] = i as u8 + 1;
        i += 1;
    }
    table
};

/// Decodes `dst.len()` bytes; returns -1 after reporting malformed input.
pub fn decode_85(dst: &mut [u8], buffer: &[u8]) -> i32 {
    let mut pos = 0;
    for out in dst.chunks_mut(4) {
        let mut acc = 0u32;
        for i in 0..5 {
            let ch = at(buffer, pos);
            pos += 1;
            let Some(de) = DE85[usize::from(ch)].checked_sub(1) else {
                return error!("invalid base85 alphabet {}", b(&[ch]));
            };
            let de = u32::from(de);
            if i < 4 {
                acc = acc * 85 + de;
                continue;
            }
            // Detect overflow.
            acc = match acc.checked_mul(85).and_then(|acc| acc.checked_add(de)) {
                Some(acc) => acc,
                None => return error!("invalid base85 sequence {}", b(&buffer[pos - 5..pos])),
            };
        }
        out.copy_from_slice(&acc.to_be_bytes()[..out.len()]);
    }
    0
}

fn encode_85(buf: &mut Vec<u8>, data: &[u8]) {
    for chunk in data.chunks(4) {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        let mut acc = u32::from_be_bytes(word);
        let mut out = [0; 5];
        for c in out.iter_mut().rev() {
            *c = EN85[(acc % 85) as usize];
            acc /= 85;
        }
        buf.extend_from_slice(&out);
    }
}

/// Split the provided data into chunks of at most 52 bytes. Each chunk is
/// base85-encoded into a line with the following format:
///  - Byte 0: encodes the chunk size (1-52) as a letter: 'A'-'Z' for 1-26
///    bytes, 'a'-'z' for 27-52 bytes.
///  - Bytes 1 onwards: base85-encoded data (up to 65 bytes).
///  - Followed by a newline.
///
/// The output callback is called once per line.
pub fn chunk_and_encode85(data: &[u8], mut output: impl FnMut(&[u8])) {
    for chunk in data.chunks(BASE85_CHUNK_SIZE) {
        let n = chunk.len() as u8;
        let mut line = vec![if n <= 26 { n + b'A' - 1 } else { n - 26 + b'a' - 1 }];
        encode_85(&mut line, chunk);
        line.push(b'\n');
        output(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let data: Vec<u8> = (0..200u8).map(|i| i.wrapping_mul(37)).collect();
        for len in 0..data.len() {
            let mut back = Vec::new();
            chunk_and_encode85(&data[..len], |line| {
                let n = if line[0] <= b'Z' { line[0] - b'A' + 1 } else { line[0] - b'a' + 27 };
                let start = back.len();
                back.resize(start + usize::from(n), 0);
                assert_eq!(decode_85(&mut back[start..], &line[1..]), 0);
            });
            assert_eq!(back, data[..len]);
        }
    }

    #[test]
    fn rejects_overflow_and_bad_alphabet() {
        assert_eq!(decode_85(&mut [0; 4], b"|NsC0"), 0);
        assert_eq!(decode_85(&mut [0; 4], b"|NsC1"), -1);
        assert_eq!(decode_85(&mut [0; 4], b"~~~~~"), -1);
        assert_eq!(decode_85(&mut [0; 4], b"ab\"de"), -1);
        assert_eq!(decode_85(&mut [0; 4], b"abc"), -1);
    }
}
