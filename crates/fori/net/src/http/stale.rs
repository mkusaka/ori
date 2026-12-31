//! Stop the HTTP/1 driver at each side of the request serialization boundary.
use super::*;
use smol::{
    future::{poll_once, try_zip},
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use std::{cell::Cell, pin::pin};

async fn read_post(socket: TcpStream, expected: &[u8]) -> io::Result<TcpStream> {
    let mut input = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(input.read_line(&mut headers).await?, 0);
    }
    assert!(headers.starts_with("POST /repo/git-"));
    assert!(headers.contains("x-route: fixture\r\n"));
    assert!(headers.contains(&format!("content-length: {}\r\n", expected.len())));
    let mut bytes = vec![0; expected.len()];
    input.read_exact(&mut bytes).await?;
    assert_eq!(bytes, expected);
    assert!(input.buffer().is_empty());
    Ok(input.into_inner())
}

#[derive(Clone, Copy)]
enum Stop {
    BeforeReady,
    TunnelEof,
    Queued,
    Sent,
    Partial,
    ReplacementLost,
}

async fn exercise(stop: Stop, service: Service, payload: &[u8]) -> io::Result<()> {
    or(run(stop, service, payload), async {
        Timer::after(Duration::from_secs(10)).await;
        Err(io::ErrorKind::TimedOut.into())
    })
    .await
}

async fn run(stop: Stop, service: Service, payload: &[u8]) -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let url: Uri = format!("http://{addr}/repo/{}", service.name()).parse().map_err(io::Error::other)?;
    let opens = Cell::new(0);
    let mut client = Client::new(
        |uri| {
            assert_eq!(opens.replace(1), 0, "second replacement connection");
            plain(uri)
        },
        Follow::Never,
    )
    .smart(service, Protocol::V2);
    client.origin = Some(url.clone());
    client.headers.insert("x-route", "fixture".parse().unwrap());
    let socket = TcpStream::connect(addr).await?;
    let (mut old, _) = listener.accept().await?;
    let (mut tx, driver) = http1::handshake(Io::new(socket)).await.map_err(io::Error::other)?;
    let mut driver = Box::pin(driver);
    assert!(poll_once(driver.as_mut()).await.is_none());
    assert!(tx.is_ready());
    // Hyper starts ready. Hold a real response open to make the next request wait.
    let first = if matches!(stop, Stop::BeforeReady | Stop::TunnelEof) {
        let empty = Full::new(Bytes::new()).map_err(|never| match never {}).boxed_unsync();
        let response = tx.send_request(Request::new(empty));
        assert!(poll_once(driver.as_mut()).await.is_none());
        let mut headers = String::new();
        let mut input = BufReader::new(&mut old);
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(input.read_line(&mut headers).await?, 0);
        }
        assert!(headers.starts_with("GET / HTTP/1.1\r\n"));
        assert!(!tx.is_ready());
        Some(response)
    } else {
        None
    };
    let closed = matches!(stop, Stop::TunnelEof).then(Arc::<AtomicBool>::default);
    *client.active.lock().await = Some((url.clone(), Sender::One(tx, closed.clone()), false));
    let op = if payload.len() > 65536 {
        use std::io::Write;
        let tmp =
            fori_core::TempFile::new(&std::env::temp_dir(), fori_core::FileMode::Private).map_err(io::Error::other)?;
        let mut file = tmp.file().try_clone()?;
        tmp.discard().map_err(io::Error::other)?;
        file.write_all(payload)?;
        Operation::Pack(file.into(), payload.len() as u64)
    } else {
        Operation::Rpc(Bytes::copy_from_slice(payload))
    };
    let mut pending = pin!(client.exchange(&url, &op, false));
    assert!(poll_once(pending.as_mut()).await.is_none());
    if matches!(stop, Stop::Sent | Stop::Partial) {
        // Once the request has left the queue, even a lost response is not permission to replay it.
        smol::spawn(driver).detach();
        if matches!(stop, Stop::Partial) {
            let mut start = [0; 5];
            old.read_exact(&mut start).await?;
            assert_eq!(&start, b"POST ");
            drop(old);
        } else {
            drop(read_post(old, payload).await?);
        }
        assert!(pending.await.is_err());
        assert_eq!(opens.get(), 0);
    } else {
        if let Some(closed) = closed {
            // EOF becomes visible after cache selection. Keep the driver live to catch any POST.
            closed.store(true, Ordering::Relaxed);
            smol::spawn(driver).detach();
            old.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await?;
            assert!(first.unwrap().await.unwrap().status().is_success());
        } else {
            drop(driver);
        }
        let replacement = async {
            let mut original = Vec::new();
            old.read_to_end(&mut original).await?;
            assert!(original.is_empty());
            let (socket, _) = listener.accept().await?;
            let mut socket = read_post(socket, payload).await?;
            if !matches!(stop, Stop::ReplacementLost) {
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await?;
            }
            Ok::<_, io::Error>(())
        };
        let (_, outcome) = try_zip(replacement, async { Ok(pending.await) }).await?;
        if matches!(stop, Stop::ReplacementLost) {
            assert!(outcome.is_err());
        } else {
            assert!(outcome?.status().is_success());
        }
        assert_eq!(opens.get(), 1);
    }
    Ok(())
}

#[test]
fn stale_before_ready() -> io::Result<()> {
    smol::block_on(exercise(Stop::BeforeReady, Service::Upload, b"0000"))
}

#[test]
fn tunnel_closes_while_waiting_for_ready() -> io::Result<()> {
    smol::block_on(exercise(Stop::TunnelEof, Service::Receive, b"update"))
}

#[test]
fn stale_after_queueing() -> io::Result<()> {
    smol::block_on(async {
        exercise(Stop::Queued, Service::Upload, b"request").await?;
        exercise(Stop::Queued, Service::Archive, b"archive").await?;
        exercise(Stop::Queued, Service::Receive, b"update").await
    })
}

#[test]
fn spooled_update_is_sent_once() -> io::Result<()> {
    smol::block_on(async {
        let mut pack = vec![42; 65537];
        pack[65536] = 43;
        for stop in [Stop::Queued, Stop::Partial, Stop::Sent, Stop::ReplacementLost] {
            exercise(stop, Service::Receive, &pack).await?;
        }
        Ok(())
    })
}

#[test]
fn lost_response_is_not_an_unsent_request() -> io::Result<()> {
    smol::block_on(async {
        exercise(Stop::Partial, Service::Upload, b"request").await?;
        exercise(Stop::Partial, Service::Receive, b"update").await?;
        exercise(Stop::Sent, Service::Upload, b"request").await?;
        exercise(Stop::Sent, Service::Receive, b"update").await
    })
}
