//! Full-duplex streams atop reliable Steam messages. All SDK calls stay on
//! the pump thread. A slow reader pauses only its own bounded queue.
use crate::file::{Event, FileIo, Observer};
use crate::{
    SteamId,
    native::Native,
    protocol::{self, invalid},
};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

const PORT: i32 = 35656;
const MIB: usize = 1024 * 1024;
const MAX_PEERS: usize = 32;
const CHUNK: usize = 256 * 1024;
const IDLE: Duration = Duration::from_secs(90);
const CONNECT: Duration = Duration::from_secs(30);

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "Сеанс Steam завершён")
}
fn timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "Время ожидания ответа Steam истекло",
    )
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Buffers {
    input: VecDeque<u8>,
    output: VecDeque<Vec<u8>>,
    size: usize,
    pending: usize,
    paused: bool,
    closed: Option<String>,
    cancelled: bool,
}
#[derive(Default)]
struct Channel {
    buf: Mutex<Buffers>,
    changed: Condvar,
}
impl Channel {
    fn fail(&self, reason: String) {
        lock(&self.buf).closed = Some(reason);
        self.changed.notify_all();
    }

    fn wait_until(
        &self,
        deadline: Instant,
        ready: impl Fn(&Buffers) -> bool,
    ) -> io::Result<MutexGuard<'_, Buffers>> {
        let mut b = lock(&self.buf);
        loop {
            if b.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "Передача отменена",
                ));
            }
            if ready(&b) {
                return Ok(b);
            }
            if let Some(reason) = &b.closed {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    reason.clone(),
                ));
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(timeout());
            };
            b = self
                .changed
                .wait_timeout(b, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

#[derive(Clone)]
pub struct PeerStream {
    observer: Option<Observer>,
    receipt: Option<u64>,
    pub file_v2: bool,
    selector: Option<crate::file::Selector>,
    channel: Arc<Channel>,
    read_timeout: Duration,
    write_timeout: Duration,
}
impl crate::file::FileIo for PeerStream {
    fn select(&mut self, send: bool, size: u64) -> io::Result<Option<Box<dyn crate::file::Lane>>> {
        match self.selector.take() {
            Some(f) => f(self, send, size),
            None => Ok(None),
        }
    }
    fn event(&self, event: Event<'_>) {
        if let Some(f) = &self.observer {
            f(event)
        }
    }
    fn submitted(&mut self, done: u64, size: u64) {
        if self.observer.is_none() {
            return;
        }
        if done == size {
            self.receipt = Some(size)
        }
        self.event(Event::Bytes(
            done.saturating_sub(self.queued_bytes() as u64)
                .min(size.saturating_sub(1)),
            size,
        ))
    }
    fn cancelled(&self) -> bool {
        lock(&self.channel.buf).cancelled
    }
}
impl PeerStream {
    pub fn observe(&mut self, observer: Observer) {
        self.observer = Some(observer)
    }
    pub fn trace(&self, text: &str) {
        self.event(Event::Trace(text))
    }
    pub fn negotiated(&self) -> bool {
        self.selector.is_some()
    }
    pub fn set_selector(&mut self, selector: crate::file::Selector) {
        self.selector = Some(selector)
    }

    pub fn is_closed(&self) -> bool {
        let b = lock(&self.channel.buf);
        b.cancelled || b.closed.is_some()
    }
    fn new(channel: Arc<Channel>) -> Self {
        Self {
            channel,
            observer: None,
            receipt: None,
            file_v2: false,
            selector: None,
            read_timeout: IDLE,
            write_timeout: IDLE,
        }
    }
    pub fn set_read_timeout(&mut self, duration: Duration) {
        self.read_timeout = duration;
    }
    pub fn set_write_timeout(&mut self, duration: Duration) {
        self.write_timeout = duration;
    }
    pub fn queued_bytes(&self) -> usize {
        let b = lock(&self.channel.buf);
        b.size + b.pending
    }
    pub fn cancel(&self) {
        lock(&self.channel.buf).cancelled = true;
        self.channel.changed.notify_all();
    }
}

impl Read for PeerStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let deadline = Instant::now()
            .checked_add(self.read_timeout)
            .ok_or_else(timeout)?;
        // A Steam write queues data. Count bytes leaving its queue and
        // wait for a peer response before treating the last byte as received.
        let mut b = loop {
            let next = if self.receipt.is_some() {
                deadline.min(Instant::now() + Duration::from_millis(250))
            } else {
                deadline
            };
            match self.channel.wait_until(next, |b| !b.input.is_empty()) {
                Err(e) if e.kind() == io::ErrorKind::TimedOut && next < deadline => {
                    if let Some(size) = self.receipt {
                        self.event(Event::Bytes(
                            size.saturating_sub(self.queued_bytes() as u64)
                                .min(size - 1),
                            size,
                        ))
                    }
                }
                other => break other?,
            }
        };
        let n = b.input.read(out)?;
        if b.input.len() <= 4 * MIB {
            b.paused = false;
        }
        drop(b);
        if let Some(size) = self.receipt.take() {
            self.event(Event::Bytes(size, size))
        }
        Ok(n)
    }
}
impl Write for PeerStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut b = self.channel.wait_until(
            Instant::now()
                .checked_add(self.write_timeout)
                .ok_or_else(timeout)?,
            |b| b.size < 8 * MIB && b.output.len() < 1024,
        )?;
        if b.closed.is_some() {
            return Err(closed());
        }
        let len = data.len().min(CHUNK);
        b.output.push_back(data[..len].to_vec());
        b.size += len;
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        drop(
            self.channel.wait_until(
                Instant::now()
                    .checked_add(self.write_timeout)
                    .ok_or_else(timeout)?,
                |b| b.output.is_empty(),
            )?,
        );
        Ok(())
    }
}

