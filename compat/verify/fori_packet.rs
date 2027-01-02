#![allow(dead_code)]

#[path = "../../crates/fori/net/src/error/invalid.rs"]
mod error;
#[path = "../../crates/fori/net/src/packet/frame.rs"]
mod frame;
use error::invalid;
use frame::{Band, Packet};
use std::io::ErrorKind;

fn nibble(b: u8) -> Option<usize> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as usize),
        b'a'..=b'f' => Some((b - b'a' + 10) as usize),
        b'A'..=b'F' => Some((b - b'A' + 10) as usize),
        _ => None,
    }
}

#[kani::proof]
#[kani::unwind(12)]
fn hex_header() {
    let raw: [u8; 4] = kani::any();
    let [a, b, c, d] = raw.map(nibble);
    let want = match (a, b, c, d) {
        (Some(a), Some(b), Some(c), Some(d)) => Some(a * 4096 + b * 256 + c * 16 + d),
        _ => None,
    };
    let result = frame::header(&raw);
    match want {
        Some(n) if n != 3 && n <= 65520 => assert!(result.ok() == Some(n), "hex value"),
        _ => assert!(result.is_err(), "invalid header"),
    }
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(12)]
fn short_header() {
    let raw: [u8; 3] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= raw.len());
    assert!(frame::header(&raw[..len]).err().map(|e| e.kind()) == Some(ErrorKind::UnexpectedEof), "short header");
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(16)]
fn data_partition() {
    let mut raw: [u8; 8] = kani::any();
    let len: usize = kani::any();
    kani::assume((4..=raw.len()).contains(&len));
    raw[..4].copy_from_slice(b"0006");
    let size = 6;
    let result = frame::parse(&raw[..len]);
    if size <= len {
        assert!(
            matches!(result, Ok((Packet::Data(body), rest))
            if std::ptr::eq(body, &raw[4..size]) && std::ptr::eq(rest, &raw[size..len])),
            "data partition"
        );
    } else {
        assert!(result.err().map(|e| e.kind()) == Some(ErrorKind::UnexpectedEof), "truncated data");
    }
    kani::cover!(len < size);
    kani::cover!(len >= size);
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(16)]
fn control_packet() {
    let mut raw: [u8; 8] = kani::any();
    let len: usize = kani::any();
    let code: u8 = kani::any();
    kani::assume((4..=raw.len()).contains(&len) && code <= 2);
    raw[..4].copy_from_slice(&[b'0', b'0', b'0', b'0' + code]);
    let want = [Packet::Flush, Packet::Delimiter, Packet::ResponseEnd][code as usize];
    assert!(
        matches!(frame::parse(&raw[..len]), Ok((kind, rest))
        if kind == want && std::ptr::eq(rest, &raw[4..len])),
        "control packet"
    );
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(12)]
fn sideband_partition() {
    let raw: [u8; 8] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= raw.len());
    let data = &raw[..len];
    let result = frame::sideband(data);
    let correct = match (data.first(), result) {
        (Some(1), Ok(Band::Pack(body))) | (Some(2), Ok(Band::Progress(body))) | (Some(3), Ok(Band::Fatal(body))) => {
            std::ptr::eq(body, &raw[1..len])
        }
        (Some(1..=3), _) => false,
        (_, Err(e)) => e.kind() == ErrorKind::InvalidData,
        _ => false,
    };
    assert!(correct, "sideband partition");
    kani::cover!(true);
}
