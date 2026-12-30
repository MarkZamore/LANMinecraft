//! Explicit, interactive transport diagnostics. No mode runs during startup.
use crate::{
    PeerNetwork, SteamClient, SteamId,
    identity::ordinary_dir,
    native::{Event, Native},
    protocol::invalid,
};
use chrono::Local;
use std::{
    fs::{self, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Console::{AllocConsole, FreeConsole};

const CHUNK: usize = 256 * 1024;
const MIB: u64 = 1024 * 1024;

fn note(log: &mut impl Write, text: &str) -> io::Result<()> {
    let line = format!("[{}] {text}", Local::now().format("%H:%M:%S"));
    let _ = writeln!(io::stdout(), "{line}");
    writeln!(log, "{line}")?;
    log.flush()
}
fn payload() -> Vec<u8> {
    // Synthetic test bytes only. Never read the player's files.
    let mut data = vec![0; CHUNK];
    let mut n = 0x61dae557u32;
    for x in &mut data {
        n ^= n << 13;
        n ^= n >> 17;
        n ^= n << 5;
        *x = n as u8;
    }
    data
}
fn peer_args(args: &[String]) -> io::Result<(SteamId, u64)> {
    let peer = args
        .get(1)
        .ok_or_else(|| invalid("Укажите SteamID64 друга."))?
        .parse()
        .map_err(invalid)?;
    let size = args
        .get(2)
        .map(|s| s.parse::<u32>())
        .transpose()
        .map_err(invalid)?
        .unwrap_or(64);
    Ok((peer, u64::from(size) * MIB))
}
fn progress(
    log: &mut impl Write,
    label: &str,
    bytes: u64,
    start: Instant,
    details: &str,
) -> io::Result<()> {
    let mb = bytes as f64 / MIB as f64;
    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    note(
        log,
        &format!(
            "{label} {mb:.1} MB in {elapsed:.1} s = {:.2} MB/s {details}",
            mb / elapsed
        ),
    )
}

fn stream_test(net: PeerNetwork, args: &[String], log: &mut impl Write) -> io::Result<()> {
    if args[0].eq_ignore_ascii_case("stream-connect") {
        let (id, total) = peer_args(args)?;
        note(
            log,
            &format!("connecting to {id} through SteamPeerTransport"),
        )?;
        let mut s = net.connect(id)?;
        let data = payload();
        let now = Instant::now();
        let mut last = now;
        let mut sent = 0;
        while sent < total {
            s.write_all(&data)?;
            sent += CHUNK as u64;
            if last.elapsed() >= Duration::from_secs(2) {
                progress(log, "sent", sent, now, "")?;
                last = Instant::now();
            }
        }
        s.flush()?;
        let drain = Instant::now();
        while s.queued_bytes() > 0 && drain.elapsed() < Duration::from_secs(45) {
            thread::sleep(Duration::from_millis(10));
        }
        if s.queued_bytes() > 0 {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        progress(log, "OK sent", sent, now, "")
    } else {
        note(
            log,
            "listening through SteamPeerTransport; waiting for a friend",
        )?;
        let mut conn = loop {
            if let Some(c) = net.accept_timeout(Duration::from_secs(1))? {
                break c;
            }
        };
        note(log, &format!("accepted {} ({})", conn.peer, conn.persona))?;
        let mut data = vec![0; CHUNK];
        let now = Instant::now();
        let mut last = now;
        let mut count = 0;
        loop {
            match conn.stream.read(&mut data) {
                Ok(0) => break,
                Ok(len) => count += len as u64,
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset && count > 0 => break,
                Err(e) => return Err(e),
            }
            if last.elapsed() >= Duration::from_secs(2) {
                progress(log, "received", count, now, "")?;
                last = Instant::now();
            }
        }
        progress(log, "received before close", count, now, "")
    }
}

fn direct(sdk: &Native, args: &[String], log: &mut impl Write) -> io::Result<()> {
    let outbound = args[0]
        .eq_ignore_ascii_case("connect")
        .then(|| peer_args(args))
        .transpose()?;
    let port = 35656;
    let mut socket = 0;
    let mut active = 0;
    if let Some((peer, _)) = outbound {
        if !sdk.friend(peer) {
            return Err(invalid("Требуется подтверждённый друг Steam"));
        }
        active = sdk.dial(peer, port);
        if active == 0 {
            return Err(io::Error::other("Steam отказал в подключении"));
        }
    } else {
        socket = sdk.listen(port);
        if socket == 0 {
            return Err(io::Error::other("Steam отказал в прослушивании"));
        }
    }
    let result = (|| {
        note(log, &format!("Steam P2P virtual port {port}"))?;
        let data = payload();
        let mut started = Instant::now();
        let mut last = started;
        let mut other = None;
        let mut count = 0;
        loop {
            for event in sdk.events() {
                if let Event::Connection {
                    conn,
                    peer,
                    listen,
                    state,
                    reason,
                } = event
                {
                    note(log, &format!("connection {conn} state={state} {reason}"))?;
                    match state {
                        1 if listen != 0 => {
                            if socket != 0
                                && socket == listen
                                && active == 0
                                && peer.is_some_and(|p| sdk.friend(p))
                                && sdk.accept(conn)
                            {
                                active = conn;
                            } else {
                                sdk.close(conn, false);
                            }
                        }
                        3 if conn == active => {
                            let id = peer
                                .filter(|p| sdk.friend(*p))
                                .ok_or_else(|| invalid("Неизвестный друг Steam"))?;
                            if outbound.is_some_and(|(target, _)| target != id) {
                                return Err(invalid("SteamID64 не совпадает."));
                            }
                            other = Some(id);
                            started = Instant::now();
                            last = started;
                            note(log, &format!("connected {id} {}", sdk.route(active)))?;
                        }
                        4 | 5 if conn == active => {
                            progress(
                                log,
                                "processed before close",
                                count,
                                started,
                                &sdk.route(conn),
                            )?;
                            if outbound.is_some() {
                                return Err(io::Error::other("Steam прервал отправку"));
                            }
                            sdk.close(conn, false);
                            active = 0;
                            count = 0;
                            other = None;
                        }
                        _ => {}
                    }
                }
            }
            if let Some(id) = other {
                if let Some((_, total)) = outbound {
                    if count < total && sdk.send(active, &data)? {
                        count += data.len() as u64;
                    }
                    if count >= total && sdk.status(active).is_some_and(|s| s.pending == 0) {
                        return progress(log, "OK sent", count, started, &sdk.route(active));
                    }
                } else {
                    for _ in 0..32 {
                        let Some(packet) = sdk.recv(active, id)? else {
                            break;
                        };
                        count += packet.len() as u64;
                    }
                }
                if last.elapsed() >= Duration::from_secs(2) {
                    progress(
                        log,
                        if outbound.is_some() {
                            "sent"
                        } else {
                            "received"
                        },
                        count,
                        started,
                        &sdk.route(active),
                    )?;
                    last = Instant::now();
                }
            } else if outbound.is_some() && started.elapsed() > Duration::from_secs(45) {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            thread::sleep(Duration::from_millis(1));
        }
    })();
    if active != 0 {
        sdk.close(active, true);
    }
    if socket != 0 {
        sdk.stop(socket);
    }
    result
}

fn execute(dll: &Path, args: &[String], log: &mut std::fs::File) -> io::Result<()> {
    let mut client = SteamClient::connect(dll).map_err(io::Error::other)?;
    note(
        log,
        &format!(
            "OK init {} ({})",
            client.account().persona,
            client.account().id
        ),
    )?;
    match args
        .first()
        .map_or("probe".to_owned(), |s| s.to_lowercase())
        .as_str()
    {
        "stream-connect" | "stream-listen" => {
            client.pump.raw_diagnostic = true;
            if args[0].eq_ignore_ascii_case("stream-listen") {
                client.start_listening().map_err(io::Error::other)?;
            }
            let net = client.network();
            thread::scope(|scope| {
                let tester = scope.spawn(move || stream_test(net, args, log));
                while !tester.is_finished() {
                    if let Err(e) = client.pump_callbacks() {
                        drop(client);
                        return Err(io::Error::other(e));
                    }
                    thread::sleep(client.pump_interval());
                }
                tester
                    .join()
                    .map_err(|_| io::Error::other("Сбой потока проверки Steam"))?
            })
        }
        "connect" | "listen" => direct(&client.sdk, args, log),
        "presence" => {
            client.set_key("lanmc", "1");
            client.set_key("lanmc_v", "1");
            client.set_key("lanmc_name", &client.account().persona);
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(60) {
                client.pump_callbacks().map_err(io::Error::other)?;
                for friend in client.friends() {
                    client.request_presence(friend.id);
                    let marker = client.read_key(friend.id, "lanmc");
                    if !marker.is_empty() {
                        note(
                            log,
                            &format!(
                                "peer {} {} lanmc={} name={}",
                                friend.id,
                                friend.persona,
                                marker,
                                client.read_key(friend.id, "lanmc_name")
                            ),
                        )?;
                    }
                }
                thread::sleep(Duration::from_secs(3));
            }
            Ok(())
        }
        "probe" => {
            for _ in 0..10 {
                client.pump_callbacks().map_err(io::Error::other)?;
                let (status, network, message) = client.sdk.relay();
                note(
                    log,
                    &format!("relay {status}, avail-network {network}, ping location {message}"),
                )?;
                if status == 100 {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
            for friend in client.friends() {
                note(
                    log,
                    &format!(
                        "friend {} {} inApp480={} lobby={}",
                        friend.id,
                        friend.persona,
                        friend.in_shared_app,
                        client.sdk.lobby(friend.id)
                    ),
                )?;
            }
            Ok(())
        }
        _ => Err(invalid(
            "Допустимы probe, presence, listen, connect, stream-listen, stream-connect.",
        )),
    }
}

/// Arguments start after the explicit --steam-spike switch.
pub fn run(dll: &Path, personal: &Path, args: &[String]) -> io::Result<()> {
    ordinary_dir(personal)?;
    let dir = personal.join("Logs");
    if !dir.try_exists()? {
        fs::create_dir(&dir)?;
    }
    ordinary_dir(&dir)?;
    let name = format!("steam-spike-{}.log", Local::now().format("%Y%m%d-%H%M%S"));
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(name))?;
    // SAFETY: attach a console only to this interactive diagnostic process.
    let allocated = unsafe { AllocConsole() != 0 };
    let result = execute(dll, args, &mut log);
    if let Err(e) = &result {
        let _ = note(&mut log, &format!("FAIL {e}"));
    }
    if allocated {
        if io::stdin().is_terminal() {
            let _ = note(&mut log, "done. Press Enter to close.");
            let _ = io::stdin().read_line(&mut String::new());
        }
        unsafe {
            FreeConsole();
        }
    }
    result
}