pub struct Incoming {
    pub peer: SteamId,
    pub persona: String,
    pub stream: PeerStream,
    pub first: Vec<u8>,
    pub protocol: String,
}
type Reply = SyncSender<io::Result<PeerStream>>;
type Dial = (SteamId, Instant, Reply);

#[derive(Clone)]
pub struct PeerNetwork {
    observer: Option<Observer>,
    selector: Option<crate::file::Selector>,
    dial: SyncSender<Dial>,
    incoming: Arc<Mutex<Receiver<Incoming>>>,
}
impl PeerNetwork {
    pub fn observe(mut self, f: Observer) -> Self {
        self.observer = Some(f);
        self
    }
    pub fn with_files(mut self, selector: crate::file::Selector) -> Self {
        self.selector = Some(selector);
        self
    }
    pub fn connect_file(&self, peer: SteamId) -> io::Result<PeerStream> {
        let mut stream = self.open_file(peer)?;
        if let Some(f) = &self.observer {
            stream.observe(f.clone());
            if !stream.negotiated() {
                stream.trace(if self.selector.is_some() {
                    "Steam: нет согласования автовыбора с получателем"
                } else {
                    "Steam: автовыбор выключен отправителем"
                });
            }
        }
        Ok(stream)
    }
    fn open_file(&self, peer: SteamId) -> io::Result<PeerStream> {
        let Some(select) = &self.selector else {
            return self.connect(peer);
        };
        {
            let mut control = self.connect(peer)?;
            control.set_read_timeout(Duration::from_secs(3));
            control.set_write_timeout(Duration::from_secs(3));
            let sent = protocol::write_json(
                &mut control,
                &serde_json::json!({"protocol":protocol::NETWORK,"operation":"file1","fileVersion":2}),
            );
            let mut ack = [0];
            if sent.is_ok() && control.read_exact(&mut ack).is_ok() && matches!(ack[0], 1 | 2) {
                control.file_v2 = ack[0] == 2;
                control.set_read_timeout(IDLE);
                control.set_write_timeout(IDLE);
                control.set_selector(select.clone());
                return Ok(control);
            }
        }
        // Older launchers never received a file header. Retry the original
        // protocol exactly once, before creating any remote transaction.
        self.connect(peer)
    }

