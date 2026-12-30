//! Bound EWAH runs and literals by the declared bitmap size before expanding them.
use super::decode::bad;
use fori_core::{Error, Result};

mod decode;
mod dirty;
mod encode;
pub(super) mod evidence;
mod expand;
mod extension;
mod frame;
mod fsmn;
pub(super) mod marker;
pub(super) mod slot;
mod stream;
pub(super) use slot::set;

fn long(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.try_into().ok()?))
}

pub(super) fn bitmap(data: &mut &[u8], limit: usize) -> Result<Vec<u64>> {
    decode::bitmap(data, limit, u32::from_be_bytes, long).ok_or_else(bad)
}

pub(super) fn mark(words: &mut Vec<u64>, pos: usize) -> Result<()> {
    slot::mark(words, pos).ok_or_else(bad)
}

// Match Git's ewah_set stream: runs of zero or full words followed by
// literal words. The last field points to the final run marker.
pub(super) fn write(out: &mut Vec<u8>, words: &[u64]) -> Result<()> {
    encode::write(out, words, u32::to_be_bytes, u64::to_be_bytes).ok_or_else(bad)
}

pub(super) struct Monitor {
    pub(super) version: u32,
    pub(super) token: Vec<u8>,
    dirty: Vec<u64>,
}
impl Monitor {
    pub(super) fn baseline(token: &[u8], count: usize) -> Result<Self> {
        if token.contains(&0) || token.len() > 65535 {
            return Err(Error::invalid("invalid FSMN token"));
        }
        Ok(Self { version: 2, token: token.to_vec(), dirty: super::changes::event::baseline(count) })
    }
    pub(super) fn charge(&mut self, count: usize, remaining: &mut usize, exact: usize, below: usize) -> bool {
        super::changes::event::charge(&mut self.dirty, count, remaining, exact, below)
    }
    pub(super) fn inherit(&mut self, before: &Self) {
        evidence::inherit(&mut self.dirty, &before.dirty);
    }
    pub(super) fn invalidate(&mut self, pos: usize) -> Result<()> {
        evidence::update(&mut self.dirty, pos, true).ok_or_else(bad)
    }
    pub(super) fn checked(&mut self, pos: usize) -> Result<()> {
        evidence::update(&mut self.dirty, pos, false).ok_or_else(bad)
    }
    pub(super) fn parse(data: &[u8], count: usize) -> Result<Self> {
        let (token, dirty) =
            fsmn::parse(data, count, |s| memchr::memchr(0, s), u32::from_be_bytes, long).map_err(|e| match e {
                fsmn::Failure::Invalid => bad(),
                fsmn::Failure::Version => Error::unsupported("fsmonitor version"),
            })?;
        let (version, token) = match token {
            fsmn::Token::Timestamp(b) => (1, long(b).ok_or_else(bad)?.to_string().into_bytes()),
            fsmn::Token::Opaque(b) => (2, b.to_vec()),
        };
        Ok(Self { version, token, dirty })
    }
    pub(super) fn valid(&self, pos: usize) -> bool {
        !set(&self.dirty, pos)
    }
    // Copy a run at a new bit offset. Work is proportional to bitmap words,
    // not to index entries, even for a large clean prefix.
    pub(super) fn copy(&self, words: &mut Vec<u64>, src: usize, dst: usize, len: usize) {
        dirty::copy(&self.dirty, words, src, dst, len);
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, dirty: &[u64]) -> Result<()> {
        extension::write(out, &self.token, dirty, u32::to_be_bytes, u64::to_be_bytes).ok_or_else(bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_acceptance_tracks_the_final_word_and_marker() -> Result<()> {
        // Construct the wire fields directly, independently of the EWAH writer.
        let parse = |bits: u32, first: u64, second: u64, last: u32| {
            let mut bytes = bits.to_be_bytes().to_vec();
            bytes.extend_from_slice(&2u32.to_be_bytes());
            bytes.extend_from_slice(&first.to_be_bytes());
            bytes.extend_from_slice(&second.to_be_bytes());
            bytes.extend_from_slice(&last.to_be_bytes());
            bitmap(&mut bytes.as_slice(), 128)
        };
        for bits in 1..=64 {
            let literal = u64::MAX >> (64 - bits);
            assert_eq!(parse(bits, 1 << 33, 0, 0)?, [0]);
            assert_eq!(parse(bits, 1 << 33, literal, 0)?, [literal]);
            if bits < 64 {
                assert!(parse(bits, 1 << 33, 1 << bits, 0).is_err());
            }
            assert_eq!(parse(bits + 64, 3, 2, 1)?, [u64::MAX, 0]);
        }
        assert!(parse(64, 3, 2, 1).is_err());
        assert!(parse(65, 3, 2, 0).is_err());
        assert!(parse(65, 2, 3, 1).is_err());
        Ok(())
    }

    #[test]
    fn empty_markers_and_literal_words_keep_their_distinct_positions() -> Result<()> {
        // A literal can itself look like a marker. The empty final marker still counts.
        let literal = marker::pack(3, 2, true);
        let encoded = [0, marker::pack(1, 2, true), literal, 7, marker::pack(1, 0, false), 0];
        let mut data = Vec::new();
        data.extend_from_slice(&256u32.to_be_bytes());
        data.extend_from_slice(&6u32.to_be_bytes());
        for word in encoded {
            data.extend_from_slice(&word.to_be_bytes());
        }
        for wrong in [0u32, 1, 2, 3, 4, 6] {
            let mut invalid = data.clone();
            invalid.extend_from_slice(&wrong.to_be_bytes());
            assert!(bitmap(&mut invalid.as_slice(), 256).is_err());
        }
        data.extend_from_slice(&5u32.to_be_bytes());
        assert_eq!(bitmap(&mut data.as_slice(), 256)?, [u64::MAX, literal, 7, 0]);
        Ok(())
    }

    #[test]
    fn bitmap_frame_consumes_only_complete_fields() -> Result<()> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x01020304u32.to_be_bytes());
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend(0..16);
        bytes.extend_from_slice(&1u32.to_be_bytes());
        for n in 0..bytes.len() {
            let mut data = &bytes[..n];
            assert!(frame::read(&mut data, 0x01020304).is_none());
            let consumed = match n {
                0..4 => 0,
                4..8 => 4,
                8..24 => 8,
                _ => 24,
            };
            assert_eq!(data, &bytes[consumed..n]);
        }
        bytes.push(99);
        let mut data = bytes.as_slice();
        assert!(frame::read(&mut data, 0x01020303).is_none());
        assert_eq!(data, &bytes[8..]);
        let mut data = bytes.as_slice();
        let f = frame::read(&mut data, 0x01020304).ok_or_else(bad)?;
        assert_eq!((f.bits, f.words, f.encoded, u32::from_be_bytes(f.last)), (0x01020304, 2, &bytes[8..24], 1));
        assert_eq!(data, &[99]);
        Ok(())
    }

