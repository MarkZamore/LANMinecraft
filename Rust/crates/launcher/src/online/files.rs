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
    pub(super) fn accept_file(&mut self, mut data: Incoming, v2: bool) -> Result<()> {
        let tx = self.tx.clone();
        let enabled = self.model.network.auto_files;
        let owner = self.account.as_ref().context("Steam")?.id;
        let route = selector(self.workers.clone());
        self.workers.spawn_blocking(move || {
            let steam = &mut data.stream;
            steam.file_v2 = v2;
            if steam
                .write_all(&[if enabled { if v2 { 2 } else { 1 } } else { 0 }])
                .is_err()
                || !enabled
            {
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
    name: String,
    rt: Handle,
    tls: Channel,
}
impl Lane for Link {
    fn name(&self) -> &str {
        &self.name
    }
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
}
fn selector(rt: Handle) -> Selector {
    Arc::new(move |steam, send, size| {
        let adapters = net_adapters::list().unwrap_or_else(|_| {
            steam.trace("Не удалось получить список сетей Windows");
            Vec::new()
        });
        if adapters.is_empty() {
            steam.trace("Нет доступных локальных адаптеров")
        }
        let mut trace = vec![];
        let v2 = steam.file_v2;
        let result = negotiate(&rt, steam, send, size, &adapters, v2, &mut trace);
        for line in trace {
            steam.trace(&line)
        }
        if result.is_err() {
            steam.trace("Согласование каналов прервано")
        }
        let result =
            result.map_err(|_| io::Error::other("Ошибка согласования передачи в Steam"))?;
        let Some((tls, name)) = result else {
            return Ok(None);
        };
        Ok(Some(Box::new(Link {
            name,
            rt: rt.clone(),
            tls,
        })))
    })
}
pub(super) fn outgoing(network: PeerNetwork, app: &Controller) -> PeerNetwork {
    if app.model.network.auto_files {
        network.with_files(selector(app.workers.clone()))
    } else {
        network
    }
}

type Choice = Option<(Channel, String)>;
const REVERSE: u8 = 254;

#[derive(Clone, Copy)]
struct Trial {
    bytes: usize,
    v2: bool,
    reverse: bool,
}
impl Trial {
    fn new(size: u64, v2: bool) -> Self {
        let bytes = match size {
            0..=262144 => 16 * 1024,
            262145..=4194304 => 64 * 1024,
            _ => 256 * 1024,
        };
        Self {
            bytes: if v2 { bytes * 4 } else { bytes },
            v2,
            reverse: false,
        }
    }
    fn rounds(self) -> impl Iterator<Item = usize> {
        [if self.v2 { 8192 } else { 0 }, self.bytes]
            .into_iter()
            .filter(|n| *n != 0)
    }
    fn payload(self) -> Vec<u8> {
        // Identical, non-repeating synthetic traffic on both transports.
        // Older clients expect 0x53 in every byte.
        let mut buf = vec![0x53; self.bytes];
        if self.v2 {
            let mut x = 0x537189afu32;
            for word in buf.as_chunks_mut::<4>().0 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                word.copy_from_slice(&x.to_le_bytes());
            }
        }
        buf
    }
}

// Only durations or fixed failure codes cross Steam. The recipient supplies
// its own adapter labels. Never log wire offers, addresses or raw I/O errors.
#[derive(serde::Serialize, serde::Deserialize)]
struct Results {
    direct: [i64; MAX],
    steam: i64,
}
impl Results {
    fn new() -> Self {
        Self {
            direct: [-1; MAX],
            steam: 0,
        }
    }
    fn describe(&self, names: &[String], trial: Trial) -> String {
        let value = |us: i64| match us {
            -1 => "маршрут недоступен".into(),
            -2 => "не удалось открыть TCP/TLS".into(),
            -3 => "таймаут TCP/TLS".into(),
            -4 => "нет ответа на замер".into(),
            -5 => "нет локального адаптера".into(),
            -6 => "адрес исключён".into(),
            t if t > 0 => format!(
                "{:.2} Мбит/с за {:.2} мс",
                trial.bytes as f64 * 8. / t as f64,
                t as f64 / 1000.
            ),
            _ => "без замера".into(),
        };
        let mut list = names
            .iter()
            .zip(self.direct)
            .map(|(name, t)| format!("{name} — {}", value(t)))
            .collect::<Vec<_>>();
        list.push(format!("Steam — {}", value(self.steam)));
        format!(
            "{} · {} КиБ · {}",
            if trial.reverse {
                "обратное подключение"
            } else {
                "обычное подключение"
            },
            trial.bytes / 1024,
            list.join(" · ")
        )
    }
}
fn micros(elapsed: Duration) -> i64 {
    elapsed.as_micros().max(1) as i64
}

fn negotiate(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    send: bool,
    size: u64,
    adapters: &[Adapter],
    v2: bool,
    trace: &mut Vec<String>,
) -> Result<Choice> {
    let mut trial = Trial::new(size, v2);
    for reverse in [false, true] {
        trial.reverse = reverse;
        let (selected, retry) = if send != reverse {
            choose(rt, steam, trial, adapters, trace)?
        } else {
            offer(rt, steam, trial, adapters, trace)?
        };
        if !retry {
            return Ok(selected);
        }
        trace.push("Нет прямого соединения. Меняем сторону, открывающую входящий порт.".into());
    }
    Ok(None)
}

async fn listen_probe(mut tls: Channel, trial: Trial, buf: Arc<Vec<u8>>) -> Result<Channel> {
    let mut input = vec![0; trial.bytes];
    for n in trial.rounds() {
        if trial.reverse {
            ensure!(tls.read_u8().await? == 1);
            tls.write_all(&buf[..n]).await?;
        } else {
            tls.read_exact(&mut input[..n]).await?;
            ensure!(input[..n] == buf[..n]);
            tls.write_u8(1).await?;
        }
        tls.flush().await?;
    }
    Ok(tls)
}

async fn client_probe(tls: &mut Channel, trial: Trial, buf: &[u8]) -> Result<Duration> {
    let mut input = vec![0; trial.bytes];
    let mut elapsed = Duration::ZERO;
    for n in trial.rounds() {
        let start = Instant::now();
        if trial.reverse {
            tls.write_u8(1).await?;
            tls.flush().await?;
            tls.read_exact(&mut input[..n]).await?;
            ensure!(input[..n] == buf[..n]);
        } else {
            tls.write_all(&buf[..n]).await?;
            tls.flush().await?;
            ensure!(tls.read_u8().await? == 1);
        }
        elapsed = start.elapsed();
    }
    Ok(elapsed)
}

fn steam_probe(
    steam: &mut (impl Read + Write),
    trial: Trial,
    client: bool,
    buf: &[u8],
) -> Result<Duration> {
    let mut input = vec![0; trial.bytes];
    let mut elapsed = Duration::ZERO;
    for n in trial.rounds() {
        let start = Instant::now();
        if client {
            steam.write_all(&[1])?;
            if !trial.reverse {
                steam.write_all(&buf[..n])?
            }
            steam.flush()?;
            if trial.reverse {
                steam.read_exact(&mut input[..n])?;
                ensure!(input[..n] == buf[..n]);
            } else {
                let mut ack = [0];
                steam.read_exact(&mut ack)?;
                ensure!(ack == [1]);
            }
        } else {
            if n == trial.bytes && trial.v2 {
                let mut marker = [0];
                steam.read_exact(&mut marker)?;
                ensure!(marker == [1]);
            }
            if trial.reverse {
                steam.write_all(&buf[..n])?
            } else {
                steam.read_exact(&mut input[..n])?;
                ensure!(input[..n] == buf[..n]);
                steam.write_all(&[1])?;
            }
            steam.flush()?;
        }
        elapsed = start.elapsed();
    }
    Ok(elapsed)
}

fn offer(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    trial: Trial,
    adapters: &[Adapter],
    trace: &mut Vec<String>,
) -> Result<(Choice, bool)> {
    let mut tasks = tokio::task::JoinSet::new();
    let mut offers = Vec::new();
    let mut names = Vec::new();
    let bytes = Arc::new(trial.payload());
    for a in adapters.iter().take(MAX) {
        let Ok((endpoint, wire)) = rt.block_on(Endpoint::host(SocketAddr::new(a.ip, 0))) else {
            trace.push(format!("{}: не удалось открыть входящий порт", a.name));
            continue;
        };
        let index = offers.len();
        offers.push(wire);
        names.push(label(a));
        let name = a.name.clone();
        let buf = bytes.clone();
        tasks.spawn_on(
            async move {
                let result = timeout(Duration::from_secs(12), async {
                    listen_probe(endpoint.open().await?, trial, buf).await
                })
                .await;
                (
                    index,
                    result.ok().and_then(Result::ok).map(|tls| (tls, name)),
                )
            },
            rt,
        );
    }
    protocol::write_json(steam, &offers)?;
    let mut cmd = [0];
    steam.read_exact(&mut cmd)?;
    if cmd[0] == 1 {
        steam_probe(steam, trial, false, &bytes)?;
        steam.read_exact(&mut cmd)?;
    }
    if trial.v2 {
        let info: Results = serde_json::from_slice(&protocol::read_bounded(steam, 1024)?)?;
        if names.is_empty() {
            trace.push("Нет локальных адресов для входящего подключения.".into())
        }
        trace.push(info.describe(&names, trial));
    } else {
        trace.push("Замер на стороне отправителя версии 573.".into());
    }
    if cmd[0] == STEAM {
        return Ok((None, false));
    }
    if cmd[0] == REVERSE && trial.v2 && !trial.reverse {
        return Ok((None, true));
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
    if result.is_none() {
        trace.push("Прямой канал закрылся до начала передачи.".into())
    }
    Ok((result, false))
}
fn label(a: &Adapter) -> String {
    format!("{} IPv{}", a.name, if a.ip.is_ipv4() { 4 } else { 6 })
}

fn choose(
    rt: &Handle,
    steam: &mut (impl Read + Write),
    trial: Trial,
    adapters: &[Adapter],
    trace: &mut Vec<String>,
) -> Result<(Choice, bool)> {
    let offers: Vec<String> = serde_json::from_slice(&protocol::read_bounded(steam, 64 * 1024)?)?;
    ensure!(offers.len() <= MAX);
    let mut results = Results::new();
    let mut names = (1..=offers.len())
        .map(|i| format!("Кандидат {i}"))
        .collect::<Vec<_>>();
    let mut connections = tokio::task::JoinSet::new();
    for (index, wire) in offers.iter().enumerate() {
        results.direct[index] = -6;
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
        results.direct[index] = -1;
        let Ok(nic) = crate::net_probe::file_interface(peer) else {
            continue;
        };
        results.direct[index] = -5;
        let Some(adapter) = adapters
            .iter()
            .find(|a| a.index == nic && a.ip.is_ipv4() == peer.is_ipv4())
        else {
            continue;
        };
        names[index] = label(adapter);
        results.direct[index] = -2;
        let Ok(endpoint) = Endpoint::guest(SocketAddr::new(adapter.ip, 0), wire) else {
            continue;
        };
        let name = adapter.name.clone();
        connections.spawn_on(
            async move {
                (
                    index,
                    name,
                    timeout(Duration::from_secs(2), endpoint.open()).await,
                )
            },
            rt,
        );
    }
    let buf = trial.payload();
    // Connect concurrently but test sequentially on shared physical uplinks.
    let best = rt.block_on(async {
        let mut best = None;
        let until = tokio::time::Instant::now() + Duration::from_secs(7);
        while let Some(task) = connections.join_next().await {
            let Ok((i, name, conn)) = task else { continue };
            let mut tls = match conn {
                Ok(Ok(tls)) => tls,
                Err(_) => {
                    results.direct[i] = -3;
                    continue;
                }
                _ => continue,
            };
            let deadline = until.min(tokio::time::Instant::now() + Duration::from_secs(3));
            results.direct[i] = -4;
            if let Ok(Ok(elapsed)) =
                tokio::time::timeout_at(deadline, client_probe(&mut tls, trial, &buf)).await
            {
                results.direct[i] = micros(elapsed);
                if best.as_ref().is_none_or(|(time, _, _, _)| elapsed < *time) {
                    best = Some((elapsed, i, tls, name))
                }
            }
        }
        best
    });
    if offers.is_empty() {
        trace.push("Другая сторона не предложила прямых каналов.".into())
    }
    let cmd = if let Some((elapsed, i, _, _)) = &best {
        let speed = steam_probe(steam, trial, true, &buf)?;
        results.steam = micros(speed);
        if faster(*elapsed, speed) {
            *i as u8
        } else {
            STEAM
        }
    } else if trial.v2 && !trial.reverse {
        REVERSE
    } else {
        STEAM
    };
    trace.push(results.describe(&names, trial));
    steam.write_all(&[cmd])?;
    if trial.v2 {
        protocol::write_json(steam, &results)?
    }
    steam.flush()?;
    if cmd == STEAM || cmd == REVERSE {
        return Ok((None, cmd == REVERSE));
    }
    let mut ack = [0];
    steam.read_exact(&mut ack)?;
    if ack != [1] {
        trace.push("Нет подтверждения прямого канала.".into());
        return Ok((None, false));
    }
    Ok((best.map(|(_, _, tls, name)| (tls, name)), false))
}
fn faster(direct: Duration, steam: Duration) -> bool {
    direct < steam
}

use lm_steam::file::{Event, Observer};
use std::sync::{Mutex, atomic::AtomicU64};
#[derive(Default)]
struct Meter {
    route: String,

    origin: Option<(Instant, u64)>,
    window: Option<(Instant, u64)>,
    last: Option<Instant>,
    speed: f64,
    fraction: f32,
}
fn rate(bps: f64) -> String {
    let (unit, scale) = if bps >= 1048576. {
        ("МБ", 1048576.)
    } else if bps >= 1024. {
        ("КБ", 1024.)
    } else {
        ("Б", 1.)
    };
    format!("{:.1} {unit}/с", bps / scale).replace('.', ",")
}
impl Meter {
    fn start(&mut self, at: Instant, base: u64, name: &str) {
        self.route = name.to_owned();
        self.window = Some((at, base));
        self.origin = self.window;
        self.last = Some(at);
        self.speed = 0.;
    }
    fn update(&mut self, at: Instant, done: u64, size: u64) -> Option<(String, f32)> {
        let (since, bytes) = if done == size {
            self.origin?
        } else {
            self.window?
        };
        if done < size
            && self
                .last
                .is_some_and(|last| at.duration_since(last) < Duration::from_millis(200))
        {
            return None;
        }
        let span = at.duration_since(since).as_secs_f64();
        if span > 0. && (done == size || span > 0.08 || self.speed == 0.) {
            self.speed = done.saturating_sub(bytes) as f64 / span;
        }
        if span >= 1. {
            self.window = Some((at, done))
        }
        self.last = Some(at);
        Some((
            rate(self.speed),
            if done == size {
                1.
            } else {
                (done as f32 / size.max(1) as f32).min(1. - f32::EPSILON)
            },
        ))
    }
}
pub(super) fn observe(app: &Controller, slot: usize, sending: bool) -> (u64, Observer) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let tx = app.tx.clone();
    let root = app.mc.clone();
    let meter = Mutex::new(Meter::default());
    let prefix = format!(
        "Передача файла #{id}, {}, {}",
        ["мир", "сборка", "логи"][slot],
        if sending {
            "отправка"
        } else {
            "приём"
        }
    );
    let listener: Observer = Arc::new(move |event| {
        let mut m = meter.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let (speed, fraction) = match event {
            Event::Trace(line) => {
                log(&root, &format!("{prefix}: {line}"));
                return;
            }
            Event::Selecting => {
                m.route = "Выбор сети…".into();
                (String::new(), -1.)
            }
            Event::Route(name, offset) => {
                log(
                    &root,
                    &format!("{prefix}: канал {name}, позиция {offset} Б"),
                );
                m.start(Instant::now(), offset, name);
                ("…".into(), if offset == 0 { 0. } else { m.fraction })
            }
            Event::Bytes(done, total) => {
                let Some(update) = m.update(now, done, total) else {
                    return;
                };
                if done == total {
                    log(
                        &root,
                        &format!(
                            "{prefix}: {} · {total} Б, средняя скорость последнего канала {}",
                            m.route, update.0
                        ),
                    );
                }
                update
            }
        };
        m.fraction = fraction;
        let route = m.route.clone();
        tx.post(move |app| {
            let state = &mut app.model.file_stats[slot];
            if state.id <= id {
                *state = lm_desktop::FileStats {
                    id,
                    route,
                    speed,
                    fraction,
                    sending,
                    finished: false,
                };
            }
            Ok(())
        })
    });
    (id, listener)
}

pub(super) fn finish(app: &mut Controller, slot: usize, id: u64, success: bool) {
    let stats = &mut app.model.file_stats[slot];
    if id == 0 || stats.id != id {
        return;
    }
    log(
        &app.mc,
        &format!(
            "Передача файла #{id}: {}",
            if success {
                "завершена"
            } else {
                "не завершена"
            }
        ),
    );
    if success && stats.fraction >= 1. {
        stats.finished = true
    } else {
        *stats = Default::default()
    }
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
    #[test]
    fn meter_tracks_latest_transport_and_waits_for_receipt() {
        let start = Instant::now();
        let mut m = Meter::default();
        m.start(start, 0, "Wi-Fi");
        assert!(m.update(start, 1, 100).is_none());
        assert_eq!(
            m.update(start + Duration::from_secs(1), 1048576, 20000000)
                .unwrap()
                .0,
            "1,0 МБ/с"
        );
        assert!(
            m.update(start + Duration::from_secs(2), 19999999, 20000000)
                .unwrap()
                .1
                < 1.
        );
        m.start(start, 1048576, "Steam");
        assert_eq!(
            m.update(start + Duration::from_secs(1), 1049600, 1049600),
            Some(("1,0 КБ/с".into(), 1.))
        );
    }
    struct Control {
        tcp: TcpStream,
        rt: Handle,
        direct: bool,
        v2: bool,
        reverse: bool,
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
            let mut trace = vec![];
            let v2 = self.v2;
            let result = if self.reverse && !send {
                let trial = Trial::new(size, true);
                assert!(offer(&rt, self, trial, &[], &mut trace).unwrap().1);
                choose(
                    &rt,
                    self,
                    Trial {
                        reverse: true,
                        ..trial
                    },
                    &adapters,
                    &mut trace,
                )
                .unwrap()
                .0
            } else {
                negotiate(&rt, self, send, size, &adapters, v2, &mut trace)
                    .map_err(io::Error::other)?
            };
            let report = trace.join(" ");
            assert!(!report.contains("127.0.0.1"));
            if self.direct && v2 {
                assert!(report.contains("Мбит/с") && report.contains("loopback"));
                assert_eq!(report.contains("обратное подключение"), self.reverse)
            }
            assert_eq!(result.is_some(), self.direct);
            self.active = true;
            Ok(result.map(|(tls, _)| {
                Box::new(Fault(
                    Link {
                        name: "Test".into(),
                        rt,
                        tls,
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
        for (v2, reverse, direct, fail) in [
            (false, false, true, 0),
            (true, true, true, 0),
            (true, false, false, 0),
            (true, false, true, 0),
            (true, false, true, 1),
            (true, false, true, 2),
            (true, false, true, 4),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let client = TcpStream::connect(listener.local_addr()?)?;
            let (server, _) = listener.accept()?;
            let wrap = |tcp: TcpStream| {
                tcp.set_nodelay(true).unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(12))).unwrap();
                Control {
                    tcp,
                    rt: rt.handle().clone(),
                    v2,
                    reverse,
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
