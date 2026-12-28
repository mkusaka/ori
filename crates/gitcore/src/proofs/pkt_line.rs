//! Packets of the protocol: E17 and E18.

use crate::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_GENTLE_ON_EOF, PACKET_READ_GENTLE_ON_READ_ERROR, PACKET_READ_USE_SIDEBAND,
    PacketReadStatus, packet_header, packet_length, packet_read_with_status,
};
use crate::proofs::reporting;

#[kani::proof]
#[kani::unwind(6)]
fn e17_packet_length() {
    let size: usize = kani::any_where(|&size| size <= 0xffff);
    assert!(packet_length(&packet_header(size)) == Some(size), "round trip");

    let any: [u8; 4] = kani::any();
    let digits = any.iter().all(u8::is_ascii_hexdigit);
    assert!(packet_length(&any).is_some() == digits, "accepts hex digits only");
    assert!(packet_length(&any).is_none_or(|size| size <= 0xffff), "range");
    kani::cover!(true, "the end is reached");
}

/// Stands for `pkt_line::packet_trace()`, which writes to the trace only.
#[allow(dead_code, reason = "only named by attributes")]
fn packet_trace(_buf: &[u8], _write: bool) {}

/// A buffer of `END` bytes with any contents, and room for at most 8. Errors are returned instead of ending the process, as the callers
/// that read from a buffer ask for it.
/// `last` is the last digit of the length "000x"; without it the length is any other one. Each digit has a run of its own, so that the
/// solver knows the size of the line.
fn packet<const END: usize>(last: Option<u8>, room: usize, chomp: bool, sideband: bool) -> (PacketReadStatus, usize) {
    let mut map: [u8; END] = kani::any();
    if END >= 4 {
        if let Some(last) = last {
            map[..4].copy_from_slice(&[b'0', b'0', b'0', last]);
        } else {
            kani::assume(map[0] != b'0' || map[1] != b'0' || map[2] != b'0' || !map[3].is_ascii_digit());
        }
    }
    let mut options = PACKET_READ_GENTLE_ON_EOF | PACKET_READ_GENTLE_ON_READ_ERROR;
    options |= if chomp { PACKET_READ_CHOMP_NEWLINE } else { 0 } | if sideband { PACKET_READ_USE_SIDEBAND } else { 0 };
    let size: usize = kani::any_where(|&size| 1 <= size && size <= room);
    let mut rest = Some(&map[..]);
    let mut line = Vec::with_capacity(8);
    let status = packet_read_with_status(-1, &mut rest, &mut line, size, options);

    let used = END - rest.map_or(0, <[u8]>::len);
    let len = map.first_chunk::<4>().and_then(packet_length);
    match status {
        PacketReadStatus::Normal => {
            assert!(len == Some(used) && used >= 4 && used - 4 < size, "length of the packet");
            assert!(
                line.len() == used - 4 || chomp && line.len() + 1 == used - 4 && map[used - 1] == b'\n',
                "length of the line"
            );
            if !line.is_empty() {
                let i: usize = kani::any_where(|&i| i < line.len());
                assert!(line[i] == map[4 + i], "contents");
            }
        }
        PacketReadStatus::Flush => assert!(len == Some(0) && used == 4, "0000"),
        PacketReadStatus::Delim => assert!(len == Some(1) && used == 4, "0001"),
        PacketReadStatus::ResponseEnd => assert!(len == Some(2) && used == 4, "0002"),
        PacketReadStatus::Eof => assert!(END < 4 || len.is_some_and(|len| len > END), "the buffer ends"),
        PacketReadStatus::Error => {
            assert!(len.is_none_or(|len| len == 3 || len >= 4 && len - 4 >= size), "a wrong length")
        }
    }
    (status, line.len())
}

fn packets<const END: usize>(last: Option<u8>, room: usize) {
    for chomp in [false, true] {
        for sideband in [false, true] {
            packet::<END>(last, room, chomp, sideband);
        }
    }
}

fn short_packets<const END: usize>(digits: &[u8]) {
    for &last in digits {
        packets::<END>(Some(last), 8);
    }
}

/// Stands for `packet_length()` with other digits than `short_packets()` has, see E17: 10 and more, or none.
#[allow(dead_code, reason = "only named by attributes")]
fn other_length(_: &[u8; 4]) -> Option<usize> {
    kani::any_where(|len: &Option<usize>| len.is_none_or(|len| (10..=0xffff).contains(&len)))
}

reporting! {
    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_empty_and_cut_off() {
        packets::<0>(None, 8);
        packets::<3>(None, 8);
        short_packets::<4>(b"0123456789");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_6_bytes() {
        short_packets::<6>(b"456");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_6_bytes_that_need_more() {
        short_packets::<6>(b"789");
        kani::cover!(true, "the end is reached");
    }

    /// The lengths 0 to 3 do not depend on what follows.
    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_8_bytes() {
        short_packets::<8>(b"034");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_8_bytes_with_a_line() {
        short_packets::<8>(b"56");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_8_bytes_with_a_long_line() {
        short_packets::<8>(b"78");
        kani::cover!(true, "the end is reached");
    }

    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    fn e18_packets_in_8_bytes_with_a_newline() {
        short_packets::<8>(b"9");
        let (status, len) = packet::<8>(Some(b'7'), 8, true, false);
        kani::cover!(status == PacketReadStatus::Normal && len == 2, "a line without its newline");
        kani::cover!(true, "the end is reached");
    }

    /// They need room for six bytes and more.
    #[kani::unwind(11)]
    #[kani::stub(crate::pkt_line::packet_trace, packet_trace)]
    #[kani::stub(crate::pkt_line::packet_length, other_length)]
    fn e18_other_lengths_are_refused() {
        let map: [u8; 8] = kani::any();
        for size in 1..=6 {
            let mut line = Vec::with_capacity(8);
            let options = PACKET_READ_GENTLE_ON_EOF | PACKET_READ_GENTLE_ON_READ_ERROR;
            let status = packet_read_with_status(-1, &mut Some(&map[..]), &mut line, size, options);
            assert!(status == PacketReadStatus::Error && line.is_empty(), "refused");
        }
        kani::cover!(true, "the end is reached");
    }
}
