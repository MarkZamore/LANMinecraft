//! MinecraftPortableBugReport. The caller initiates sending explicitly.
//! No archive bytes are sent before the authenticated recipient accepts.
use crate::{
    Account, PeerNetwork, SteamId,
    identity::ordinary_dir,
    protocol::{self, PROTOCOL_VERSION, REPORT, invalid},
    report_logs::{self, Sanitizer},
};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

mod java_tools;
pub use java_tools::save_java_failure;

const MAX: u64 = 64 * 1024 * 1024;
const RETENTION: u64 = 256 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(300);
pub use crate::report_logs::keep_debug;
pub struct Report<'a> {
    pub personal: &'a Path,
    pub game: Option<&'a Path>,
    pub account: &'a Account,
    pub nickname: &'a str,
    pub release: &'a str,
    pub pack_name: &'a str,
    pub pack_hash: &'a str,
    pub message: &'a str,
    pub environment: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    protocol: String,
    version: u32,
    report_id: String,
    sender_steam_id64: String,
    sender_persona_name: String,
    sender_player_name: String,
    message: String,
    created_at_utc: DateTime<Utc>,
    launcher_version: String,
    pack_name: String,
    pack_hash: String,
    archive_bytes: u64,
    archive_sha256: String,
    files: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ack {
    protocol: String,
    version: u32,
    ok: bool,
    stage: String,
    report_id: String,
    #[serde(default)]
    message: String,
}
impl Ack {
    fn new(id: &str, stage: &str, message: &str) -> Self {
        Self {
            protocol: REPORT.into(),
            version: PROTOCOL_VERSION,
            ok: stage != "Rejected",
            stage: stage.into(),
            report_id: id.into(),
            message: message.into(),
        }
    }
    fn check(&self, id: &str, stage: &str) -> io::Result<()> {
        if !self.ok {
            return Err(io::Error::other(if self.message.is_empty() {
                "Получатель не принял отчёт.".to_owned()
            } else {
                self.message.clone()
            }));
        }
        if self.protocol != REPORT
            || !protocol::compatible(self.version)
            || self.stage != stage
            || self.report_id != id
        {
            return Err(invalid(
                "Получатель не подтвердил нужный этап доставки этого отчёта.",
            ));
        }
        Ok(())
    }
}
fn normalize(message: &str) -> String {
    let mut n = 0;
    message
        .trim()
        .chars()
        .take_while(|c| {
            n += c.len_utf16();
            n <= 4000
        })
        .collect()
}

