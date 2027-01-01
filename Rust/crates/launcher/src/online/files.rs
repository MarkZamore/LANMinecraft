//! Per-file routing, negotiated only over a friend-authenticated Steam connection.
use super::*;
use crate::{
    direct::{Channel, Endpoint},
    net_adapters::{self, Adapter},
};
use lm_steam::file::{Lane, Selector};
use std::{
    io::{self, Read, Write},
    net::SocketAddr,
    path::PathBuf,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Handle,
    time::timeout,
};

const MAX: usize = 16;
const WAIT: Duration = Duration::from_secs(8);
const STEAM: u8 = 255;

impl Controller {
    pub(super) fn accept_file(&mut self, mut data: Incoming) -> Result<()> {
        let tx = self.tx.clone();
        let enabled = self.model.network.auto_files;
        let owner = self.account.as_ref().context("Steam")?.id;
        let route = selector(self.workers.clone(), self.mc.clone());
        self.workers.spawn_blocking(move || {
            let steam = &mut data.stream;
            if steam.write_all(&[u8::from(enabled)]).is_err() || !enabled {
                return;
            }
            steam.set_read_timeout(WAIT);
            let Ok(first) = protocol::read_frame(steam) else {
                return;
            };
            #[derive(serde::Deserialize)]
            struct Header {
                protocol: String,
            }
            let Ok(header) = serde_json::from_slice::<Header>(&first) else {
                return;
            };
            if !matches!(
                header.protocol.as_str(),
                protocol::WORLD | protocol::PACK | protocol::REPORT
            ) {
                return;
            }
            steam.set_read_timeout(Duration::from_secs(90));
            steam.set_selector(route);
            data.protocol = header.protocol;
            data.first = first;
            tx.post(move |app| {
                if !app.closing && app.account.as_ref().is_some_and(|a| a.id == owner) {
                    app.incoming(data)?
                }
                Ok(())
            });
        });
        Ok(())
    }
}

struct Link {
    rt: Handle,
    tls: Channel,
    root: PathBuf,
}
impl Lane for Link {
    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        self.rt.block_on(async {
            timeout(WAIT, async {
                self.tls.write_u32(data.len() as u32).await?;
                self.tls.write_all(data).await?;
                self.tls.flush().await?;
                if self.tls.read_u32().await? != data.len() as u32 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Ok(())
            })
            .await?
        })
    }
    fn receive(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.rt.block_on(async {
            timeout(WAIT, async {
                let n = self.tls.read_u32().await? as usize;
                if n == 0 || n > data.len() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.tls.read_exact(&mut data[..n]).await?;
                self.tls.write_u32(n as u32).await?;
                self.tls.flush().await?;
                Ok(n)
            })
            .await?
        })
    }
    fn fallback(&self) {
        log(
            &self.root,
            "Передача файла: прямой канал прерван, продолжение через Steam.",
        )
    }
}
fn selector(rt: Handle, root: PathBuf) -> Selector {
    Arc::new(move |steam, send, size| {
        let adapters = net_adapters::list().unwrap_or_default();
        let result = negotiate(&rt, steam, send, size, &adapters)
            .map_err(|_| io::Error::other("Ошибка согласования передачи в Steam"))?;
        let Some((tls, name)) = result else {
            log(&root, "Передача файла: Steam.");
            return Ok(None);
        };
        log(
            &root,
            &format!("Передача файла: прямой канал TLS, адаптер {name}."),
        );
        Ok(Some(Box::new(Link {
            rt: rt.clone(),
            tls,
            root: root.clone(),
        })))
    })
}
pub(super) fn outgoing(network: PeerNetwork, app: &Controller) -> PeerNetwork {
    if app.model.network.auto_files {
        network.with_files(selector(app.workers.clone(), app.mc.clone()))
    } else {
        network
    }
}

type Choice = Option<(Channel, String)>;
fn negotiate(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    send: bool,
    size: u64,
    adapters: &[Adapter],
) -> Result<Choice> {
    let sample = match size {
        0..=262144 => 16 * 1024,
        262145..=4194304 => 64 * 1024,
        _ => 256 * 1024,
    };
    if send {
        choose(rt, steam, sample, adapters)
    } else {
        offer(rt, steam, sample, adapters)
    }
}

