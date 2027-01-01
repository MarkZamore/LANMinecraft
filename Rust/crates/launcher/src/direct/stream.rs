//! Framing is inside TLS. Acknowledgements count bytes accepted by the Java
//! pipe. On reconnect both ends exchange those offsets before replay, dropping
//! partial TLS frames from the previous socket. No second copy of the world.
use super::*;
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawSocket, RawSocket},
    },
    path::PathBuf,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;
use windows_sys::Win32::Networking::WinSock::{SIO_TCP_INFO, TCP_INFO_v0, WSAIoctl};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ,
};

const BLOCK: usize = 32 * 1024;
const WINDOW: usize = 4 * 1024 * 1024;
const FIN: u16 = u16::MAX;
const DEAD: Duration = Duration::from_secs(6);
#[derive(Default)]
pub(super) struct Session {
    pub(super) received: u64,
    pub(super) base: u64,
    pending: VecDeque<u8>,
    eof: bool,
    telemetry: Option<Telemetry>,
}

// Only a fixed stage and an error kind go to the Java console. Never print
// the endpoint, an authentication message or a TLS payload.
fn interrupted(stage: &str, error: Option<io::Error>) -> Result<bool> {
    eprintln!(
        "[LANMinecraft] LAN {stage} failed ({:?})",
        error.map_or(io::ErrorKind::TimedOut, |e| e.kind())
    );
    Ok(false)
}

// The pending ring can wrap. Copy at most two slices, keeping replay bytes
// intact until an authenticated peer confirms their delivery.
fn append_frame(out: &mut Vec<u8>, pending: &VecDeque<u8>, off: usize, count: usize) {
    let (a, b) = pending.as_slices();
    let end = off + count;
    if off < a.len() {
        out.extend_from_slice(&a[off..end.min(a.len())]);
    }
    if end > a.len() {
        out.extend_from_slice(&b[off.saturating_sub(a.len())..end - a.len()]);
    }
}

impl Session {
    pub(super) fn start() -> Self {
        Self {
            telemetry: Telemetry::from_environment(),
            ..Self::default()
        }
    }

    pub(super) fn reconnected(&mut self) {
        if let Some(stats) = &mut self.telemetry {
            stats.reconnects = stats.reconnects.saturating_add(1);
            stats.sample = None;
            stats.latency = None;
        }
    }

    fn acknowledge(&mut self, n: u64, sent: u64) -> Result<()> {
        ensure!(
            n >= self.base && n <= sent && n - self.base <= self.pending.len() as u64,
            "invalid offset"
        );
        self.pending.drain(..(n - self.base) as usize);
        self.base = n;
        Ok(())
    }