fn bundle(report: &Report<'_>) -> io::Result<(Manifest, Vec<u8>)> {
    ordinary_dir(report.personal)?;
    let root = report
        .personal
        .parent()
        .ok_or_else(|| invalid("Нет каталога Minecraft"))?;
    let sanitizer = Sanitizer::new(root)?;
    let now = Utc::now();
    let message = normalize(report.message);
    let mut env = if report.environment.is_object() {
        report.environment.clone()
    } else {
        json!({})
    };
    env["capturedAtUtc"] = json!(now);
    env["launcherVersion"] = json!(report.release);
    env["releaseNumber"] = json!(report.release);
    env["architecture"] = json!(std::env::consts::ARCH);
    env["framework"] = json!("Rust");
    if !env["operatingSystem"].is_string() {
        env["operatingSystem"] = json!(std::env::consts::OS);
    }
    env["packName"] = json!(report.pack_name);
    env["packHash"] = json!(report.pack_hash);
    if !env["steam"].is_object() {
        env["steam"] = json!({});
    }
    env["steam"]["steamId64"] = json!(report.account.id.to_string());
    env["steam"]["personaName"] = json!(report.account.persona);
    report_logs::capture_env(root, report.pack_name, &mut env);
    env["worlds"] = json!(report_logs::worlds(root));
    env["mods"] = json!(report_logs::mods(root, report.pack_name, report.game));
    sanitizer.clean_value(&mut env);
    // The files above use the local installation directory. The report shown
    // to a player uses the catalog title, which can differ after a rename.
    let title = env["packDisplayName"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(report.pack_name);
    let mut details = format!(
        "LANMinecraft bug report\r\ncreated: {now}\r\nplayer: {} ({})\r\nsteam: {}\r\nminecraft uuid: {}\r\nlauncher: {}\r\npack: {} ({})\r\ngame running: {}\r\n\r\n--- worlds on this machine ---\r\n",
        report.nickname,
        report.account.persona,
        report.account.id,
        report.account.uuid,
        report.release,
        title,
        report.pack_hash,
        env["gameRunning"]
    );
    if let Some(worlds) = env["worlds"].as_array() {
        for w in worlds {
            let text = |key: &str| w[key].as_str().unwrap_or_default();
            details.push_str(&format!(
                "  {} - сборка: {} ({}), создал: {}, сейчас у: {}\r\n",
                text("name"),
                text("buildName"),
                text("buildRelativePath"),
                text("ownerName"),
                text("holderName")
            ));
        }
        if worlds.is_empty() {
            details.push_str("(нет)\r\n");
        }
    }
    details.push_str(&format!(
        "\r\n--- what the player wrote ---\r\n{message}\r\n"
    ));
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("report.txt", opts)?;
    zip.write_all(details.as_bytes())?;
    zip.start_file("environment.json", opts)?;
    serde_json::to_writer_pretty(&mut zip, &env)?;
    let mut files = vec!["environment.json".to_owned()];
    let mut add_log = |name: &str, text: &str| -> io::Result<()> {
        if files.iter().any(|s| s.eq_ignore_ascii_case(name)) || !allowed(name) {
            return Ok(());
        }
        let mut opened = false;
        for line in text.lines() {
            if let Some(clean) = sanitizer.line(line) {
                if !opened {
                    zip.start_file(name, opts)?;
                    files.push(name.into());
                    opened = true;
                }
                zip.write_all(clean.as_bytes())?;
                zip.write_all(b"\r\n")?;
            }
        }
        Ok(())
    };
    java_tools::collect(report.personal, &mut add_log)?;
    report_logs::collect(report.personal, report.game, report.account.id, add_log)?;
    let data = zip.finish()?.into_inner();
    if data.len() as u64 > MAX {
        return Err(invalid("Отчёт получился больше 64 МиБ."));
    }
    let manifest = Manifest {
        protocol: REPORT.into(),
        version: PROTOCOL_VERSION,
        report_id: Uuid::new_v4().simple().to_string(),
        sender_steam_id64: report.account.id.to_string(),
        sender_persona_name: report.account.persona.clone(),
        sender_player_name: report.nickname.into(),
        message,
        created_at_utc: now,
        launcher_version: report.release.into(),
        pack_name: title.into(),
        pack_hash: report.pack_hash.into(),
        archive_bytes: data.len() as u64,
        archive_sha256: format!("{:X}", Sha256::digest(&data)),
        files,
    };
    Ok((manifest, data))
}

pub fn send(network: &PeerNetwork, peer: SteamId, report: &Report<'_>) -> io::Result<()> {
    send_with_progress(network, peer, report, |_, _| {})
}
pub fn send_with_progress(
    network: &PeerNetwork,
    peer: SteamId,
    report: &Report<'_>,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<()> {
    let (m, data) = bundle(report)?;
    let deadline = Instant::now() + DEADLINE;
    let mut stream = network.connect_file(peer)?;
    stream.set_read_timeout(DEADLINE);
    protocol::write_json(&mut stream, &m)?;
    protocol::read_json::<Ack>(&mut stream)?.check(&m.report_id, "Accepted")?;
    let mut sent = 0;
    progress(sent, m.archive_bytes);
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    stream.set_write_timeout(remaining()?);
    let mut body = crate::file::Body::new(&mut stream, true, m.archive_bytes)?;
    for part in data.chunks(256 * 1024) {
        remaining()?;
        body.write_all(part)?;
        sent += part.len() as u64;
        progress(sent, m.archive_bytes);
    }
    body.flush()?;
    drop(body);
    stream.set_read_timeout(remaining()?);
    protocol::read_json::<Ack>(&mut stream)?.check(&m.report_id, "Stored")
}

fn allowed(name: &str) -> bool {
    if matches!(
        name,
        "report.txt" | "environment.json" | "launcher/logs.log" | "steam/connection_log.txt"
    ) {
        return true;
    }
    let Some((dir, file)) = name.split_once('/') else {
        return false;
    };
    if file.is_empty()
        || file.len() > 255
        || file.starts_with('.')
        || file.contains(['/', '\\', ':', '<', '>', '?', '*', '"', '|'])
        || file.chars().any(char::is_control)
    {
        return false;
    }
    let stem = file
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4
    {
        return false;
    }
    let file = file.to_ascii_lowercase();
    match dir {
        "game" | "jvm" => file.ends_with(".log"),
        "crash-reports" => file.ends_with(".txt"),
        _ => false,
    }
}

fn validate(m: &Manifest, id: SteamId) -> io::Result<()> {
    if m.protocol != REPORT || !protocol::compatible(m.version) {
        return Err(invalid("Несовместимая версия отчёта."));
    }
    if m.sender_steam_id64 != id.to_string()
        || m.report_id.len() != 32
        || !m.report_id.bytes().all(|c| c.is_ascii_alphanumeric())
        || !(1..=MAX).contains(&m.archive_bytes)
        || m.archive_sha256.len() != 64
        || !m.archive_sha256.bytes().all(|c| c.is_ascii_hexdigit())
        || m.message.encode_utf16().count() > 4000
    {
        return Err(invalid("Неверная информация об отправителе или архиве."));
    }
    Ok(())
}

fn directory_at(parent: &Path, name: &str) -> io::Result<PathBuf> {
    ordinary_dir(parent)?;
    let dir = parent.join(name);
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    ordinary_dir(&dir)?;
    Ok(dir)
}

fn extract(data: &[u8], dir: &Path) -> io::Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(data))?;
    if archive.len() > 256 || archive.is_empty() {
        return Err(invalid("Неверное число файлов отчёта."));
    }
    let mut names = HashSet::new();
    let mut remaining = RETENTION;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.into_owned();
        if !allowed(&name)
            || !entry.is_file()
            || entry.is_symlink()
            || !names.insert(name.to_lowercase())
            || entry.size() > remaining
        {
            return Err(invalid("Неожиданные данные в архиве отчёта."));
        }
        let path = if let Some((folder, file)) = name.split_once('/') {
            directory_at(dir, folder)?.join(file)
        } else {
            dir.join(name)
        };
        let mut file = File::create_new(path)?;
        let expected = entry.size();
        let count = io::copy(&mut entry.by_ref().take(expected + 1), &mut file)?;
        if count != expected {
            return Err(invalid("Неверная длина файла отчёта."));
        }
        remaining -= count;
    }
    Ok(())
}

