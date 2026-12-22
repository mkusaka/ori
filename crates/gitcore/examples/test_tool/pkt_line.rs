//! t/helper/test-pkt-line.c, without what needs sideband.c.

use gitcore::pkt_line::{
    PACKET_READ_CHOMP_NEWLINE, PACKET_READ_GENTLE_ON_EOF, PacketReadStatus, PacketReader, packet_delim, packet_flush,
    packet_write, packet_write_fmt,
};
use gitcore::usage::b;
use gitcore::{die, die_errno, stdio, strbuf};

fn pack_line(line: &[u8]) {
    match line {
        b"0000" | b"0000\n" => packet_flush(1),
        b"0001" | b"0001\n" => packet_delim(1),
        _ => packet_write_fmt(1, format_args!("{}", b(line))),
    }
}

fn unpack() {
    let mut reader = PacketReader::new(0, None, PACKET_READ_GENTLE_ON_EOF | PACKET_READ_CHOMP_NEWLINE);
    loop {
        match reader.read() {
            PacketReadStatus::Eof | PacketReadStatus::Error => break,
            PacketReadStatus::Normal => stdio::puts(reader.line().unwrap_or_default()),
            PacketReadStatus::Flush => stdio::puts("0000"),
            PacketReadStatus::Delim => stdio::puts("0001"),
            PacketReadStatus::ResponseEnd => stdio::puts("0002"),
        }
    }
}

pub fn cmd_pkt_line(args: &mut Vec<Vec<u8>>) -> i32 {
    let mut input = Vec::new();
    match args.get(1).map(Vec::as_slice) {
        Some(b"pack") if args.len() > 2 => args[2..].iter().for_each(|line| pack_line(line)),
        Some(b"pack") => {
            strbuf::read(&mut input, 0, 0);
            input.split_inclusive(|&c| c == b'\n').for_each(pack_line);
        }
        Some(b"pack-raw-stdin") => {
            if strbuf::read(&mut input, 0, 0) < 0 {
                die_errno!("failed to read from stdin");
            }
            packet_write(1, &input);
        }
        Some(b"unpack") => unpack(),
        _ => die!("invalid argument"),
    }
    0
}
