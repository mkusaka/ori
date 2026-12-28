#![forbid(unsafe_code)]
use super::*;

async fn fixture() -> io::Result<Server> {
    Server::new(Arc::new(Repo::new::<Sha1>().await?), Version::HTTP_2, None)
}
async fn dial(uri: Uri) -> io::Result<(Async<TcpStream>, Version)> {
    clear(uri, Version::HTTP_2).await
}

#[test]
fn two_hundred_in_flight_one_connection() {
    bounded(async {
        let server = fixture().await?;
        let client = Arc::new(Client::new(dial, Follow::Initial));
        let start = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..200 {
            let url = server.url("/parallel");
            let client = client.clone();
            tasks.push(smol::spawn(async move {
                let (_, mut body) = client.request(url, Operation::Discovery, LIMIT).await?;
                let mut bytes = Vec::new();
                body.read_to_end(&mut bytes).await?;
                assert_eq!(bytes, b"ok");
                Ok::<_, io::Error>(())
            }));
        }
        for task in tasks {
            task.await?
        }
        assert_eq!(server.stats.parallel.load(SeqCst), 200);
        assert_eq!(server.stats.connections.load(SeqCst), 1);
        eprintln!("200 streams (server barrier), one socket: {:?}", start.elapsed());
        Ok(())
    })
}
#[test]
fn slow_reader_above_window() {
    bounded(async {
        let server = fixture().await?;
        let client = Client::new(dial, Follow::Initial);
        let start = Instant::now();
        let (_, mut body) = client.request(server.url("/slow"), Operation::Discovery, LIMIT).await?;
        let mut total = 0;
        let mut buf = [0; 16384];
        loop {
            let n = body.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            assert!(buf[..n].iter().all(|&b| b == 17));
            total += n;
            Timer::after(Duration::from_millis(1)).await;
        }
        assert_eq!(total, LARGE);
        eprintln!("slow read {total} bytes: {:?}", start.elapsed());
        Ok(())
    })
}
#[test]
fn no_headers_and_body_deadline() {
    bounded(async {
        let server = fixture().await?;
        let client = Client::new(dial, Follow::Initial);
        let start = Instant::now();
        let limit = Duration::from_millis(200);
        let error = client.request(server.url("/stall"), Operation::Discovery, limit).await.err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(server.stats.stalls.load(SeqCst), 1);
        eprintln!("200 ms unanswered request: {:?}", start.elapsed());
        let (_, mut body) = client.request(server.url("/slow"), Operation::Discovery, limit).await?;
        Timer::after(limit).await;
        assert_eq!(body.read(&mut [0; 1]).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        Ok(())
    })
}
#[test]
fn reset_retry_only_discovery() {
    bounded(async {
        let server = fixture().await?;
        let client = Client::new(dial, Follow::Initial);
        assert!(client.request(server.url("/reset"), Operation::Discovery, LIMIT).await.is_err());
        assert_eq!(server.stats.resets.load(SeqCst), 2);
        assert_eq!(server.stats.connections.load(SeqCst), 2);
        assert!(client.request(server.url("/reset"), Operation::Rpc(Bytes::new()), LIMIT).await.is_err());
        assert_eq!(server.stats.resets.load(SeqCst), 3);
        assert_eq!(server.stats.connections.load(SeqCst), 2);
        Ok(())
    })
}
#[test]
fn cancelled_stream_does_not_cancel_others() {
    bounded(async {
        let server = fixture().await?;
        let client = Arc::new(Client::new(dial, Follow::Initial));
        let other = client.clone();
        let url = server.url("/stall");
        let handle = smol::spawn(async move { other.request(url, Operation::Discovery, LIMIT).await });
        while server.stats.stalls.load(SeqCst) == 0 {
            Timer::after(Duration::from_millis(1)).await;
        }
        assert!(handle.cancel().await.is_none());
        let (_, mut body) = client.request(server.url("/slow"), Operation::Discovery, LIMIT).await?;
        body.read_exact(&mut [0; 1]).await?;
        drop(body);
        let (_, mut body) = client.request(server.url("/ok"), Operation::Discovery, LIMIT).await?;
        let mut answer = Vec::new();
        body.read_to_end(&mut answer).await?;
        assert_eq!(answer, b"ok");
        assert_eq!(server.stats.connections.load(SeqCst), 1);
        Ok(())
    })
}
#[test]
fn initial_redirect_and_gzip() {
    bounded(async {
        let server = fixture().await?;
        let client = Client::new(dial, Follow::Initial);
        let (url, mut body) = client.request(server.url("/redirect"), Operation::Discovery, LIMIT).await?;
        assert_eq!(url.path(), "/gzip");
        let mut out = Vec::new();
        body.read_to_end(&mut out).await?;
        assert_eq!(out, b"smart git");
        let (rpc, advertisement) = client.discover(&server.url("/old"), LIMIT).await?;
        assert_eq!(rpc, server.url("/git-upload-pack"));
        discover::<_, Sha1>(&mut Reader::new(smol::io::BlockOn::new(advertisement)))?;
        assert!(client.request(server.url("/redirect"), Operation::Rpc(Bytes::new()), LIMIT).await.is_err());
        Ok(())
    })
}
