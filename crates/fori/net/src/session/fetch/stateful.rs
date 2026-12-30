//! Stateful upload-pack keeps earlier common objects across have flushes.
use super::*;
use crate::{process::Upload, session::Negotiated};
use fori_core::{Sha1, Sha256};
use std::{path::Path, process::Command};

#[test]
fn final_statuses_use_both_sets_but_only_the_tail_budget() -> io::Result<()> {
    let old = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
    let new = Id::<Sha1>::from_hex(&[b'2'; 40]).unwrap();
    let other = Id::<Sha1>::from_hex(&[b'3'; 40]).unwrap();
    let old_ack = format!("ACK {old}");
    let new_ack = format!("ACK {new}");
    let common = format!("{new_ack} common");
    let ready = format!("{old_ack} ready");
    let previous = format!("{old_ack} common");
    let unknown = format!("ACK {other}");
    let more = format!("{new_ack} continue");
    for (tail, prior, rows, valid) in [
        (vec![], vec![old], vec![old_ack.as_str()], true),
        (vec![], vec![], vec!["NAK"], true),
        (vec![new], vec![], vec!["NAK"], true),
        (vec![new], vec![old], vec![&old_ack], true),
        (vec![new], vec![old], vec![&common, &new_ack], true),
        (vec![new], vec![old], vec![&previous, &new_ack], true),
        (vec![new], vec![old], vec![&ready, &old_ack], true),
        (vec![new, other], vec![old], vec![&common, &ready, &old_ack], true),
        (vec![new], vec![old], vec![&common, &ready, &old_ack], false),
        (vec![], vec![old], vec![&previous, &old_ack], false),
        (vec![new], vec![old], vec![&unknown], false),
        (vec![new], vec![old], vec![&common, &unknown], false),
        (vec![new], vec![old], vec![&more, &old_ack], false),
        (vec![new], vec![], vec![&previous, &new_ack], false),
        (vec![new], vec![], vec![&ready, &new_ack], false),
        (vec![new], vec![], vec![&common, "NAK"], false),
        (vec![new], vec![old], vec!["NAK"], false),
        (vec![], vec![old], vec!["NAK"], false),
        (vec![new], vec![old], vec!["ACK malformed"], false),
        (vec![new], vec![old], vec![&common], false),
    ] {
        let mut bytes = Vec::new();
        for row in &rows {
            Packet::Data(row.as_bytes()).encode(&mut bytes)?;
        }
        let pack = Packet::Data(b"\x01PACK");
        pack.encode(&mut bytes)?;
        let mut reader = Reader::new(bytes.as_slice());
        let result = final_ack(&mut reader, &tail, &prior, AckMode::Detailed);
        assert_eq!(result.is_ok(), valid, "{rows:?}: {result:?}");
        if valid {
            assert_eq!(reader.read()?, pack);
        }
    }
    Ok(())
}

#[test]
fn final_ack_preserves_peer_and_framing_errors() -> io::Result<()> {
    for (bytes, expected) in [
        (b"0000".as_slice(), "missing fetch response"),
        (b"0001", "unexpected marker"),
        (b"000fERR denied\n", "remote error: denied"),
    ] {
        let err = final_ack::<Sha256>(&mut Reader::new(bytes), &[], &[], AckMode::Detailed).unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
    let err = final_ack::<Sha256>(&mut Reader::new(&b"0008NA"[..]), &[], &[], AckMode::Detailed).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    Ok(())
}

// Check the wire independently of the request encoder. The first four bytes of the
// first have line are the want flush; the final tail must end directly in done.
fn exchange<H: HashKind>(count: usize, status: u8) -> io::Result<()> {
    let width = H::LEN * 2;
    let tip = Id::<H>::from_hex(&vec![b'1'; width]).unwrap();
    let old = Id::<H>::from_hex(&vec![b'2'; width]).unwrap();
    let new = Id::<H>::from_hex(&vec![b'3'; width]).unwrap();
    let greeting = format!("{tip} HEAD\0multi_ack_detailed side-band-64k object-format={}\n", H::FORMAT.name());
    let want = format!("want {tip} multi_ack_detailed side-band-64k");
    let have = format!("{:04x}have ", width + 10);
    let prior = format!("ACK {old} common\n");
    let reply = if count == 0 {
        format!("{:04x}ACK {old}\n", width + 9)
    } else {
        format!("{:04x}ACK {new} common\n{:04x}ACK {new}\n", prior.len() + 4, width + 9)
    };
    let mut helper = Command::new("/bin/sh");
    helper.arg("-c").arg(format!(
        r#"set -e
expect() {{ IFS= read -r line && [ "$line" = "$1" ] || exit 31; }}
printf '{:04x}{}0000'
expect '{:04x}{want}'
expect '0000{have}{old}'
n=1
while [ "$n" -lt 16 ]; do expect '{have}{old}'; n=$((n+1)); done
[ "$(dd bs=1 count=4 2>/dev/null)" = 0000 ] || exit 32
printf '{:04x}{prior}0008NAK\n'
n=0
while [ "$n" -lt {count} ]; do expect '{have}{new}'; n=$((n+1)); done
expect '0009done'
printf '{reply}0009\001PACK0000'
exit {status}"#,
        greeting.len() + 4,
        greeting.replace('\0', "\\000"),
        want.len() + 5,
        prior.len() + 4,
    ));
    let peer = Negotiated::start(Upload::local(helper, Path::new("."))?)?;
    let mut session = peer.list::<H>(|_| Ok(()))?;
    let mut common = Vec::new();
    assert!(!session.stateful_batch(&[tip], &[old; 16], &mut common)?);
    assert_eq!(common, [old]);
    let mut pack = if count == 0 {
        session.stateful_done(&common)?
    } else {
        session.stateful_finish(&vec![new; count], &common)?
    };
    let mut bytes = Vec::new();
    pack.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"PACK");
    let result = pack.finish();
    if status == 0 {
        result?;
    } else {
        assert!(result.unwrap_err().to_string().contains("remote service"));
    }
    Ok(())
}

#[test]
fn short_tail_goes_directly_to_done() -> io::Result<()> {
    exchange::<Sha1>(0, 0)?;
    exchange::<Sha1>(2, 0)?;
    exchange::<Sha256>(31, 0)?;
    exchange::<Sha256>(2, 7)
}

#[test]
fn invalid_tail_fails_before_sending() -> io::Result<()> {
    struct NoWrite;
    impl io::Write for NoWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("unexpected negotiation request")
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let id = Id::<Sha1>::from_hex(&[b'1'; 40]).unwrap();
    for (capability, started, count) in [
        ("multi_ack_detailed", false, 2),
        ("multi_ack_detailed", true, 32),
        ("multi_ack", true, 1),
        ("side-band", true, 2),
    ] {
        let greeting = format!("{id} HEAD\0{capability}\n");
        let mut helper = Command::new("/bin/sh");
        helper.arg("-c").arg(format!("printf '{:04x}{}0000'", greeting.len() + 4, greeting.replace('\0', "\\000")));
        let mut upload = Upload::local(helper, Path::new("."))?;
        upload.input = Box::new(NoWrite);
        let mut session = Negotiated::start(upload)?.list::<Sha1>(|_| Ok(()))?;
        session.sent_haves = started;
        let Err(err) = session.stateful_finish(&vec![id; count], &[]) else { panic!("accepted invalid tail") };
        assert_eq!(err.to_string(), "invalid stateful negotiation tail");
    }
    Ok(())
}