    pub async fn pump(
        &mut self,
        mut channel: Channel,
        stdin: &mut (impl AsyncRead + Unpin),
        stdout: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool> {
        let exchange = async {
            channel.write_u64(self.received).await?;
            channel.flush().await?;
            channel.read_u64().await
        };
        let mut sent = match timeout(DEAD, exchange).await {
            Ok(Ok(sent)) => sent,
            Ok(Err(error)) => return interrupted("resume", Some(error)),
            Err(_) => return interrupted("resume", None),
        };
        self.acknowledge(sent, self.base + self.pending.len() as u64)?;
        // Addresses are for the current connection only, including after resume.
        let tcp = channel.get_ref().0;
        let socket = tcp.as_raw_socket();
        let addresses = self
            .telemetry
            .as_ref()
            .and_then(|_| tcp.local_addr().ok().zip(tcp.peer_addr().ok()));
        let (mut reader, mut writer) = io::split(channel);
        let mut last_ack = self.received;
        let mut count = 0;
        let mut flushing = false;
        let mut outgoing = Vec::with_capacity(BLOCK + 10);
        let mut plain = vec![0; BLOCK];
        let mut incoming = vec![0; BLOCK];
        let mut last_send = Instant::now();
        loop {
            // Keep the read future alive while the other direction makes
            // progress. read_exact is not cancellation safe between frames.
            let (ack, n) = {
                let read = async {
                    let ack = reader.read_u64().await?;
                    let n = reader.read_u16().await?;
                    if n as usize <= BLOCK {
                        reader.read_exact(&mut incoming[..n as usize]).await?;
                    }
                    io::Result::Ok((ack, n))
                };
                let mut read = std::pin::pin!(timeout(DEAD, read));
                loop {
                    let off = (sent - self.base) as usize;

                    if outgoing.is_empty() && !flushing {
                        count = (self.pending.len() - off).min(BLOCK);
                        if count > 0
                            || self.received - last_ack >= 65536
                            || last_send.elapsed() >= Duration::from_secs(1)
                            || self.eof
                        {
                            outgoing.extend(self.received.to_be_bytes());
                            let size = if self.eof && count == 0 {
                                FIN
                            } else {
                                count as u16
                            };
                            outgoing.extend(size.to_be_bytes());
                            append_frame(&mut outgoing, &self.pending, off, count);
                            last_ack = self.received;
                        }
                    }
                    let cap = (WINDOW - self.pending.len()).min(BLOCK);
                    let pause = last_send + Duration::from_secs(1);
                    tokio::select! {
                        packet = &mut read => match packet {
                            Ok(Ok(frame)) => break frame,
                            Ok(Err(e))=>return interrupted("read",Some(e)),
                            Err(_)=>return interrupted("read",None),
                        },
                        got = stdin.read(&mut plain[..cap]), if cap != 0 && !self.eof && outgoing.is_empty() && !flushing => {
                            let len = got?;
                            self.eof = len == 0;
                            self.pending.extend(&plain[..len]);
                        }
                        _ = tokio::time::sleep_until(pause), if outgoing.is_empty() && !flushing => {}
                        // Never wait exclusively for a congested writer: both
                        // peers must be able to drain their TLS read buffers.
                        r = async {
                            if flushing {
                                writer.flush().await.map(|()| None)
                            } else {
                                writer.write(&outgoing).await.map(Some)
                            }
                        }, if flushing || !outgoing.is_empty() => match r {
                            Ok(None) => {
                                if self.eof && count == 0 {return Ok(true)}
                                flushing = false;
                                last_send = Instant::now();
                            }
                            Ok(Some(0)) | Err(_) if self.eof && count==0=>return Ok(true),
                            Ok(Some(0))=>return interrupted("write",Some(io::ErrorKind::WriteZero.into())),
                            Err(e)=>return interrupted("write",Some(e)),
                            Ok(Some(bytes)) => {
                                outgoing.drain(..bytes);
                                if outgoing.is_empty() {
                                    sent += count as u64;
                                    if count > 0 && let Some(stats) = &mut self.telemetry {
                                        stats.sent(sent);
                                    }
                                    flushing = true;
                                }
                            }
                        }
                    }
                }
            };
            self.acknowledge(ack, sent)?;
            if let (Some(stats), Some((local, peer))) = (&mut self.telemetry, addresses) {
                // Both split halves are still alive. Never save this handle
                // across a reconnect or move it to another thread.
                stats.observe(ack, self.pending.len(), local.ip(), peer.ip(), || {
                    tcp_info(socket).map(|info| (info.BytesRetrans, info.RttUs))
                });
            }
            if n == FIN {
                return Ok(true);
            }
            ensure!(n as usize <= BLOCK, "oversize");
            if n > 0 {
                stdout.write_all(&incoming[..n as usize]).await?;
                stdout.flush().await?;
                self.received += n as u64;
            }
        }
    }
}

/// Windows reports a cumulative 32-bit byte count for this TCP connection.
/// A replacement socket starts its own count. Unsupported stacks return None.
pub(crate) fn tcp_info(socket: RawSocket) -> Option<TCP_INFO_v0> {
    let version = 0u32;
    let mut info = TCP_INFO_v0::default();
    let mut returned = 0;
    // SAFETY: synchronous read on the live channel. Input and output are
    // disjoint and sized to the requested version; no pointers escape.
    let result = unsafe {
        WSAIoctl(
            socket as usize,
            SIO_TCP_INFO,
            std::ptr::from_ref(&version).cast(),
            size_of::<u32>() as u32,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<TCP_INFO_v0>() as u32,
            &mut returned,
            std::ptr::null_mut(),
            None,
        )
    };
    (result == 0 && returned as usize == size_of::<TCP_INFO_v0>()).then_some(info)
}

/// Sampling rides existing frame acknowledgements and idle heartbeats. No
/// diagnostic packet, worker or polling timer is added to the game stream.
struct Telemetry {
    request: PathBuf,
    output: PathBuf,
    _parents: Vec<File>,
    active: Option<File>,
    next: Instant,
    sample: Option<(u64, Instant)>,
    latency: Option<(u64, Instant)>,
    reconnects: u32,
}

impl Telemetry {
    #[cfg(not(feature = "desktop"))]
    fn from_environment() -> Option<Self> {
        None
    }