pub fn receive(
    stream: &mut impl crate::file::FileIo,
    peer: SteamId,
    persona: &str,
    first: &[u8],
    personal: &Path,
) -> io::Result<PathBuf> {
    let m: Manifest = serde_json::from_slice(first).map_err(invalid)?;
    let result = (|| -> io::Result<PathBuf> {
        validate(&m, peer)?;
        let root = directory_at(personal, "BugReports")?;
        let dest = root.join(format!(
            "{}-{peer}-{}",
            m.created_at_utc
                .with_timezone(&Local)
                .format("%Y%m%d-%H%M%S"),
            &m.report_id[..8]
        ));
        if dest.try_exists()? {
            return Err(invalid("Отчёт уже существует."));
        }
        protocol::write_json(stream, &Ack::new(&m.report_id, "Accepted", ""))?;
        let mut data = vec![0; m.archive_bytes as usize];
        crate::file::Body::new(stream, false, m.archive_bytes)?.read_exact(&mut data)?;
        if !format!("{:X}", Sha256::digest(&data)).eq_ignore_ascii_case(&m.archive_sha256) {
            return Err(invalid("Контрольная сумма отчёта не совпала."));
        }
        let stage = root.join(format!(".receiving-{}", Uuid::new_v4().simple()));
        fs::create_dir(&stage)?;
        let installed = (|| {
            extract(&data, &stage)?;
            let message = if m.message.is_empty() {
                "(nothing)"
            } else {
                &m.message
            };
            let mut file = File::create_new(stage.join("README.md"))?;
            write!(
                file,
                "# Bug report from {}\n\n- Steam: {persona} ({peer})\n- Sent: {}\n- Launcher: {}\n- Pack: {} ({})\n\n## What the player wrote\n\n{message}\n\n## Files\n\n- report.txt — сведения об игре и мирах\n- environment.json — среда, сборка и моды\n- launcher, game, steam, crash-reports, jvm — доступные журналы\n",
                m.sender_player_name,
                m.created_at_utc,
                m.launcher_version,
                m.pack_name,
                m.pack_hash
            )?;
            drop(file);
            fs::rename(&stage, &dest)
        })();
        if installed.is_err() {
            let _ = discard(&stage);
        }
        installed?;
        Ok(dest)
    })();
    match result {
        Ok(dir) => {
            protocol::write_json(stream, &Ack::new(&m.report_id, "Stored", ""))?;
            let _ = prune(personal);
            Ok(dir)
        }
        Err(e) => {
            let _ = protocol::write_json(
                stream,
                &Ack::new(&m.report_id, "Rejected", "Не удалось принять отчёт."),
            );
            Err(e)
        }
    }
}

