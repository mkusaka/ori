//! Private child of fori. The URL and request bodies arrive over stdin,
//! never via argv. Only this process starts the network runtime.
#![forbid(unsafe_code)]
use fori_net::{
    http::{Follow, Protocol, Service},
    http_frames::{Entity, Frames},
    http_rpc::Rpc,
};
use std::io::{self, BufRead, Read};

fn entity(input: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    Entity::new(input).take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("HTTP request exceeds limit"));
    }
    Ok(bytes)
}

fn run() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut header = [0; 2];
    input.read_exact(&mut header)?;
    let [service, version] = header;
    let settings = fori_net::http_settings::Settings::receive(&mut input)?;
    let bad = || io::Error::other("invalid HTTP helper request");
    let service = match service {
        0 => Service::Upload,
        1 => Service::Receive,
        _ => return Err(bad()),
    };
    let version = match version {
        0 => Protocol::V0,
        1 => Protocol::V1,
        2 => Protocol::V2,
        _ => return Err(bad()),
    };
    let follow = match settings.follow {
        0 => Follow::Never,
        1 => Follow::Initial,
        2 => Follow::Always,
        _ => return Err(bad()),
    };
    let url = String::from_utf8(entity(&mut input, 65536)?).map_err(|_| bad())?;
    let mut rpc = Rpc::discover(&url, service, version, follow, settings)?;
    loop {
        let mut frames = Frames(&mut out);
        io::copy(&mut rpc, &mut frames)?;
        frames.end()?;
        if input.fill_buf()?.is_empty() {
            return Ok(());
        }
        let request = entity(&mut input, 64 << 20)?;
        rpc.exchange(request)?;
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fatal: HTTP transport: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