    #[test]
    fn a_marker_needs_room_for_both_run_and_literals_before_expansion() {
        let control = marker::pack(2, 1, true);
        let input = [0; 9];
        assert!(marker::decode(control, 1, 4, &input[..7]).is_none());
        assert!(marker::decode(control, 1, 3, &input).is_none());
        assert!(marker::decode(control, usize::MAX - 2, usize::MAX, &input).is_none());
        assert_eq!(marker::decode(control, 1, 4, &input), Some((3, u64::MAX, &input[..8], &input[8..])));
    }

    #[test]
    fn bitmap_writer_omits_clean_tails_without_dropping_internal_zero_runs() -> Result<()> {
        for (words, kept, bits) in [
            (&[0, 0, 0, 0, 0, 0], 0, 0u32),
            (&[1, 0, 0, 0, 0, 0], 1, 1),
            (&[0, u64::MAX, 0, 0, 0, 0], 2, 128),
            (&[u64::MAX, 0, 0, 7, 0, 0], 4, 195),
            (&[0, 7, u64::MAX, u64::MAX, 1 << 63, 0], 5, 320),
        ] {
            let mut bytes = Vec::new();
            write(&mut bytes, words)?;
            let mut canonical = Vec::new();
            write(&mut canonical, &words[..kept])?;
            assert_eq!(bytes, canonical);
            assert_eq!(bytes[..4], bits.to_be_bytes());
            bytes.extend_from_slice(b"next");
            let mut data = bytes.as_slice();
            assert_eq!(bitmap(&mut data, bits as usize)?, words[..kept]);
            assert_eq!(data, b"next");
        }
        Ok(())
    }