fn size(dir: &Path, delete: bool, level: usize) -> io::Result<u64> {
    ordinary_dir(dir)?;
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() && !meta.is_symlink() {
            total += meta.len();
            if delete {
                fs::remove_file(&path)?;
            }
        } else if level == 0 {
            total += size(&path, delete, level + 1)?;
        } else {
            return Err(invalid("Неожиданный каталог отчёта."));
        }
    }
    if delete {
        fs::remove_dir(dir)?;
    }
    Ok(total)
}
fn discard(dir: &Path) -> io::Result<()> {
    size(dir, true, 0).map(|_| ())
}

pub fn prune(personal: &Path) -> io::Result<()> {
    ordinary_dir(personal)?;
    java_tools::prune(personal);
    let root = personal.join("BugReports");
    if !root.try_exists()? {
        return Ok(());
    }
    ordinary_dir(&root)?;
    let cutoff = SystemTime::now() - Duration::from_secs(30 * 86400);
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let fields = name.split('-').collect::<Vec<_>>();
        if let [date, time, id, suffix] = fields.as_slice()
            && date.len() == 8
            && time.len() == 6
            && date.bytes().chain(time.bytes()).all(|v| v.is_ascii_digit())
            && id.parse::<SteamId>().is_ok()
            && suffix.len() == 8
            && suffix.bytes().all(|v| v.is_ascii_alphanumeric())
            && ordinary_dir(&path).is_ok()
            && path.join("README.md").is_file()
        {
            dirs.push((entry.metadata()?.modified()?, path));
        }
    }
    dirs.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut total = 0;
    for (time, dir) in dirs {
        total += size(&dir, false, 0)?;
        if total > RETENTION || time < cutoff {
            discard(&dir)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Wire {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl crate::file::FileIo for Wire {}
    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for Wire {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn fixture(second: &str) -> (Manifest, Wire, SteamId) {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["report.txt", second] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"synthetic").unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let id = SteamId::new(76561198000000001).unwrap();
        let m = Manifest {
            protocol: REPORT.into(),
            version: 12,
            report_id: "abcdef12".repeat(4),
            sender_steam_id64: id.to_string(),
            sender_persona_name: "test".into(),
            sender_player_name: "Player".into(),
            message: "Обрыв".into(),
            created_at_utc: Utc::now(),
            launcher_version: "558".into(),
            pack_name: "Example".into(),
            pack_hash: "".into(),
            archive_bytes: bytes.len() as u64,
            archive_sha256: format!("{:X}", Sha256::digest(&bytes)),
            files: vec![second.into()],
        };
        (
            m,
            Wire {
                input: Cursor::new(bytes),
                output: Vec::new(),
            },
            id,
        )
    }
    #[test]
    fn java_failure_survives_scratch_cleanup_and_report_delivery_without_a_game() -> io::Result<()>
    {
        let mut sender = crate::tests::Fixture::new();
        let personal = sender.0.join("Personal");
        {
            let mut scratch = crate::tests::Fixture::new();
            let console = format!(
                "preflight failed at {}\naccessToken=private-value\n[CHAT] private-chat",
                sender.0.display()
            );
            for (name, text) in [
                ("console.txt", console.as_str()),
                (
                    "hs_err_pid42.log",
                    "# EXCEPTION_ACCESS_VIOLATION\n# Command Line: private-args\nEnvironment Variables:\nUSER=private-user",
                ),
                (
                    "Temp/replay_pid42.log",
                    "compile net/minecraft/Example main ()V\nprivate-data",
                ),
                ("hs_err_pid43.log", "# private-other-process"),
                ("hs_err_pid42.dmp", "private-memory"),
            ] {
                let file = scratch.0.join(name);
                fs::create_dir_all(file.parent().unwrap())?;
                scratch.1.push(name.into());
                fs::write(file, text)?;
            }
            scratch.1.push("Temp".into());
            save_java_failure(
                &sender.0,
                &scratch.0,
                "PortableIdentityPreflight",
                42,
                "0xc0000005",
            )?;
        }
        let logs = personal.join("Logs/JavaTools");
        let record = fs::read_dir(&logs)?.next().unwrap()?.path();
        sender
            .1
            .push(record.strip_prefix(&sender.0).unwrap().into());
        for dir in ["Personal/Logs/JavaTools", "Personal/Logs", "Personal"] {
            sender.1.push(dir.into());
        }
        let local = fs::read_to_string(record)?;
        assert!(!local.contains("private-"));
        assert!(!local.contains(sender.0.file_name().unwrap().to_str().unwrap()));

        let id = SteamId::new(76561198000000001).unwrap();
        let (manifest, data) = bundle(&Report {
            personal: &personal,
            game: None,
            account: &Account::new(id, "Test".into()),
            nickname: "Player",
            release: "567",
            pack_name: "",
            pack_hash: "",
            message: "Java failure",
            environment: json!({"gameRunning":false}),
        })?;
        let mut wire = Wire {
            input: Cursor::new(data),
            output: Vec::new(),
        };
        let mut receiver = crate::tests::Fixture::new();
        let dest = receive(
            &mut wire,
            id,
            "Test",
            &serde_json::to_vec(&manifest)?,
            &receiver.0,
        )?;
        let relative = dest.strip_prefix(&receiver.0).unwrap();
        for item in [
            "jvm/tool-1.log",
            "jvm/tool-1-hs_err_pid42.log",
            "jvm/tool-1-replay_pid42.log",
            "jvm",
            "README.md",
            "report.txt",
            "environment.json",
            "steam/connection_log.txt",
            "steam",
        ] {
            receiver.1.push(relative.join(item));
        }
        receiver.1.push(relative.to_owned());
        receiver.1.push("BugReports".into());
        assert_eq!(fs::read_dir(dest.join("jvm"))?.count(), 3);
        for (name, needle) in [
            ("jvm/tool-1.log", "preflight failed"),
            (
                "jvm/tool-1-hs_err_pid42.log",
                "# EXCEPTION_ACCESS_VIOLATION",
            ),
            (
                "jvm/tool-1-replay_pid42.log",
                "compile net/minecraft/Example",
            ),
        ] {
            assert!(manifest.files.iter().any(|file| file == name));
            let text = fs::read_to_string(dest.join(name))?;
            assert!(text.contains(needle));
            assert!(!text.contains("private-"));
        }
        let summary = fs::read_to_string(dest.join("jvm/tool-1.log"))?;
        assert!(summary.contains("PortableIdentityPreflight"));
        assert!(summary.contains("0xc0000005"));
        Ok(())
    }
    #[test]
    fn authenticated_transfer_acknowledges_only_a_verified_install() {
        let mut root = crate::tests::Fixture::new();
        let (m, mut wire, id) = fixture("game/latest.log");
        let header = serde_json::to_vec(&m).unwrap();
        let dest = receive(&mut wire, id, "Test", &header, &root.0).unwrap();
        let relative = dest.strip_prefix(&root.0).unwrap();
        for item in ["game/latest.log", "game", "README.md", "report.txt"] {
            root.1.push(relative.join(item));
        }
        root.1.push(relative.to_owned());
        root.1.push("BugReports".into());
        assert_eq!(
            fs::read(dest.join("game/latest.log")).unwrap(),
            b"synthetic"
        );
        let mut replies = wire.output.as_slice();
        for stage in ["Accepted", "Stored"] {
            protocol::read_json::<Ack>(&mut replies)
                .unwrap()
                .check(&m.report_id, stage)
                .unwrap();
        }
        assert!(replies.is_empty());
        assert!(receive(&mut wire, id, "Test", &header, &root.0).is_err());
    }
    #[test]
    fn reject_wrong_sender_before_accept_and_discard_corrupt_or_unsafe_contents() {
        let mut root = crate::tests::Fixture::new();
        root.1.push("BugReports".into());
        for mode in 0..4 {
            let (mut m, mut wire, id) = fixture(if mode == 3 {
                "game/a.exe"
            } else {
                "game/a.log"
            });
            match mode {
                0 => m.sender_steam_id64 = (id.get() + 1).to_string(),
                1 => m.archive_sha256 = "0".repeat(64),
                2 => wire.input.get_mut().truncate(20),
                _ => {}
            }
            assert!(
                receive(
                    &mut wire,
                    id,
                    "Test",
                    &serde_json::to_vec(&m).unwrap(),
                    &root.0
                )
                .is_err()
            );
            let mut replies = wire.output.as_slice();
            if mode == 0 {
                assert_eq!(wire.input.position(), 0);
            } else {
                protocol::read_json::<Ack>(&mut replies)
                    .unwrap()
                    .check(&m.report_id, "Accepted")
                    .unwrap();
                assert_eq!(fs::read_dir(root.0.join("BugReports")).unwrap().count(), 0);
            }
            assert_eq!(
                protocol::read_json::<Ack>(&mut replies).unwrap().stage,
                "Rejected"
            );
        }
    }
    #[test]
    fn ack_must_include_all_protocol_fields_and_match_stage_and_id() {
        assert!(
            serde_json::from_str::<Ack>(r#"{"ok":true,"stage":"Stored","reportId":"a"}"#).is_err()
        );
        let ack = Ack::new("a", "Stored", "");
        assert!(ack.check("a", "Accepted").is_err());
        assert!(ack.check("b", "Stored").is_err());
        ack.check("a", "Stored").unwrap();
    }
    #[test]
    fn rejects_file_aliases_and_unexpected_payloads() {
        for s in [
            "../a",
            "C:/file",
            "game/../x.log",
            "game/evil.exe",
            "game/a:b.log",
            "game/AUX.log",
            "game/CON.log",
            "game/x\\y.log",
            "launcher/a.bat",
        ] {
            assert!(!allowed(s));
        }
        for s in [
            "report.txt",
            "environment.json",
            "game/latest.log",
            "crash-reports/вчера.txt",
            "steam/connection_log.txt",
        ] {
            assert!(allowed(s));
        }
    }
    #[test]
    fn message_limit_uses_java_and_dotnet_units() {
        assert_eq!(normalize(&"🙂".repeat(2500)).encode_utf16().count(), 4000);
    }
}
