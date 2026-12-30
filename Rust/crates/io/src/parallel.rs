//! In-process loopback fixture. No public hosts, proxy, redirect or TLS.
//! The launcher never includes this module or accepts a plaintext URL.
use super::*;
use std::sync::atomic::AtomicUsize;
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

const HOSTS: usize = 8;
const BYTES: usize = 4096;

#[derive(Default)]
struct Traffic {
    active: AtomicUsize,
    peak: AtomicUsize,
    per_host: [AtomicUsize; HOSTS],
    total: AtomicUsize,
}

fn body(n: usize) -> [u8; BYTES] {
    let mut data = [0xAB; BYTES];
    data[..8].copy_from_slice(&(n as u64).to_le_bytes());
    data
}

async fn serve(mut socket: TcpStream, stats: Arc<Traffic>, wait: Duration) -> Result<()> {
    socket.set_nodelay(true)?;
    loop {
        let mut buf = [0u8; 2048];
        let mut used = 0;
        while !buf[..used].ends_with(b"\r\n\r\n") {
            ensure!(used < buf.len());
            let n = socket.read(&mut buf[used..]).await?;
            if n == 0 {
                ensure!(used == 0);
                return Ok(());
            }
            used += n;
        }
        let request = std::str::from_utf8(&buf[..used])?;
        let path = request
            .strip_prefix("GET /")
            .unwrap()
            .split_once(' ')
            .unwrap()
            .0;
        if path == "throttle" {
            socket
                .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n")
                .await?;
            continue;
        }
        let n = path.parse::<usize>()?;
        let origin = &stats.per_host[n % HOSTS];
        ensure!(origin.fetch_add(1, Ordering::Relaxed) < 8);
        let active = 1 + stats.active.fetch_add(1, Ordering::Relaxed);
        stats.peak.fetch_max(active, Ordering::Relaxed);
        stats.total.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(wait).await;
        stats.active.fetch_sub(1, Ordering::Relaxed);
        origin.fetch_sub(1, Ordering::Relaxed);
        let mut reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {BYTES}\r\n\r\n").into_bytes();
        reply.extend_from_slice(&body(n));
        socket.write_all(&reply).await?;
    }
}

async fn run(mode: usize, count: usize, wait: Duration) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let limits = if mode == 0 {
        Limits::default()
    } else {
        Limits::fixed(mode, 1, 1)
    };
    let mut http = Http::with_limits(limits.clone())?;
    let mut client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .pool_max_idle_per_host(8);
    for i in 0..HOSTS {
        client = client.resolve(&format!("origin{i}.invalid"), addr);
    }
    http.client = client.build()?;
    let stats = Arc::new(Traffic::default());
    let traffic = stats.clone();
    let mut server = JoinSet::new();
    server.spawn(async move {
        let mut sockets = JoinSet::new();
        for _ in 0..64 {
            let (socket, peer) = listener.accept().await.unwrap();
            assert!(peer.ip().is_loopback());
            sockets.spawn(serve(socket, traffic.clone(), wait));
        }
        while let Some(result) = sockets.join_next().await {
            result.unwrap().unwrap();
        }
    });
    let mut jobs = JoinSet::new();
    let initial = limits.width();
    let start = Instant::now();
    for n in 0..count {
        if jobs.len() == 64 {
            jobs.join_next().await.unwrap()??;
        }
        let transport = http.clone();
        let url = Url::parse(&format!(
            "http://origin{}.invalid:{}/{n}",
            n % HOSTS,
            addr.port()
        ))?;
        jobs.spawn(async move {
            let expected = body(n);
            let hash = format!("{:x}", Sha256::digest(expected));
            let request = Request {
                path: None,
                hash: Some(&hash),
                max_bytes: BYTES as u64,
                size: Some(BYTES as u64),
                progress: &|_, _| {},
            };
            let bytes = transport
                .transfer_from(url, request, &AtomicBool::new(false))
                .await?;
            ensure!(bytes == expected);
            Ok::<_, anyhow::Error>(())
        });
    }
    while let Some(result) = jobs.join_next().await {
        result??;
    }
    let ms = start.elapsed().as_secs_f64() * 1000.;
    let peak = stats.peak.load(Ordering::Relaxed);
    ensure!(stats.total.load(Ordering::Relaxed) == count);
    ensure!(stats.active.load(Ordering::Relaxed) == 0);
    ensure!(peak > 0 && peak <= if mode == 0 { 64 } else { mode });
    let end = limits.width();
    let denied = Url::parse(&format!("http://origin0.invalid:{}/throttle", addr.port()))?;
    let request = Request {
        path: None,
        hash: None,
        max_bytes: 32,
        size: None,
        progress: &|_, _| {},
    };
    let err = http
        .transfer_from(denied, request, &AtomicBool::new(false))
        .await
        .unwrap_err();
    ensure!(err.to_string().contains("429"));
    ensure!(limits.width() == if mode == 0 { (end / 2).max(2) } else { mode });
    println!(
        "NET mode={mode} n={count} ms={ms:.1} peak={peak} initial={initial} end={end} throttled={}",
        limits.width()
    );
    server.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn user_cancellation_is_not_congestion() -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let source = Url::parse(&format!("http://{}/pending", listener.local_addr()?))?;
    let limits = Limits::new(crate::Capacity {
        cores: 4,
        available: 1 << 30,
    });
    let mut http = Http::with_limits(limits.clone())?;
    http.client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()?;
    let cancel = AtomicBool::new(false);
    let request = Request {
        path: None,
        hash: None,
        max_bytes: 32,
        size: None,
        progress: &|_, _| {},
    };
    let before = limits.width();
    let (result, _open_socket) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(http.transfer_from(source, request, &cancel), async {
            let (socket, _) = listener.accept().await.unwrap();
            cancel.store(true, Ordering::Release);
            socket
        })
    })
    .await?;
    ensure!(result.unwrap_err().to_string().contains("отменена"));
    assert_eq!(limits.width(), before);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_transfers() -> Result<()> {
    let full = std::env::var("LM_PARALLEL_QA").as_deref() == Ok("768");
    let modes: &[&[usize]] = if full {
        &[
            &[1, 4, 0, 8, 16, 32, 64],
            &[64, 32, 16, 8, 0, 4, 1],
            &[0, 8, 16, 32, 64, 1, 4],
        ]
    } else {
        &[&[1, 4, 0]]
    };
    for round in modes {
        for &mode in *round {
            tokio::time::timeout(
                Duration::from_secs(40),
                run(
                    mode,
                    if full { 768 } else { 16 },
                    Duration::from_millis(if full { 12 } else { 1 }),
                ),
            )
            .await??;
        }
    }
    Ok(())
}