// Bound the number and lifetime of listeners even if the other side stalls.
// Dropping the set aborts all unused accept tasks.
fn offer(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    sample: usize,
    adapters: &[Adapter],
) -> Result<Choice> {
    let mut tasks = tokio::task::JoinSet::new();
    let mut offers = Vec::new();
    for a in adapters.iter().take(MAX) {
        if let Ok((endpoint, wire)) = rt.block_on(Endpoint::host(SocketAddr::new(a.ip, 0))) {
            let index = offers.len();
            offers.push(wire);
            let name = a.name.clone();
            tasks.spawn_on(
                async move {
                    let result = timeout(Duration::from_secs(12), async {
                        let mut tls = endpoint.open().await?;
                        let mut buf = vec![0; sample];
                        tls.read_exact(&mut buf).await?;
                        ensure!(buf.iter().all(|&b| b == 0x53));
                        tls.write_u8(1).await?;
                        tls.flush().await?;
                        Ok::<_, anyhow::Error>((tls, name))
                    })
                    .await;
                    (index, result.ok().and_then(Result::ok))
                },
                rt,
            );
        }
    }
    protocol::write_json(steam, &offers)?;
    let mut cmd = [0];
    steam.read_exact(&mut cmd)?;
    if cmd[0] == STEAM {
        return Ok(None);
    }
    ensure!(cmd[0] == 1);
    let mut bytes = vec![0; sample];
    steam.read_exact(&mut bytes)?;
    ensure!(bytes.iter().all(|&b| b == 0x53));
    steam.write_all(&[1])?;
    steam.flush()?;
    steam.read_exact(&mut cmd)?;
    if cmd[0] == STEAM {
        return Ok(None);
    }
    let wanted = cmd[0] as usize;
    ensure!(wanted < offers.len());
    let result = rt.block_on(async {
        while let Some(task) = tasks.join_next().await {
            if let Ok((i, result)) = task
                && i == wanted
            {
                return result;
            }
        }
        None
    });
    steam.write_all(&[u8::from(result.is_some())])?;
    steam.flush()?;
    Ok(result)
}