    #[cfg(feature = "desktop")]
    fn from_environment() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("LM_NETWORK_DIR")?);
        let peer = std::env::var("LM_NETWORK_ID")
            .ok()?
            .parse::<lm_steam::SteamId>()
            .ok()?;
        let root = std::env::current_exe().ok()?.with_file_name("Minecraft");
        let session = dir.file_name()?.to_str()?;
        if session.len() != 32 || !session.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let expected = lm_io::safe_join(
            &root,
            &std::path::Path::new("Launcher/NoticeOverlay/Sessions").join(session),
        )
        .ok()?;
        if dir != expected && !dir.as_os_str().eq_ignore_ascii_case(expected.as_os_str()) {
            return None;
        }
        let request = expected.join("network.request");
        let parents = lm_io::guard_existing_parents(&root, &request).ok()?;
        Some(Self {
            request,
            output: expected.join(format!("direct-{peer}.tsv")),
            _parents: parents,
            active: None,
            next: Instant::now(),
            sample: None,
            latency: None,
            reconnects: 0,
        })
    }

    fn requested(&self, now: i64) -> bool {
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.request)
        else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if !meta.is_file()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || meta.len() > 24
        {
            return false;
        }
        let mut line = String::new();
        file.take(25).read_to_string(&mut line).is_ok()
            && line.len() <= 24
            && line
                .trim()
                .parse::<i64>()
                .is_ok_and(|expiry| (1..=30_000).contains(&expiry.saturating_sub(now)))
    }

    fn sent(&mut self, offset: u64) {
        if self.active.is_some() && self.sample.is_none() {
            self.sample = Some((offset, Instant::now()));
        }
    }

    fn observe(
        &mut self,
        ack: u64,
        pending: usize,
        local: IpAddr,
        peer: IpAddr,
        transport: impl FnOnce() -> Option<(u32, u32)>,
    ) {
        let now = Instant::now();
        if let Some((offset, start)) = self.sample
            && ack >= offset
        {
            // Includes peer batching and dispatch to the receiving Java pipe.
            // This is an application ACK delay, not an ICMP ping.
            self.latency = Some(((now - start).as_millis() as u64, now));
            self.sample = None;
        }
        if now < self.next {
            return;
        }
        self.next = now + Duration::from_secs(1);
        let epoch = chrono::Utc::now().timestamp_millis();
        #[cfg(feature = "desktop")]
        let enabled = super::monitoring(false).is_some();
        #[cfg(not(feature = "desktop"))]
        let enabled = true;
        if !enabled || !self.requested(epoch) {
            self.active = None;
            self.sample = None;
            self.latency = None;
            return;
        }
        if self.active.is_none() {
            // Never follow or overwrite a pre-existing file. The OS closes the
            // last handle and removes the sample even if Java kills this helper.
            self.active = OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&self.output)
                .ok();
        }
        if let Some(file) = &mut self.active {
            let latency = self
                .latency
                .filter(|(_, at)| now - *at <= Duration::from_secs(3))
                .map_or(-1, |(ms, _)| ms as i64);
            let info = transport();
            let bytes = info.map_or(-1, |(bytes, _)| i64::from(bytes));
            let rtt = info
                .map(|(_, us)| us)
                .filter(|&us| us > 0 && us != u32::MAX)
                .map_or(-1, i64::from);
            let row = format!(
                "{epoch}\t{local}\t{peer}\t{latency}\t{pending}\t{}\t{bytes}\t{rtt}\n",
                self.reconnects
            );
            if file
                .rewind()
                .and_then(|()| file.write_all(row.as_bytes()))
                .and_then(|()| file.set_len(row.len() as u64))
                .is_err()
            {
                self.active = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_diagnostics_are_short_lived_and_only_on_request() -> Result<()> {
        let name = format!("probe-{}", std::process::id());
        let request = std::env::current_exe()?.with_file_name(format!("{name}.request"));
        let output = request.with_extension("tsv");
        let mut input = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&request)?;
        #[cfg(feature = "desktop")]
        let _watch = super::super::monitoring(true).unwrap();
        let mut stats = Telemetry {
            request,
            output: output.clone(),
            _parents: Vec::new(),
            active: None,
            next: Instant::now(),
            sample: None,
            latency: None,
            reconnects: 2,
        };
        let now = chrono::Utc::now().timestamp_millis();
        write!(input, "{}", now + 30_000)?;
        assert!(stats.requested(now));
        assert!(!stats.requested(now - 1));
        assert!(!stats.requested(now + 30_000));
        let ip = IpAddr::from([127, 0, 0, 1]);
        stats.observe(0, 32, ip, ip, || None);
        assert!(std::fs::read_to_string(&output)?.ends_with("\t-1\t32\t2\t-1\t-1\n"));
        stats.sent(32);
        stats.next = Instant::now();
        stats.observe(32, 0, ip, ip, || Some((1234, 3400)));
        let data = std::fs::read_to_string(&output)?;
        let fields: Vec<_> = data.trim_end().split('\t').collect();
        assert_eq!(fields.len(), 8);
        assert!(fields[3].parse::<u64>().is_ok());
        assert_eq!(&fields[4..], &["0", "2", "1234", "3400"]);
        drop(input);
        stats.next = Instant::now();
        stats.observe(32, 0, ip, ip, || panic!("TCP sampled without demand"));
        assert!(!output.try_exists()?);
        Ok(())
    }

    #[test]
    fn replay_frame_handles_every_ring_boundary() {
        let mut q = VecDeque::from_iter(0u8..16);
        for _ in 0..16 {
            let first = q.pop_front().unwrap();
            q.push_back(first);
            for start in 0..=16 {
                for end in start..=16 {
                    let mut frame = vec![99];
                    append_frame(&mut frame, &q, start, end - start);
                    assert_eq!(frame[0], 99);
                    assert!(frame[1..].iter().eq(q.range(start..end)));
                }
            }
        }
    }
    #[test]
    fn replay_cannot_roll_back_or_skip_bytes() {
        let mut s = Session {
            pending: VecDeque::from(*b"abcdef"),
            ..Default::default()
        };
        s.acknowledge(3, 5).unwrap();
        assert_eq!(s.pending, b"def");
        assert!(s.acknowledge(2, 5).is_err());
        assert!(s.acknowledge(6, 5).is_err());
        assert!(s.acknowledge(7, 7).is_err());
        s.acknowledge(6, 6).unwrap();
        assert!(s.pending.is_empty());
    }
}