    #[test]
    fn bitmap_reader_preserves_explicit_clean_words_and_stops_at_the_trailer() -> Result<()> {
        // Literal zero and all-ones words need not be encoded as fills.
        let mut bytes = 320u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(&5u32.to_be_bytes());
        for word in [(3u64 << 33) | 3, 0, u64::MAX, 0x0123_4567_89ab_cdef, 2] {
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        bytes.extend_from_slice(&4u32.to_be_bytes());
        let end = bytes.len();
        write(&mut bytes, &[7])?;
        let mut data = bytes.as_slice();
        assert_eq!(bitmap(&mut data, 320)?, [u64::MAX, 0, u64::MAX, 0x0123_4567_89ab_cdef, 0]);
        assert_eq!(data, &bytes[end..]);
        assert!(bitmap(&mut data, 2).is_err());
        assert_eq!(data, &bytes[end + 8..]);

        bytes[end - 1] = 3; // A literal cannot be the final marker.
        let mut data = bytes.as_slice();
        assert!(bitmap(&mut data, 320).is_err());
        assert_eq!(bitmap(&mut data, 3)?, [7]);
        assert!(data.is_empty());
        Ok(())
    }

    #[test]
    fn bitmap_counts_and_last_marker_are_relative_to_each_appended_frame() -> Result<()> {
        let a = 0x0123_4567_89ab_cdef;
        let b = 0xfedc_ba98_7654_3210;
        let words = [a, b, 0, u64::MAX, 0, 0, a, b, u64::MAX];
        let mut bytes = b"odd".to_vec();
        write(&mut bytes, &[])?;
        let prefix = bytes.clone();
        write(&mut bytes, &words)?;
        assert_eq!(&bytes[..prefix.len()], prefix);
        let mut expected = 576u32.to_be_bytes().to_vec();
        expected.extend_from_slice(&9u32.to_be_bytes());
        // The last group is a pure fill after two literals, not the last literal.
        for word in [2u64 << 33, a, b, 2, 3, (2 << 33) | 4, a, b, 3] {
            expected.extend_from_slice(&word.to_be_bytes());
        }
        expected.extend_from_slice(&8u32.to_be_bytes());
        assert_eq!(&bytes[prefix.len()..], expected);
        let mut input = &bytes[3..];
        assert!(bitmap(&mut input, 0)?.is_empty());
        assert_eq!(bitmap(&mut input, 576)?, words);
        assert!(input.is_empty());
        Ok(())
    }

    #[test]
    fn mixed_runs_end_at_the_declared_bit_and_leave_the_next_bitmap() -> Result<()> {
        let words = [u64::MAX, u64::MAX, 5, 0, 1];
        let mut data = Vec::new();
        write(&mut data, &words)?;
        let mut expected = 257u32.to_be_bytes().to_vec();
        expected.extend_from_slice(&4u32.to_be_bytes());
        // Two one words, a literal, one zero word, a final one-bit literal.
        for word in [(1u64 << 33) | 5, 5, (1 << 33) | 2, 1] {
            expected.extend_from_slice(&word.to_be_bytes());
        }
        expected.extend_from_slice(&2u32.to_be_bytes());
        assert_eq!(data, expected);
        write(&mut data, &[])?;
        let mut input = data.as_slice();
        assert_eq!(bitmap(&mut input, 257)?, words);
        assert!(bitmap(&mut input, 0)?.is_empty());
        assert!(input.is_empty());
        assert!(bitmap(&mut data.as_slice(), 256).is_err());
        // Point to the first marker, set an unused high bit or exceed the word budget.
        for (at, byte) in [(43, 0), (39, 3), (27, 4)] {
            let mut damaged = data.clone();
            damaged[at] = byte;
            assert!(bitmap(&mut damaged.as_slice(), 257).is_err());
        }
        // A literal cannot borrow bytes from the marker pointer or following bitmap.
        data[7] = 3;
        assert!(bitmap(&mut data.as_slice(), 257).is_err());
        Ok(())
    }

    #[test]
    fn relocated_runs_preserve_prior_flags_and_omit_clean_tails() -> Result<()> {
        let m = Monitor { version: 2, token: vec![], dirty: vec![0x81, 1 << 63, 0x55] };
        for (src, dst, len) in [(0, 64, 64), (7, 63, 130), (63, 1, 195), (128, 127, 1), (192, 129, 64), (0, 2, 0)] {
            let mut output = Vec::new();
            mark(&mut output, dst - 1)?;
            m.copy(&mut output, src, dst, len);
            for i in 0..dst + len + 64 {
                let expected = i == dst - 1 || (dst..dst + len).contains(&i) && !m.valid(src + i - dst);
                assert_eq!(set(&output, i), expected, "src={src} dst={dst} len={len} i={i}");
            }
            assert_ne!(output.last(), Some(&0));
        }
        Ok(())
    }

    #[test]
    fn monitor_writer_counts_only_its_payload_and_uses_relocated_dirty_bits() -> Result<()> {
        let mut legacy = 1u32.to_be_bytes().to_vec();
        legacy.extend_from_slice(&1234u64.to_be_bytes());
        legacy.extend_from_slice(&20u32.to_be_bytes());
        write(&mut legacy, &[])?;
        for monitor in [Monitor::parse(&legacy, 0)?, Monitor::baseline(b"", 0)?, Monitor::baseline(b"\xffnew", 0)?] {
            let mut out = b"odd".to_vec();
            monitor.write(&mut out, &[0, 2, 0])?;
            let mut expected = b"oddFSMN".to_vec();
            // A zero run and one literal share a marker: 12 framing bytes + 16 bytes.
            expected.extend_from_slice(&(37 + monitor.token.len() as u32).to_be_bytes());
            expected.extend_from_slice(&2u32.to_be_bytes());
            expected.extend_from_slice(&monitor.token);
            expected.push(0);
            expected.extend_from_slice(&28u32.to_be_bytes());
            write(&mut expected, &[0, 2])?;
            assert_eq!(out, expected);
            let parsed = Monitor::parse(&out[11..], 66)?;
            assert_eq!(parsed.version, 2);
            assert_eq!(parsed.token, monitor.token);
            assert_eq!(parsed.dirty, [0, 2]);
        }
        Ok(())
    }

    #[test]
    fn monitor_requires_one_complete_bitmap_after_the_token() -> Result<()> {
        let mut frame = Vec::new();
        write(&mut frame, &[1, 2])?;
        for (version, token, expected) in [
            (1u32, &1234u64.to_be_bytes()[..], &b"1234"[..]),
            (2, &b"\xffx\0"[..], &b"\xffx"[..]),
            (2, &b"\0"[..], &b""[..]),
        ] {
            let mut data = version.to_be_bytes().to_vec();
            data.extend_from_slice(token);
            let size = data.len();
            data.extend_from_slice(&(frame.len() as u32).to_be_bytes());
            data.extend_from_slice(&frame);
            let m = Monitor::parse(&data, 66)?;
            assert_eq!((m.version, m.token.as_slice()), (version, expected));
            assert!(!m.valid(0) && m.valid(64) && !m.valid(65));
            assert!(Monitor::parse(&data, 65).is_err());
            for end in 0..data.len() {
                assert!(Monitor::parse(&data[..end], 66).is_err());
            }
            data.extend_from_slice(&frame);
            assert!(Monitor::parse(&data, 66).is_err());
            data[size..size + 4].copy_from_slice(&(2 * frame.len() as u32).to_be_bytes());
            assert!(Monitor::parse(&data, 66).is_err());
        }
        assert!(matches!(Monitor::parse(&3u32.to_be_bytes(), 0),
            Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
        Ok(())
    }

    #[test]
    fn shift_dirty_words_across_run_edges() -> Result<()> {
        let m = Monitor { version: 2, token: b"abc".to_vec(), dirty: vec![1 << 63, 1, 0, 1 << 3] };
        let mut dirty = Vec::new();
        m.copy(&mut dirty, 2, 0, 64);
        m.copy(&mut dirty, 67, 64, 147);
        assert_eq!(dirty, [(1 << 61) | (1 << 62), 0, 0, 1]);
        let mut data = Vec::new();
        m.write(&mut data, &dirty)?;
        let mut v1 = 1u32.to_be_bytes().to_vec();
        v1.extend_from_slice(&1234u64.to_be_bytes());
        v1.extend_from_slice(data.get(16..).ok_or_else(bad)?);
        let decoded = Monitor::parse(&v1, 211)?;
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.token, b"1234");
        assert_eq!(decoded.dirty, dirty);
        Ok(())
    }
}