fn choose(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    sample: usize,
    adapters: &[Adapter],
) -> Result<Choice> {
    let offers: Vec<String> = serde_json::from_slice(&protocol::read_bounded(steam, 64 * 1024)?)?;
    ensure!(offers.len() <= MAX);
    let mut connections = tokio::task::JoinSet::new();
    for (index, wire) in offers.iter().enumerate() {
        let Some(peer) = wire
            .split(',')
            .nth(1)
            .and_then(|s| s.parse::<SocketAddr>().ok())
        else {
            continue;
        };
        if peer.port() < 1024 || wire.len() > 4096 {
            continue;
        }
        let fixture = cfg!(test) && peer.ip().is_loopback();
        if !fixture
            && (!net_adapters::usable(peer.ip()) || adapters.iter().any(|a| a.ip == peer.ip()))
        {
            continue;
        }
        let Ok(nic) = crate::net_probe::file_interface(peer) else {
            continue;
        };
        let Some(adapter) = adapters
            .iter()
            .find(|a| a.index == nic && a.ip.is_ipv4() == peer.is_ipv4())
        else {
            continue;
        };
        let Ok(endpoint) = Endpoint::guest(SocketAddr::new(adapter.ip, 0), wire) else {
            continue;
        };
        let name = adapter.name.clone();
        connections.spawn_on(
            async move {
                let tls = timeout(Duration::from_millis(1500), endpoint.open())
                    .await
                    .ok()?
                    .ok()?;
                Some((index, tls, name))
            },
            rt,
        );
    }
    let buf = vec![0x53; sample];
    // Establish concurrently but benchmark sequentially to avoid racing two
    // virtual adapters for the same physical uplink.
    let best = rt.block_on(async {
        let mut best = None;
        let until = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Some(task) = connections.join_next().await {
            let Ok(Some((i, mut tls, name))) = task else {
                continue;
            };
            let now = Instant::now();
            let deadline = until.min(tokio::time::Instant::now() + Duration::from_secs(2));
            if let Ok(Ok(1)) = tokio::time::timeout_at(deadline, async {
                tls.write_all(&buf).await?;
                tls.flush().await?;
                tls.read_u8().await
            })
            .await
            {
                let elapsed = now.elapsed();
                if best.as_ref().is_none_or(|(time, _, _, _)| elapsed < *time) {
                    best = Some((elapsed, i, tls, name));
                }
            }
        }
        best
    });
    let Some((elapsed, i, tls, name)) = best else {
        steam.write_all(&[STEAM])?;
        steam.flush()?;
        return Ok(None);
    };
    let start = Instant::now();
    steam.write_all(&[1])?;
    steam.write_all(&buf)?;
    steam.flush()?;
    let mut ack = [0];
    steam.read_exact(&mut ack)?;
    ensure!(ack == [1]);
    let direct = faster(elapsed, start.elapsed());
    steam.write_all(&[if direct { i as u8 } else { STEAM }])?;
    steam.flush()?;
    if direct {
        steam.read_exact(&mut ack)?;
        if ack == [1] {
            return Ok(Some((tls, name)));
        }
    }
    Ok(None)
}
fn faster(direct: Duration, steam: Duration) -> bool {
    direct < steam
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_steam::file::{Body, FileIo};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn steam_wins_ties_and_slower_direct_routes() {
        let fast = Duration::from_millis(3);
        let slow = Duration::from_millis(120);
        assert!(faster(fast, slow));
        assert!(!faster(slow, fast));
        assert!(!faster(fast, fast));
    }

    // The private Steam byte stream is simulated here. The route, TLS pin,
    // probe, framing and handover all use the production implementation.
    struct Control {
        tcp: TcpStream,
        rt: Handle,
        direct: bool,
        fail: usize,
        active: bool,
    }
    impl Read for Control {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.tcp.read(b)
        }
    }
    impl Write for Control {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if b.len() >= 16384 && !self.active {
                thread::sleep(Duration::from_millis(100));
            }
            self.tcp.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.tcp.flush()
        }
    }
    struct Fault(Link, usize);
    impl Lane for Fault {
        fn send(&mut self, b: &[u8]) -> io::Result<()> {
            if self.1 == 4 {
                self.1 = 1;
                return self.0.send(b);
            }
            if self.1 == 1 {
                self.0.rt.block_on(async {
                    self.0.tls.write_u32(b.len() as u32).await?;
                    self.0.tls.write_all(&b[..b.len() / 2]).await?;
                    self.0.tls.flush().await
                })?;
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.0.send(b)?;
            if self.1 == 2 {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            self.1 = self.1.saturating_sub(1);
            Ok(())
        }
        fn receive(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.receive(b)
        }
    }
    impl FileIo for Control {
        fn select(&mut self, send: bool, size: u64) -> io::Result<Option<Box<dyn Lane>>> {
            let rt = self.rt.clone();
            let local = self.tcp.local_addr()?;
            let adapters = if self.direct {
                vec![Adapter {
                    id: "test".into(),
                    name: "loopback".into(),
                    ip: local.ip(),
                    index: crate::net_probe::file_interface(local).unwrap(),
                }]
            } else {
                vec![]
            };
            let result = negotiate(&rt, self, send, size, &adapters).map_err(io::Error::other)?;
            assert_eq!(result.is_some(), self.direct);
            self.active = true;
            Ok(result.map(|(tls, _)| {
                Box::new(Fault(
                    Link {
                        rt,
                        tls,
                        root: PathBuf::new(),
                    },
                    self.fail,
                )) as Box<dyn Lane>
            }))
        }
    }

    #[test]
    fn file_routes_continue_without_duplicating_blocks_or_eating_steam_receipts() -> Result<()> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let data = (0..1_223_457).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        for (direct, fail) in [(false, 0), (true, 0), (true, 1), (true, 2), (true, 4)] {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let client = TcpStream::connect(listener.local_addr()?)?;
            let (server, _) = listener.accept()?;
            let wrap = |tcp: TcpStream| {
                tcp.set_nodelay(true).unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(12))).unwrap();
                Control {
                    tcp,
                    rt: rt.handle().clone(),
                    direct,
                    fail,
                    active: false,
                }
            };
            let mut a = wrap(client);
            let mut b = wrap(server);
            let n = data.len();
            let recv = thread::spawn(move || -> io::Result<Vec<u8>> {
                let mut out = vec![0; n];
                let mut body = Body::new(&mut b, false, n as u64)?;
                for part in out.chunks_mut(7001) {
                    body.read_exact(part)?
                }
                drop(body);
                b.write_all(b"stored")?;
                Ok(out)
            });
            let mut body = Body::new(&mut a, true, n as u64)?;
            for part in data.chunks(256 * 1024) {
                body.write_all(part)?
            }
            drop(body);
            let mut reply = [0; 6];
            a.read_exact(&mut reply)?;
            assert_eq!(&reply, b"stored");
            assert!(recv.join().unwrap()? == data);
        }
        Ok(())
    }
}