    /// Call from a worker, never from the SDK callback thread.
    pub fn connect(&self, peer: SteamId) -> io::Result<PeerStream> {
        self.connect_timeout(peer, CONNECT)
    }
    pub fn connect_timeout(&self, peer: SteamId, wait: Duration) -> io::Result<PeerStream> {
        let (tx, rx) = mpsc::sync_channel(1);
        let wait = wait.min(CONNECT);
        self.dial
            .try_send((peer, Instant::now() + wait, tx))
            .map_err(|e| match e {
                mpsc::TrySendError::Disconnected(_) => closed(),
                mpsc::TrySendError::Full(_) => {
                    io::Error::new(io::ErrorKind::WouldBlock, "Слишком много подключений Steam")
                }
            })?;
        rx.recv_timeout(wait).map_err(|e| match e {
            mpsc::RecvTimeoutError::Disconnected => closed(),
            _ => timeout(),
        })?
    }
    pub fn accept_timeout(&self, wait: Duration) -> io::Result<Option<Incoming>> {
        match lock(&self.incoming).recv_timeout(wait) {
            Ok(v) => Ok(Some(v)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(closed()),
        }
    }
}

struct Governor {
    next: Instant,
    hold: Instant,
    rate: i32,
    previous: f32,
}
impl Governor {
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            hold: now,
            rate: 4 * MIB as i32,
            previous: -1.0,
        }
    }
    fn decide(&self, now: Instant, q: f32) -> i32 {
        if q < 0.0 || now < self.hold {
            return self.rate;
        }
        if q < 0.90 && (self.previous < 0.0 || q <= self.previous) {
            return (self.rate - self.rate / 3).max(2 * MIB as i32);
        }
        if q >= 0.95 {
            return (self.rate + (self.rate / 4).max(MIB as i32)).min(100 * MIB as i32);
        }
        self.rate
    }
    fn update(&mut self, sdk: &Native, h: u32, q: f32, now: Instant) {
        if now < self.next || q < 0.0 {
            return;
        }
        self.next = now + Duration::from_secs(3);
        let rate = self.decide(now, q);
        self.previous = q;
        if rate == self.rate {
            return;
        }
        if rate < self.rate {
            self.hold = now + Duration::from_secs(12);
        }
        if sdk.configure(h, 10, 2 * MIB as i32) && sdk.configure(h, 11, rate) {
            self.rate = rate;
        }
    }
}

