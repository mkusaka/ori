//! Private child of fori. The URL and request bodies arrive over stdin,
//! never via argv. Only this process starts the network runtime.
#![forbid(unsafe_code)]
use fori_net::{
    http::{Follow, Operation, Protocol, Service},
    http_frames::{Entity, Frames},
    http_rpc::Rpc,
};
use std::io::{self, BufRead, Read, Write};

fn entity(input: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    Entity::new(input).take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("HTTP request exceeds limit"));
    }
    Ok(bytes)
}

// Consume the entire framed request before authentication can ask for credentials on stdin.
fn receive(input: impl Read) -> io::Result<(Operation, u64)> {
    const PREFIX: u64 = 65536;
    let mut body = Entity::new(input);
    let mut bytes = Vec::with_capacity(PREFIX as usize + 1);
    body.by_ref().take(PREFIX + 1).read_to_end(&mut bytes)?;
    let length = bytes.len() as u64;
    #[cfg(test)]
    println!("prefix bytes={length} capacity={}", bytes.capacity());
    if length <= PREFIX {
        return Ok((Operation::Rpc(bytes.into()), length));
    }
    let result = spool(&bytes, &mut body);
    if result.is_err() {
        // The parent still writes framed pack bytes. Closing stdin early can kill it with SIGPIPE.
        let _ = io::copy(&mut body, &mut io::sink());
    }
    result
}

fn spool(bytes: &[u8], body: &mut impl Read) -> io::Result<(Operation, u64)> {
    let tmp =
        fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private).map_err(io::Error::other)?;
    let mut file = tmp.file().try_clone()?;
    tmp.discard().map_err(io::Error::other)?;
    file.write_all(bytes)?;
    let size = bytes.len() as u64 + io::copy(body, &mut file)?;
    Ok((Operation::Pack(file.into(), size), size))
}

#[test]
fn receive_spills_only_past_one_frame() -> io::Result<()> {
    use std::os::unix::fs::{FileExt, MetadataExt};
    for size in [65536, 65537, 196609] {
        let mut wire = Vec::new();
        let mut frames = Frames(&mut wire);
        io::copy(&mut io::repeat(42).take(size), &mut frames)?;
        frames.end()?;
        let (op, count) = receive(wire.as_slice())?;
        assert_eq!(size, count);
        match op {
            Operation::Rpc(bytes) if size == 65536 => assert_eq!(bytes.len(), 65536),
            Operation::Pack(file, length) if size > 65536 => {
                assert_eq!(file.metadata()?.nlink(), 0);
                assert_eq!(file.metadata()?.len(), size);
                let mut last = [0];
                file.read_exact_at(&mut last, length - 1)?;
                assert_eq!(last, [42]);
            }
            _ => return Err(io::Error::other("wrong receive storage")),
        }
        println!("request={count} spill={}", size > 65536);
        assert!(receive(&wire[..wire.len() - 1]).is_err());
    }
    Ok(())
}

fn run(optional: &mut bool) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut header = [0; 2];
    input.read_exact(&mut header)?;
    let [service, version] = header;
    let settings = fori_net::http_settings::Settings::receive(&mut input)?;
    let bad = || io::Error::other("invalid HTTP helper request");
    let mut select = service == 4;
    let mut verbose_read = false;
    let service = match service {
        0 => Some(Service::Upload),
        4 if version == 2 => Some(Service::Upload),
        1 => Some(Service::Receive),
        2 if version == 0 => None,
        3 if version == 2 => Some(Service::Archive),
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
    drop(input);
    let report = settings.report_post;
    let buffer = settings.post_buffer;
    *optional = service.is_none();
    let mut rpc = Rpc::discover(&url, service, version, follow, settings)?;
    loop {
        let mut out = io::stdout().lock();
        out.write_all(&[0])?;
        let mut frames = Frames(&mut out);
        io::copy(&mut rpc, &mut frames)?;
        frames.end()?;
        drop(out);
        let mut input = io::stdin().lock();
        if service.is_none() || input.fill_buf()?.is_empty() {
            return rpc.finish();
        }
        if select {
            let mut choice = [0];
            input.read_exact(&mut choice)?;
            verbose_read = choice[0] & 0x80 != 0;
            rpc.set_family(fori_net::http_settings::IpFamily::try_from((choice[0] >> 4) & 7)?);
            match choice[0] & 0x0f {
                0 => (),
                3 => rpc = rpc.into_archive()?,
                _ => return Err(bad()),
            }
            select = false;
        }
        let (request, length) = if matches!(service, Some(Service::Receive)) {
            receive(&mut input)?
        } else {
            let bytes = entity(&mut input, 64 << 20)?;
            let size = bytes.len() as u64;
            (Operation::Rpc(bytes.into()), size)
        };
        drop(input);
        // Git remote-curl.c: post_rpc verbose POST size and chunked messages.
        if report && matches!(service, Some(Service::Receive)) {
            if length.saturating_add(65520) > buffer {
                eprintln!("POST git-receive-pack (chunked)");
            } else {
                eprintln!("POST git-receive-pack ({length} bytes)");
            }
        }
        rpc.exchange(request, verbose_read)?;
    }
}

fn main() -> std::process::ExitCode {
    // The connection futures need more stack than a small `ulimit -s` leaves
    // the main thread, so the exchange runs on a thread with a stack of its own.
    match std::thread::Builder::new().stack_size(2 << 20).spawn(serve) {
        Ok(thread) => thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(error) => {
            eprintln!("fatal: HTTP transport: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn serve() -> std::process::ExitCode {
    let mut optional = false;
    match run(&mut optional) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let severity = if optional { "error" } else { "fatal" };
            eprintln!("{severity}: HTTP transport: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
