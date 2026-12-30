//! Explicit, interactive transport diagnostics. No mode runs during startup.
use crate::{
    PeerNetwork, SteamClient, SteamId,
    identity::ordinary_dir,
    native::{Event, Native},
    protocol::invalid,
};
use chrono::{DateTime, Local};
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, GetFileInformationByHandle,
    },
    System::Console::{AllocConsole, FreeConsole},
};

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
type Target = (SteamId, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Probe,
    Presence,
    Direct(Option<Target>),
    Stream(Option<Target>),
}

fn parse(args: &[String]) -> Result<Mode, &'static str> {
    let mode = args
        .first()
        .map_or(String::new(), |s| s.to_ascii_lowercase());
    let target = |command: &'static str| -> Result<Target, &'static str> {
        let peer = args
            .get(1)
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<SteamId>().ok())
            .ok_or(command)?;
        let size = args
            .get(2)
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(64);
        Ok((peer, size as u64 * MIB))
    };
    // SteamSpikeRunner handles the stream prefix first, then falls back
    // to a relay probe for unknown non-stream commands.
    Ok(match mode.as_str() {
        "stream-listen" => Mode::Stream(None),
        s if s.starts_with("stream") => Mode::Stream(Some(target("stream-connect")?)),
        "connect" => Mode::Direct(Some(target("connect")?)),
        "listen" => Mode::Direct(None),
        "presence" => Mode::Presence,
        _ => Mode::Probe,
    })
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

