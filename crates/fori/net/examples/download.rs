#![forbid(unsafe_code)]
//! Single-process client for bench/net.py. Output is the byte count only.
#[path = "../src/trial.rs"]
pub mod trial;
use smol::io::AsyncReadExt;
use std::{io, time::Duration};
use trial::http::{Client, Follow, Operation, plain};

fn main() -> io::Result<()> {
    let url =
        std::env::args().nth(1).ok_or_else(|| io::Error::other("missing URL"))?.parse().map_err(io::Error::other)?;
    smol::block_on(async {
        let client = Client::new(plain, Follow::Never);
        let (_, mut body) = client.request(url, Operation::Discovery, Duration::from_secs(120)).await?;
        let mut buf = vec![0; 65536];
        let mut total = 0u64;
        loop {
            let n = body.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            total = total.checked_add(n as u64).ok_or_else(|| io::Error::other("byte count overflow"))?;
        }
        println!("{total}");
        Ok(())
    })
}