enum State {
    Dial(Reply),
    Accept,
    Header,
    Active,
}
struct Link {
    peer: SteamId,
    state: State,
    deadline: Instant,
    channel: Arc<Channel>,
    rate: Governor,
    orphaned: Option<Instant>,
}
impl Link {
    fn new(peer: SteamId, state: State, deadline: Instant) -> Self {
        Self {
            peer,
            state,
            deadline,
            channel: Arc::default(),
            rate: Governor::new(Instant::now()),
            orphaned: None,
        }
    }
    fn fail(&self, reason: String) {
        if let State::Dial(reply) = &self.state {
            let _ = reply.try_send(Err(io::Error::other(reason.clone())));
        }
        self.channel.fail(reason);
    }
    fn connected(&mut self) -> bool {
        match &self.state {
            State::Dial(tx) => {
                if tx
                    .try_send(Ok(PeerStream::new(self.channel.clone())))
                    .is_err()
                {
                    return false;
                }
                self.state = State::Active;
            }
            State::Accept => {
                self.state = State::Header;
                self.deadline = Instant::now() + Duration::from_secs(10);
            }
            _ => {}
        }
        true
    }
    fn route_header(
        &self,
        input: &mut VecDeque<u8>,
        persona: impl FnOnce() -> String,
        tx: &SyncSender<Incoming>,
    ) -> io::Result<bool> {
        if input.len() >= 4 {
            let n = u32::from_be_bytes([input[0], input[1], input[2], input[3]]) as usize;
            if !(1..=protocol::MAX_JSON_FRAME).contains(&n) {
                return Err(invalid("Неверная длина первого кадра"));
            }
            if input.len() >= 4 + n {
                let first = protocol::read_frame(input)?;
                #[derive(serde::Deserialize)]
                struct Header {
                    protocol: String,
                }
                let header: Header = serde_json::from_slice(&first).map_err(invalid)?;
                if !matches!(
                    header.protocol.as_str(),
                    protocol::HELLO
                        | protocol::PACK
                        | protocol::REPORT
                        | protocol::SKIN
                        | protocol::WAYPOINTS
                        | protocol::NETWORK
                        | protocol::WORLD
                ) {
                    return Err(invalid("Протокол не поддерживается"));
                }
                tx.try_send(Incoming {
                    peer: self.peer,
                    persona: persona(),
                    stream: PeerStream::new(self.channel.clone()),
                    first,
                    protocol: header.protocol,
                })
                .map_err(|_| closed())?;
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn step(
        &mut self,
        sdk: &Native,
        h: u32,
        tx: &SyncSender<Incoming>,
        now: Instant,
    ) -> io::Result<bool> {
        if !matches!(self.state, State::Active) && now >= self.deadline {
            return Err(timeout());
        }
        if matches!(self.state, State::Dial(_) | State::Accept) {
            return Ok(true);
        }
        let mut b = lock(&self.channel.buf);
        if b.cancelled {
            return Err(closed());
        }
        if matches!(self.state, State::Active) && Arc::strong_count(&self.channel) == 1 {
            if b.output.is_empty() {
                return Ok(false);
            }
            if now.duration_since(*self.orphaned.get_or_insert(now)) > IDLE {
                return Err(timeout());
            }
        }
        if !b.output.is_empty() || b.pending > 0 {
            if let Some(status) = sdk.status(h) {
                b.pending = status.pending.max(0) as usize;
                self.rate.update(sdk, h, status.quality, now);
            }
            for _ in 0..32 {
                let Some(chunk) = b.output.front() else { break };
                if b.pending > 8 * MIB || !sdk.send(h, chunk)? {
                    break;
                }
                let n = chunk.len();
                b.size -= n;
                b.pending += n;
                b.output.pop_front();
                self.channel.changed.notify_all();
            }
        }
        for _ in 0..32 {
            if b.paused {
                break;
            }
            let Some(data) = sdk.recv(h, self.peer)? else {
                break;
            };
            b.input.extend(data);
            b.paused = b.input.len() >= 16 * MIB;
            self.channel.changed.notify_all();
        }
        if matches!(self.state, State::Header)
            && self.route_header(&mut b.input, || sdk.persona(self.peer), tx)?
        {
            self.state = State::Active;
        }
        Ok(true)
    }
}

pub(crate) struct Pump {
    pub raw_diagnostic: bool,
    listen: u32,
    links: HashMap<u32, Link>,
    dial: Receiver<Dial>,
    incoming: SyncSender<Incoming>,
    pub network: PeerNetwork,
    pub warnings: Vec<String>,
}
fn accept_friend(
    peer: SteamId,
    friend: impl FnOnce(SteamId) -> bool,
    accept: impl FnOnce() -> bool,
) -> bool {
    friend(peer) && accept()
}

impl Pump {
    pub fn new() -> Self {
        let (tx, dial) = mpsc::sync_channel(MAX_PEERS);
        let (incoming, rx) = mpsc::sync_channel(MAX_PEERS);
        Self {
            raw_diagnostic: false,
            listen: 0,
            links: HashMap::new(),
            dial,
            incoming,
            network: PeerNetwork {
                selector: None,
                observer: None,
                dial: tx,
                incoming: Arc::new(Mutex::new(rx)),
            },
            warnings: vec![],
        }
    }
    pub fn listen(&mut self, sdk: &Native) -> Result<(), String> {
        if self.listen != 0 {
            return Ok(());
        }
        for (k, v) in [
            (11, 256 << 20),
            (10, 8 << 20),
            (9, 16 << 20),
            (47, 16 << 20),
            (48, 1024),
            (104, i32::MAX),
            (24, 30_000),
            (25, 60_000),
        ] {
            if !sdk.configure(0, k, v) {
                self.warnings
                    .push(format!("Steam отклонил параметр соединения {k} = {v}"));
            }
        }
        self.listen = sdk.listen(PORT);
        if self.listen == 0 {
            return Err("Steam не открыл канал передачи".into());
        }
        Ok(())
    }

    pub fn connected(&self) -> impl Iterator<Item = SteamId> + '_ {
        self.links
            .values()
            .filter(|l| matches!(l.state, State::Active))
            .map(|l| l.peer)
    }
    pub fn busy(&self) -> bool {
        !self.links.is_empty()
    }

    pub fn event(
        &mut self,
        sdk: &Native,
        conn: u32,
        peer: Option<SteamId>,
        listen: u32,
        state: i32,
        reason: String,
    ) {
        if state == 1 && listen != 0 {
            if let Some(id) = peer
                && listen == self.listen
                && self.links.len() < MAX_PEERS
                && accept_friend(id, |peer| sdk.friend(peer), || sdk.accept(conn))
            {
                self.links
                    .insert(conn, Link::new(id, State::Accept, Instant::now() + CONNECT));
                return;
            }
            sdk.close(conn, false);
            return;
        }
        if !matches!(state, 3..=5) {
            return;
        }
        if state == 3
            && let Some(link) = self.links.get_mut(&conn)
            && Some(link.peer) == peer
            && sdk.friend(link.peer)
            && link.connected()
        {
            if !self.raw_diagnostic || !matches!(link.state, State::Header) {
                return;
            }
            link.state = State::Active;
            if self
                .incoming
                .try_send(Incoming {
                    peer: link.peer,
                    persona: sdk.persona(link.peer),
                    stream: PeerStream::new(link.channel.clone()),
                    first: vec![],
                    protocol: "MinecraftPortableSpike".into(),
                })
                .is_ok()
            {
                return;
            }
        }
        if let Some(link) = self.links.remove(&conn) {
            // Manual dispatch may report a peer close in the same iteration
            // as its final ACK. Copy already received reliable bytes before
            // CloseConnection releases the native receive queue.
            if state == 4
                && matches!(link.state, State::Active)
                && let Ok(mut b) = link.channel.buf.lock()
            {
                for _ in 0..64 {
                    if b.input.len() >= 16 * MIB || b.cancelled {
                        break;
                    }
                    let Ok(Some(data)) = sdk.recv(conn, link.peer) else {
                        break;
                    };
                    b.input.extend(data);
                }
            }
            link.fail(if reason.is_empty() {
                "Соединение Steam закрыто".into()
            } else {
                reason
            });
        }
        sdk.close(conn, false);
    }
    pub fn step(&mut self, sdk: &Native) {
        let now = Instant::now();
        for (peer, deadline, reply) in self.dial.try_iter().take(MAX_PEERS) {
            if self.links.len() >= MAX_PEERS || deadline <= now || !sdk.friend(peer) {
                let _ = reply.try_send(Err(io::Error::other(
                    "Нет доступа к соединению с другом Steam",
                )));
                continue;
            }
            let h = sdk.dial(peer, PORT);
            if h == 0 {
                let _ = reply.try_send(Err(closed()));
                continue;
            }
            self.links
                .insert(h, Link::new(peer, State::Dial(reply), deadline));
        }
        self.links
            .retain(|&h, l| match l.step(sdk, h, &self.incoming, now) {
                Ok(true) => true,
                Ok(false) => {
                    sdk.close(h, true);
                    false
                }
                Err(err) => {
                    l.fail(err.to_string());
                    sdk.close(h, false);
                    false
                }
            });
    }
    pub fn shutdown(&mut self, sdk: &Native) {
        for (h, link) in self.links.drain() {
            link.fail(closed().to_string());
            sdk.close(h, false);
        }
        if self.listen != 0 {
            sdk.stop(self.listen);
            self.listen = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stranger_is_refused_before_accept_and_the_first_frame_routes_once() {
        let peer = SteamId::new(76561198000000002).unwrap();
        assert!(!accept_friend(
            peer,
            |_| false,
            || panic!("accepted stranger")
        ));
        assert!(!accept_friend(peer, |id| id == peer, || false));
        assert!(accept_friend(peer, |id| id == peer, || true));
        let link = Link::new(peer, State::Header, Instant::now() + IDLE);
        let (tx, rx) = mpsc::sync_channel(1);
        for kind in [
            protocol::SKIN,
            protocol::HELLO,
            protocol::PACK,
            protocol::WAYPOINTS,
            protocol::REPORT,
            protocol::NETWORK,
            protocol::WORLD,
        ] {
            let mut frame = Vec::new();
            protocol::write_json(
                &mut frame,
                &serde_json::json!({"protocol":kind, "version":1}),
            )
            .unwrap();
            let mut input: VecDeque<u8> = frame[..frame.len() - 1].iter().copied().collect();
            assert!(
                !link
                    .route_header(&mut input, || panic!("incomplete"), &tx)
                    .unwrap()
            );
            assert!(rx.try_recv().is_err());
            input.extend([frame[frame.len() - 1], 77]);
            assert!(
                link.route_header(&mut input, || "Sender".into(), &tx)
                    .unwrap()
            );
            let incoming = rx.try_recv().unwrap();
            assert_eq!(incoming.protocol, kind);
            assert_eq!(incoming.peer, peer);
            assert_eq!(incoming.persona, "Sender");
            assert_eq!(incoming.first, frame[4..]);
            assert_eq!(input, [77]);
            assert!(rx.try_recv().is_err());
        }
        for value in [
            serde_json::json!({}),
            serde_json::json!({"protocol":"unknown"}),
        ] {
            let mut frame = Vec::new();
            protocol::write_json(&mut frame, &value).unwrap();
            assert!(
                link.route_header(&mut frame.into(), || panic!("unregistered"), &tx)
                    .is_err()
            );
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn reliable_stream_reassembles_partial_reads_and_wakes_on_shutdown() {
        let c = Arc::new(Channel::default());
        let mut s = PeerStream::new(c.clone());
        lock(&c.buf).input.extend([1, 2, 3]);
        let mut b = [0; 2];
        s.read_exact(&mut b).unwrap();
        assert_eq!(b, [1, 2]);
        c.fail("lost".into());
        assert_eq!(s.read(&mut b).unwrap(), 1);
        assert_eq!(
            s.read(&mut b).unwrap_err().kind(),
            io::ErrorKind::ConnectionReset
        );
    }
    #[test]
    fn file_progress_counts_queue_and_waits_for_response() {
        let channel = Arc::new(Channel::default());
        let mut stream = PeerStream::new(channel.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        stream.observe(Arc::new(move |e| {
            if let Event::Bytes(done, _) = e {
                lock(&sink).push(done)
            }
        }));
        lock(&channel.buf).pending = 30;
        stream.submitted(100, 100);
        assert_eq!(*lock(&events), [70]);
        lock(&channel.buf).input.push_back(1);
        stream.read_exact(&mut [0]).unwrap();
        assert_eq!(*lock(&events), [70, 100]);
    }
    #[test]
    fn file_upgrade_requires_both_peers_and_falls_back_before_any_file_header() {
        for (local, remote) in [
            (false, None),
            (true, None),
            (true, Some(0)),
            (true, Some(1)),
            (true, Some(2)),
        ] {
            let peer = SteamId::new(76561198000000001).unwrap();
            let pump = Pump::new();
            let mut network = pump.network.clone();
            if local {
                network = network.with_files(Arc::new(|_, _, _| panic!("no body yet")));
            }
            std::thread::scope(|scope| {
                let sending = scope.spawn(move || network.connect_file(peer).unwrap());
                let dial = || {
                    let (id, _, reply) = pump.dial.recv_timeout(Duration::from_secs(5)).unwrap();
                    assert_eq!(id, peer);
                    let c = Arc::new(Channel::default());
                    reply.send(Ok(PeerStream::new(c.clone()))).unwrap();
                    c
                };
                let first = dial();
                if local {
                    // The real Steam pump drains output on its next tick.
                    let until = Instant::now() + Duration::from_secs(5);
                    while lock(&first.buf).size <= 4 {
                        assert!(Instant::now() < until);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let mut b = lock(&first.buf);
                    let data = b.output.drain(..).flatten().collect::<Vec<_>>();
                    let request: serde_json::Value =
                        protocol::read_json(&mut data.as_slice()).unwrap();
                    assert_eq!(
                        request,
                        serde_json::json!({"protocol":protocol::NETWORK,"operation":"file1","fileVersion":2})
                    );
                    if let Some(ack) = remote {
                        b.input.push_back(ack)
                    } else {
                        b.closed = Some("legacy".into())
                    }
                    first.changed.notify_all();
                }
                let expected = if local && !matches!(remote, Some(1 | 2)) {
                    dial()
                } else {
                    first
                };
                let stream = sending.join().unwrap();
                assert!(Arc::ptr_eq(&stream.channel, &expected));
                assert_eq!(
                    stream.selector.is_some(),
                    local && matches!(remote, Some(1 | 2))
                );
                assert!(pump.dial.try_recv().is_err());
            });
        }
    }

    #[test]
    fn report_sender_waits_for_matching_acceptance_and_storage() {
        use crate::reports::{Report, send_with_progress};
        use serde_json::{Value, json};
        use sha2::{Digest, Sha256};

        // Replace the SDK only. The sender still generates the real archive,
        // writes both frames to PeerStream and waits for confirmation.
        struct Receiver(Arc<Channel>);
        impl Drop for Receiver {
            fn drop(&mut self) {
                self.0.fail("scripted disconnect".into());
            }
        }
        impl Receiver {
            fn drain(&self, minimum: usize) -> Vec<u8> {
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    let mut b = lock(&self.0.buf);
                    if b.size >= minimum {
                        let bytes = b.output.drain(..).flatten().collect();
                        b.size = 0;
                        self.0.changed.notify_all();
                        return bytes;
                    }
                    drop(b);
                    assert!(Instant::now() < until, "receiver timed out");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            fn reply(&self, value: &Value) {
                let mut frame = Vec::new();
                protocol::write_json(&mut frame, value).unwrap();
                lock(&self.0.buf).input.extend(frame);
                self.0.changed.notify_all();
            }
        }
        let mut fixture = crate::tests::Fixture::new();
        let personal = fixture.0.join("Personal");
        fixture.1.push("Personal".into());
        std::fs::create_dir(&personal).unwrap();
        let peer = SteamId::new(76561198000000002).unwrap();
        let account =
            crate::Account::new(SteamId::new(76561198000000001).unwrap(), "Sender".into());
        let report = Report {
            personal: &personal,
            game: None,
            account: &account,
            nickname: "Sender",
            release: "576",
            pack_name: "",
            pack_hash: "",
            message: "synthetic",
            environment: json!({}),
        };
        for stage in ["Accepted", "Stored"] {
            for fault in [
                "reportId",
                "protocol",
                "stage",
                "newer",
                "zero",
                "missing-protocol",
                "missing-version",
                "missing-stage",
                "missing-reportId",
                "rejected",
                "null",
                "eof",
                "valid",
            ] {
                std::thread::scope(|scope| {
                    let pump = Pump::new();
                    let network = pump.network.clone();
                    let report = &report;
                    let sending = scope.spawn(move || {
                        let mut progress = Vec::new();
                        let result = send_with_progress(&network, peer, report, |n, total| {
                            progress.push((n, total))
                        });
                        (result, progress)
                    });
                    let (id, _, reply) = pump.dial.recv_timeout(Duration::from_secs(10)).unwrap();
                    assert_eq!(id, peer);
                    let receiver = Receiver(Arc::default());
                    reply.send(Ok(PeerStream::new(receiver.0.clone()))).unwrap();
                    let header = receiver.drain(5);
                    let m: Value = protocol::read_json(&mut header.as_slice()).unwrap();
                    let size = m["archiveBytes"].as_u64().unwrap();
                    assert!(size > 0);
                    let version = protocol::PROTOCOL_VERSION - u32::from(stage == "Stored");
                    let ack = |state: &str| {
                        json!({
                            "ok":true, "reportId":m["reportId"], "version":version,
                            "protocol":protocol::REPORT, "stage":state
                        })
                    };
                    if stage == "Stored" || fault == "valid" {
                        receiver.reply(&ack("Accepted"));
                        let data = receiver.drain(size as usize);
                        assert_eq!(data.len() as u64, size);
                        assert_eq!(m["archiveSha256"], format!("{:X}", Sha256::digest(data)));
                        assert!(!sending.is_finished());
                    }
                    let mut response = ack(stage);
                    match fault {
                        "reportId" => response["reportId"] = json!("another"),
                        "protocol" => response["protocol"] = json!(protocol::WORLD),
                        "stage" => {
                            response["stage"] = json!(if stage == "Accepted" {
                                "Stored"
                            } else {
                                "Accepted"
                            })
                        }
                        "newer" => response["version"] = json!(protocol::PROTOCOL_VERSION + 1),
                        "zero" => response["version"] = json!(0),
                        "rejected" => response["ok"] = json!(false),
                        "null" => response = Value::Null,
                        "valid" => response = ack("Stored"),
                        "eof" => (),
                        missing => {
                            response
                                .as_object_mut()
                                .unwrap()
                                .remove(missing.strip_prefix("missing-").unwrap());
                        }
                    }
                    if fault != "eof" {
                        receiver.reply(&response);
                    }
                    drop(receiver);
                    let (result, progress) = sending.join().unwrap();
                    assert_eq!(
                        result.is_ok(),
                        fault == "valid",
                        "{stage} {fault}: {result:?}"
                    );
                    if stage == "Accepted" && fault != "valid" {
                        assert!(progress.is_empty());
                    } else {
                        assert_eq!(progress.last(), Some(&(size, size)));
                    }
                });
            }
        }
    }

    #[test]
    fn timeout_and_cancellation_are_distinct() {
        let mut s = PeerStream::new(Arc::default());
        s.set_read_timeout(Duration::ZERO);
        assert_eq!(
            s.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        s.clone().cancel();
        assert_eq!(
            s.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }
    #[test]
    fn governor_ignores_stale_loss_during_recovery() {
        let t = Instant::now();
        let mut g = Governor::new(t);
        assert_eq!(g.decide(t, 0.98), 5 << 20);
        assert_eq!(g.decide(t, 0.7), g.rate - g.rate / 3);
        g.hold = t + Duration::from_secs(12);
        assert_eq!(g.decide(t, 0.7), g.rate);
    }
}