fn stream_test(net: PeerNetwork, outbound: Option<Target>, log: &mut impl Write) -> io::Result<()> {
    if let Some((id, total)) = outbound {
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

fn direct(sdk: &Native, outbound: Option<Target>, log: &mut impl Write) -> io::Result<()> {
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

fn execute(dll: &Path, mode: Mode, log: &mut File) -> io::Result<()> {
    let mut client = SteamClient::connect(dll).map_err(io::Error::other)?;
    note(
        log,
        &format!(
            "OK init {} ({})",
            client.account().persona,
            client.account().id
        ),
    )?;
    match mode {
        Mode::Stream(outbound) => {
            client.pump.raw_diagnostic = true;
            if outbound.is_none() {
                client.start_listening().map_err(io::Error::other)?;
            }
            let net = client.network();
            thread::scope(|scope| {
                let tester = scope.spawn(move || stream_test(net, outbound, log));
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
        Mode::Direct(outbound) => direct(&client.sdk, outbound, log),
        Mode::Presence => {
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
        Mode::Probe => {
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
    }
}

fn transcript(personal: &Path, now: DateTime<Local>) -> io::Result<(File, PathBuf)> {
    ordinary_dir(personal)?;
    let name = format!("steam-spike-{}.log", now.format("%Y%m%d-%H%M%S"));
    let path = personal.join("Logs").join(name);
    let _guards = lm_io::guard_parents(&path).map_err(io::Error::other)?;
    // Two sequential invocations within the same second share a transcript
    // in 558. Never follow a reparse point or append to a linked file.
    let mut log = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open from this check through the final write.
    if unsafe { GetFileInformationByHandle(log.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let meta = log.metadata()?;
    if !meta.is_file()
        || info.nNumberOfLinks != 1
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(invalid("Небезопасный файл журнала Steam"));
    }
    if meta.len() > 0 {
        let mut header = [0; 32];
        let n = log.read(&mut header)?;
        let body = header.get(11..n).unwrap_or_default();
        if header[0] != b'['
            || &header[9..11] != b"] "
            || !(body.starts_with(b"transcript: ")
                || body.starts_with(b"OK init ")
                || body.starts_with(b"FAIL "))
        {
            return Err(invalid("Неизвестный формат журнала Steam"));
        }
    }
    Ok((log, path))
}

fn diagnose<W: Write>(
    log: &mut W,
    args: &[String],
    perform: impl FnOnce(Mode, &mut W) -> io::Result<()>,
) -> io::Result<()> {
    match parse(args) {
        Err(command) => note(
            log,
            &format!("usage: --steam-spike {command} <friendSteamId64> [megabytes]"),
        )?,
        Ok(mode) => {
            if let Err(error) = perform(mode, log) {
                // 558 reports diagnostic failures in the transcript and
                // finishes normally without the launcher's error dialog.
                let name = match mode {
                    Mode::Direct(None) => "listen",
                    Mode::Direct(Some(_)) => "connect",
                    Mode::Stream(None) => "stream-listen",
                    Mode::Stream(Some(_)) => "stream-connect",
                    Mode::Probe => "probe",
                    Mode::Presence => "presence",
                };
                note(log, &format!("FAIL {name}: {error}"))?;
            }
        }
    }
    note(log, "done. Press Enter to close.")
}

/// Arguments start after the explicit --steam-spike switch.
pub fn run(dll: &Path, personal: &Path, args: &[String]) -> io::Result<()> {
    let (mut log, path) = transcript(personal, Local::now())?;
    // SAFETY: attach a console only to this interactive diagnostic process.
    let allocated = unsafe { AllocConsole() != 0 };
    let result = note(&mut log, &format!("transcript: {}", path.display()))
        .and_then(|()| diagnose(&mut log, args, |mode, log| execute(dll, mode, log)));
    if allocated {
        if result.is_ok() && io::stdin().is_terminal() {
            let _ = io::stdin().read_line(&mut String::new());
        }
        unsafe {
            FreeConsole();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{identity::BASE, tests::Fixture};
    use std::fs;

    #[test]
    fn six_modes_report_failures_without_failing_the_launcher() -> io::Result<()> {
        let peer = SteamId::new(BASE + 1).unwrap();
        let transfer = Some((peer, 7 * MIB));
        for (name, expected) in [
            ("probe", Mode::Probe),
            ("presence", Mode::Presence),
            ("listen", Mode::Direct(None)),
            ("connect", Mode::Direct(transfer)),
            ("stream-listen", Mode::Stream(None)),
            ("stream-connect", Mode::Stream(transfer)),
        ] {
            let args = [name.to_uppercase(), peer.to_string(), "7".to_owned()];
            let mut log = Vec::new();
            diagnose(&mut log, &args, |mode, _| {
                assert_eq!(mode, expected);
                Err(io::Error::other("synthetic failure"))
            })?;
            let text = String::from_utf8(log).unwrap();
            assert!(text.contains(&format!("FAIL {name}: synthetic failure")));
            assert!(text.ends_with("done. Press Enter to close.\n"));
        }
        Ok(())
    }

    #[test]
    fn missing_arguments_and_unknown_modes_follow_558() -> io::Result<()> {
        assert_eq!(parse(&[]), Ok(Mode::Probe));
        assert_eq!(parse(&["unexpected".into()]), Ok(Mode::Probe));
        assert_eq!(parse(&["stream-test".into()]), Err("stream-connect"));
        for name in ["connect", "stream-connect"] {
            for args in [vec![name.into()], vec![name.into(), "-1".into()]] {
                let mut log = Vec::new();
                diagnose(&mut log, &args, |_, _| panic!("unexpected connection"))?;
                assert!(String::from_utf8(log).unwrap().contains(&format!(
                    "usage: --steam-spike {name} <friendSteamId64> [megabytes]"
                )));
            }
        }
        let id = SteamId::new(BASE + 1).unwrap();
        for size in ["", "-1", "2147483648", "NaN"] {
            assert_eq!(
                parse(&["connect".into(), id.to_string(), size.into()]),
                Ok(Mode::Direct(Some((id, 64 * MIB))))
            );
        }
        Ok(())
    }

    #[test]
    fn same_second_appends_only_to_an_ordinary_transcript() -> io::Result<()> {
        let mut dir = Fixture::new();
        let now = Local::now();
        let (mut first, path) = transcript(&dir.0, now)?;
        dir.1 = vec![
            path.strip_prefix(&dir.0).unwrap().to_owned(),
            "other".into(),
            "Logs".into(),
        ];
        note(&mut first, "transcript: first")?;
        drop(first);
        let (mut second, next) = transcript(&dir.0, now)?;
        assert_eq!(path, next);
        note(&mut second, "transcript: second")?;
        drop(second);
        let content = fs::read_to_string(&path)?;
        assert!(content.contains("transcript: first"));
        assert!(content.ends_with("transcript: second\n"));
        let other = dir.0.join("other");
        fs::hard_link(&path, &other)?;
        assert!(transcript(&dir.0, now).is_err());
        assert_eq!(fs::read_to_string(&other)?, content);
        fs::remove_file(&other)?;
        fs::write(&path, "other data")?;
        assert!(transcript(&dir.0, now).is_err());
        assert_eq!(fs::read_to_string(path)?, "other data");
        Ok(())
    }
}
