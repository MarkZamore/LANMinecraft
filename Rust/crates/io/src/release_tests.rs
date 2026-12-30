//! Local loopback only. No production endpoint or system proxy is used.
use super::*;
use tokio::{io::AsyncReadExt, net::TcpListener, task::JoinHandle};

struct Reply {
    path: String,
    status: u16,
    body: Vec<u8>,
    length: usize,
    range: Option<u64>,
}
fn reply(path: &str, status: u16, body: &[u8]) -> Reply {
    Reply {
        path: path.into(),
        status,
        body: body.into(),
        length: body.len(),
        range: None,
    }
}
fn metadata(id: u32, name: &str, data: &[u8]) -> Reply {
    let doc = serde_json::json!({"assets":[{
        "id":id, "name":name, "state":"uploaded", "size":data.len(),
        "digest": format!("sha256:{:x}",Sha256::digest(data))
    }]});
    reply(
        "/releases/tags/latest?cache=",
        200,
        doc.to_string().as_bytes(),
    )
}
struct Fixture {
    http: Http,
    direct: Url,
    api: String,
    server: JoinHandle<Result<()>>,
}
impl Fixture {
    async fn new(replies: Vec<Reply>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let mut http = Http::new()?;
        http.client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        let server = tokio::spawn(async move {
            for step in replies {
                let (mut connection, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    ensure!(request.len() < 4096);
                    request.push(connection.read_u8().await?);
                }
                let request = String::from_utf8(request)?.to_ascii_lowercase();
                assert!(
                    request.starts_with(&format!("get {}", step.path)),
                    "{request}"
                );
                if step.path.ends_with("?cache=") {
                    assert!(
                        request[4 + step.path.len()..].starts_with(|ch: char| ch.is_ascii_digit())
                    );
                }
                if let Some(n) = step.range {
                    assert!(request.contains(&format!("\r\nrange: bytes={n}-\r\n")));
                } else {
                    assert!(!request.contains("\r\nrange:"));
                }
                if step.path.contains("/assets/") {
                    assert!(request.contains("\r\naccept: application/octet-stream\r\n"));
                }
                if step.status == 0 {
                    // Drop the direct connection before headers.
                    continue;
                }
                let header = format!(
                    "HTTP/1.1 {} Local\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    step.status, step.length
                );
                connection
                    .write_all(&[header.as_bytes(), &step.body].concat())
                    .await?;
                connection.shutdown().await?;
            }
            Ok(())
        });
        Ok(Self {
            http,
            direct: Url::parse(&format!("{origin}/direct"))?,
            api: format!("{origin}/releases/tags/latest"),
            server,
        })
    }
    fn release(&self, name: &str) -> Option<Target> {
        Some(Target {
            api: self.api.clone(),
            name: name.into(),
        })
    }
    async fn get(
        &self,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<Vec<u8>> {
        self.http
            .transfer_route(
                self.direct.clone(),
                self.release("update.json"),
                Request {
                    path: None,
                    hash: None,
                    size: None,
                    max_bytes: 1024,
                    progress: &|delta, _| progress(delta),
                },
                cancel,
            )
            .await
    }
}

#[tokio::test]
async fn download_progress_exposes_the_response_size_when_the_manifest_has_none() -> Result<()> {
    let f = Fixture::new(vec![reply("/direct", 200, b"client")]).await?;
    let received = std::sync::atomic::AtomicU64::new(0);
    let data = f
        .http
        .transfer_from(
            f.direct.clone(),
            Request {
                path: None,
                hash: None,
                size: None,
                max_bytes: 1024,
                progress: &|delta, expected| {
                    assert_eq!(expected, Some(6));
                    received.fetch_add(delta, std::sync::atomic::Ordering::Relaxed);
                },
            },
            &AtomicBool::new(false),
        )
        .await?;
    assert_eq!(data, b"client");
    assert_eq!(received.into_inner(), 6);
    f.server.await?
}

#[tokio::test]
async fn direct_http_failures_keep_codes_but_not_validation_errors() -> Result<()> {
    let statuses = [206, 302, 400, 408, 422, 429, 451, 500, 501, 502, 503, 504];
    let mut replies: Vec<_> = statuses.iter().map(|s| reply("/direct", *s, b"")).collect();
    replies.extend([reply("/direct", 200, b"oversize"), reply("/direct", 0, b"")]);
    let f = Fixture::new(replies).await?;
    let stop = AtomicBool::new(false);
    let get = || {
        f.http.transfer_from(
            f.direct.clone(),
            Request {
                path: None,
                hash: None,
                size: None,
                max_bytes: 2,
                progress: &|_, _| {},
            },
            &stop,
        )
    };
    for code in statuses {
        let err = get().await.unwrap_err().context("URL contains 404 and 503");
        assert_eq!(HttpFailure::classify(&err), Some(HttpFailure::Status(code)));
    }
    assert_eq!(HttpFailure::classify(&get().await.unwrap_err()), None);
    assert_eq!(
        HttpFailure::classify(&get().await.unwrap_err()),
        Some(HttpFailure::Transport)
    );
    stop.store(true, Ordering::Release);
    assert_eq!(HttpFailure::classify(&get().await.unwrap_err()), None);
    f.server.await?
}

#[tokio::test]
async fn r01_interrupted_body_then_refetches_changed_json_through_fallback() -> Result<()> {
    let before = br#"{"releaseNumber":558}"#;
    let after = br#"{"releaseNumber":559}"#;
    let next = br#"{"releaseNumber":560}"#;
    let f = Fixture::new(vec![
        Reply {
            length: before.len(),
            ..reply("/direct", 200, &before[..6])
        },
        reply("/direct", 504, b""),
        metadata(1, "update.json", after),
        reply("/releases/assets/1 ", 200, after),
        reply("/direct", 0, b""),
        metadata(2, "update.json", next),
        reply("/releases/assets/2 ", 200, next),
    ])
    .await?;
    let stop = AtomicBool::new(false);
    assert!(f.get(&stop, &|_| {}).await.is_err());
    assert_eq!(f.get(&stop, &|_| {}).await?, after);
    assert_eq!(f.get(&stop, &|_| {}).await?, next);
    f.server.await?
}

#[tokio::test]
async fn r01_fallback_resets_range_and_rejects_partial_or_wrong_length_assets() -> Result<()> {
    let data = b"abcdef";
    let mut sequence = Vec::new();
    for (direct, status, payload) in [
        (404, 200, &data[..]),
        (410, 206, &data[3..]),
        (408, 200, &data[..3]),
    ] {
        sequence.push(Reply {
            range: Some(3),
            ..reply("/direct", direct, b"")
        });
        if direct == 404 {
            sequence.push(metadata(42, "LANMinecraft.exe", data));
        }
        sequence.push(reply("/releases/assets/42 ", status, payload));
    }
    let f = Fixture::new(sequence).await?;
    let run = || {
        f.http
            .response_for(f.direct.clone(), 3, f.release("LANMinecraft.exe"))
    };
    let (response, id) = run().await?;
    assert_eq!(id.unwrap().size, 6);
    assert_eq!(&response.bytes().await?[..], data);
    assert!(run().await.is_err());
    assert!(run().await.is_err());
    f.server.await?
}

#[tokio::test]
async fn r01_missing_or_corrupt_asset_and_non_retryable_status_never_return_bytes() -> Result<()> {
    let f = Fixture::new(vec![
        reply("/direct", 429, b""),
        metadata(7, "another.json", b"absent"),
        reply("/direct", 503, b""),
        metadata(8, "update.json", b"good"),
        reply("/releases/assets/8 ", 200, b"evil"),
        reply("/direct", 403, b""),
    ])
    .await?;
    let cancel = AtomicBool::new(false);
    for reason in ["не найден", "SHA-256", "403"] {
        let error = f.get(&cancel, &|_| {}).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
    }
    f.server.await?
}

#[tokio::test]
async fn r01_cancel_after_first_chunk_discards_incomplete_json() -> Result<()> {
    let f = Fixture::new(vec![Reply {
        length: 50,
        ..reply("/direct", 200, b"start")
    }])
    .await?;
    let stop = AtomicBool::new(false);
    let error = f
        .get(&stop, &|_| stop.store(true, Ordering::Release))
        .await
        .unwrap_err();
    assert!(stop.load(Ordering::Acquire));
    assert!(error.to_string().contains("отменена"));
    f.server.await?
}
