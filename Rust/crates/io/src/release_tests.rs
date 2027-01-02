//! Local loopback only. No production endpoint or system proxy is used.
use super::*;
use tokio::{io::AsyncReadExt, net::TcpListener, task::JoinHandle};

struct Reply {
    path: String,
    status: u16,
    body: Vec<u8>,
    length: usize,
    range: Option<u64>,
    stall: Option<tokio::sync::oneshot::Sender<()>>,
}
fn reply(path: &str, status: u16, body: &[u8]) -> Reply {
    Reply {
        path: path.into(),
        status,
        body: body.into(),
        length: body.len(),
        range: None,
        stall: None,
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
                if let Some(started) = step.stall {
                    let _ = started.send(());
                    // A cancelled request must drop the socket. Do not let a
                    // broken client stall a test indefinitely.
                    let read =
                        tokio::time::timeout(Duration::from_secs(5), connection.read_u8()).await?;
                    assert!(read.is_err(), "unexpected pipelined request");
                    continue;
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

#[test]
fn github_targets_and_redirects_keep_the_approved_origin() -> Result<()> {
    for (repo, tag, file, decoded) in [
        (
            "Any-Pack",
            "release%2Fwith%20slash",
            "a%20file.jar",
            "a file.jar",
        ),
        (
            "e4steam",
            "legacy-fabric-164-v3",
            "e4steam.jar",
            "e4steam.jar",
        ),
        (
            "temurin25-binaries",
            "jdk-25.0.2+10",
            "runtime.zip",
            "runtime.zip",
        ),
    ] {
        let direct = Url::parse(&format!(
            "https://github.com/user/{repo}/releases/download/{tag}/{file}"
        ))?;
        let asset = target(&direct).unwrap();
        assert_eq!(
            asset.api,
            format!("https://api.github.com/repos/user/{repo}/releases/tags/{tag}")
        );
        assert_eq!(asset.name, decoded);
    }
    let api = Url::parse("https://api.github.com/repos/o/r/releases/assets/3")?;
    let metadata = Url::parse("https://api.github.com/repos/o/r/releases/tags/latest")?;
    let download = Url::parse("https://release-assets.githubusercontent.com/file")?;
    let first = std::slice::from_ref(&api);
    assert!(approved_redirect(first, &download));
    assert!(!approved_redirect(&[metadata], &download));
    for bad in [
        "http://release-assets.githubusercontent.com/file",
        "https://api.github.com/repos/other/repo/releases/assets/3",
        "https://evil.example/file",
        "https://release-assets.githubusercontent.com:444/file",
        "https://x@release-assets.githubusercontent.com/file",
    ] {
        assert!(!approved_redirect(first, &Url::parse(bad)?));
    }
    assert!(!approved_redirect(&vec![api; 9], &download));
    let ordinary = Url::parse("https://libraries.minecraft.net/file.jar")?;
    assert!(target(&ordinary).is_none());
    assert!(approved_redirect(
        &[ordinary],
        &Url::parse("https://libraries.minecraft.net/other.jar")?
    ));
    Ok(())
}

#[tokio::test]
async fn api_invalid_metadata_and_changed_json_do_not_reach_the_parser() -> Result<()> {
    let json = br#"{"releaseNumber":574}"#;
    let mut steps = vec![];
    for reason in ["duplicate", "state", "digest", "name"] {
        let mut record = metadata(1, "update.json", json);
        let mut doc: serde_json::Value = serde_json::from_slice(&record.body)?;
        let item = &mut doc["assets"][0];
        match reason {
            "state" => item["state"] = "new".into(),
            "digest" => item["digest"] = "sha256:wrong".into(),
            "name" => item["name"] = "other.json".into(),
            _ => {
                let second = item.clone();
                doc["assets"].as_array_mut().unwrap().push(second);
            }
        }
        record.body = serde_json::to_vec(&doc)?;
        record.length = record.body.len();
        steps.extend([reply("/direct", 502, b""), record]);
    }
    for payload in [
        br#"{"releaseNumber":575}"#.as_slice(),
        &json[1..],
        &[json.as_slice(), b"x"].concat(),
    ] {
        steps.extend([
            reply("/direct", 502, b""),
            metadata(1, "update.json", json),
            reply("/releases/assets/1 ", 200, payload),
        ]);
    }
    let f = Fixture::new(steps).await?;
    for _ in 0..7 {
        assert!(f.get(&AtomicBool::new(false), &|_| {}).await.is_err());
    }
    f.server.await?
}

#[tokio::test]
async fn api_bytes_must_match_the_local_pin_before_replacement() -> Result<()> {
    let body = b"approved by metadata";
    let f = Fixture::new(vec![
        reply("/direct", 503, b""),
        metadata(42, "mod.jar", body),
        reply("/releases/assets/42 ", 200, body),
        reply("/direct", 503, b""),
        reply("/releases/assets/42 ", 200, body),
    ])
    .await?;
    let dir = std::env::current_exe()?.with_file_name(format!("lm-pin-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    struct Owned(std::path::PathBuf);
    impl Drop for Owned {
        fn drop(&mut self) {
            for name in ["mod.jar", "other.jar"] {
                let _ = std::fs::remove_file(self.0.join(name));
            }
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let _owned = Owned(dir.clone());
    let path = dir.join("mod.jar");
    std::fs::write(&path, b"before")?;
    std::fs::write(dir.join("other.jar"), b"keep")?;
    for good in [false, true] {
        let sha = if good {
            format!("{:x}", Sha256::digest(body))
        } else {
            "0".repeat(64)
        };
        let result = f
            .http
            .transfer_route(
                f.direct.clone(),
                f.release("mod.jar"),
                Request {
                    path: Some(&path),
                    hash: Some(&sha),
                    size: Some(body.len() as u64),
                    max_bytes: 1024,
                    progress: &|_, _| {},
                },
                &AtomicBool::new(false),
            )
            .await;
        assert_eq!(result.is_ok(), good);
        assert_eq!(
            std::fs::read(&path)?,
            if good { body.as_slice() } else { b"before" }
        );
        assert_eq!(std::fs::read(dir.join("other.jar"))?, b"keep");
        assert_eq!(std::fs::read_dir(&dir)?.count(), 2);
    }
    f.server.await?
}

#[tokio::test]
async fn cancellation_interrupts_a_stalled_primary_or_metadata_request() -> Result<()> {
    for api in [false, true] {
        let (notify, ready) = tokio::sync::oneshot::channel();
        let mut replies = vec![];
        if api {
            replies.push(reply("/direct", 502, b""));
        }
        replies.push(Reply {
            stall: Some(notify),
            ..reply(
                if api {
                    "/releases/tags/latest?cache="
                } else {
                    "/direct"
                },
                200,
                b"",
            )
        });
        let f = Fixture::new(replies).await?;
        let stop = AtomicBool::new(false);
        let (cancelled, result) = tokio::join!(
            async {
                ready.await?;
                stop.store(true, Ordering::Release);
                Ok::<_, anyhow::Error>(())
            },
            f.get(&stop, &|_| {})
        );
        cancelled?;
        assert!(result.unwrap_err().to_string().contains("отменена"));
        f.server.await??;
    }
    Ok(())
}

#[tokio::test]
async fn stalled_primary_times_out_and_retries_from_verified_api() -> Result<()> {
    let (stall, _ready) = tokio::sync::oneshot::channel();
    let data = br#"{"releaseNumber":574}"#;
    let mut f = Fixture::new(vec![
        Reply {
            stall: Some(stall),
            ..reply("/direct", 200, b"")
        },
        metadata(4, "update.json", data),
        reply("/releases/assets/4 ", 200, data),
    ])
    .await?;
    f.http.client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(1))
        .build()?;
    assert_eq!(f.get(&AtomicBool::new(false), &|_| {}).await?, data);
    f.server.await?
}
