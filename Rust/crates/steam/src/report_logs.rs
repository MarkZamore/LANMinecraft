//! Read-only collection for a user-requested report. The collector never
//! uploads by itself. Do not include chat, typed commands or credentials.
use crate::{
    SteamId,
    identity::{BASE, ordinary_dir},
    native::steam_logs,
};
use chrono::{Local, NaiveDateTime};
use flate2::read::MultiGzDecoder;
use regex::{Captures, Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const SUPPORT: usize = 2 * 1024 * 1024;
const LIVE: usize = 10 * 1024 * 1024;
const REDACT: &str = "<REDACTED>";

pub struct Sanitizer {
    content: Regex,
    credentials: Regex,
    hidden: Regex,
    paths: Vec<(Regex, &'static str)>,
}
impl Sanitizer {
    pub fn new(root: &Path) -> io::Result<Self> {
        let build = |re: &str| {
            RegexBuilder::new(re)
                .case_insensitive(true)
                .build()
                .map_err(io::Error::other)
        };
        let mut paths = Vec::new();
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        for (p, label) in [(Some(root), "<APP_ROOT>"), (home.as_deref(), "<USER_HOME>")] {
            if let Some(p) = p
                && p.is_absolute()
                && p.parent().is_some()
            {
                let path = p.to_string_lossy().replace('\\', "/");
                paths.push((build(&regex::escape(&path).replace('/', r"[\\/]"))?, label));
            }
        }
        Ok(Self {
            paths,
            content: build(
                r#"(?x)\[(?:CHAT|CHAT_PREVIEW|COMMAND)\]|ChatComponent|ServerChatEvent|(?:received|sending|signed|unsigned)\s+chat|(?:^|:\s)(?:\[[^\]\n]+\]\s*)?<[^>\r\n]{1,64}>\s+|(?:chat|message)\s+from\s+[^:\r\n]+:|["'](?:chat|chat[_-]?message|command|command[_-]?text|command_history)["']\s*:|issued\s+(?:a\s+)?server\s+command|execut(?:e|ed|ing)\s+(?:a\s+)?command|command\s+feedback|command_history|^\s*(?:chat|command)\s*:"#,
            )?,
            credentials: build(
                r#"(?x)
                (?P<header>\b(?:set-cookie|cookie)\s*:\s*).+|
                (?P<prefix>
                (?:--)?(?:[a-z0-9_]*(?:token|secret|password|passwd|cookie|authorization|api[_-]?key)|session(?:id)?|oauth[_-]?code|access\s+token|client\s+secret|refresh\s+token|api\s+key)
                ["']?(?:\s*[:=]\s*|\s+(?:(?:is|was)\s+)?)
                (?:(?:basic|bearer)\s+)?
                )(?:"(?:[^"\\]|\\.)*"?|'(?:[^'\\]|\\.)*'?|[^\s,;&}\]]+)
            "#,
            )?,
            hidden: build(
                r#"(?x)\bbearer\s+[a-z0-9._~+/=-]{8,}|\beyJ[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}|https?://[^\s/:@]+:[^\s/@]+@"#,
            )?,
        })
    }
    pub fn line(&self, raw: &str) -> Option<String> {
        if self.content.is_match(raw) {
            return None;
        }
        let mut text = raw.to_owned();
        for (pattern, label) in &self.paths {
            if let std::borrow::Cow::Owned(v) = pattern.replace_all(&text, *label) {
                text = v;
            }
        }
        let clean = self.credentials.replace_all(&text, |m: &Captures<'_>| {
            let prefix = m
                .name("prefix")
                .or_else(|| m.name("header"))
                .map_or("", |m| m.as_str());
            format!("{prefix}{REDACT}")
        });
        Some(self.hidden.replace_all(&clean, REDACT).into_owned())
    }

    pub fn clean_value(&self, value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, v) in map {
                    let k = key.to_lowercase();
                    if [
                        "secret",
                        "password",
                        "passwd",
                        "apikey",
                        "api_key",
                        "token",
                        "cookie",
                        "authorization",
                        "sessionid",
                    ]
                    .iter()
                    .any(|s| k.contains(s))
                    {
                        *v = Value::String(REDACT.into());
                    } else {
                        self.clean_value(v);
                    }
                }
            }
            Value::Array(items) => {
                for v in items {
                    self.clean_value(v);
                }
            }
            Value::String(s) => {
                *s = self
                    .line(s)
                    .unwrap_or_else(|| "<REMOVED_USER_CONTENT>".into())
            }
            _ => {}
        }
    }
}

fn ordinary_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !m.is_symlink())
}

fn log_reader(p: &Path) -> io::Result<Box<dyn Read>> {
    if !ordinary_file(p) {
        return Err(io::Error::other("Недоступный журнал"));
    }
    let file = File::open(p)?;
    Ok(
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gz")) {
            Box::new(MultiGzDecoder::new(file))
        } else {
            Box::new(file)
        },
    )
}

pub(crate) fn read_log(p: &Path, max: usize) -> io::Result<String> {
    if !ordinary_file(p) {
        return Err(io::Error::other("Недоступный журнал"));
    }
    let mut out = Vec::new();
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gz")) {
        let mut file = log_reader(p)?;
        let mut block = [0; 32768];
        let mut tail = VecDeque::<u8>::new();
        let mut cut = false;
        loop {
            let n = file.read(&mut block)?;
            if n == 0 {
                break;
            }
            tail.extend(&block[..n]);
            if tail.len() > max {
                tail.drain(..tail.len() - max);
                cut = true;
            }
        }
        if cut {
            while let Some(b) = tail.pop_front() {
                if b == b'\n' {
                    break;
                }
            }
        }
        out.extend(tail);
    } else {
        let mut f = File::open(p)?;
        let size = f.metadata()?.len();
        if size > max as u64 {
            let head = max / 4;
            out.resize(head, 0);
            f.read_exact(&mut out)?;
            out.truncate(out.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1));
            out.extend(format!("[launcher] ... {} bytes of this log are not in this report; its beginning and its end are ...\n",size-max as u64).bytes());
            f.seek(SeekFrom::End(-((max - head) as i64)))?;
            let mut tail = Vec::new();
            f.take(max as u64).read_to_end(&mut tail)?;
            if let Some(i) = tail.iter().position(|&c| c == b'\n') {
                out.extend(&tail[i + 1..]);
            }
        } else {
            f.take(max as u64).read_to_end(&mut out)?;
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn children(path: &Path) -> Vec<PathBuf> {
    if ordinary_dir(path).is_err() {
        return vec![];
    }
    let mut paths = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect::<Vec<_>>();
    paths.sort_by_cached_key(|p| p.to_string_lossy().to_lowercase());
    paths
}
fn latest(root: &Path, filter: impl Fn(&str) -> bool, max: usize) -> Vec<PathBuf> {
    let cutoff = SystemTime::now() - Duration::from_secs(86400);
    let mut paths = children(root)
        .into_iter()
        .filter(|p| {
            ordinary_file(p)
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| filter(&s.to_lowercase()))
        })
        .filter_map(|p| {
            let m = p.metadata().ok()?.modified().ok()?;
            (m > cutoff).then_some((m, p))
        })
        .collect::<Vec<_>>();
    paths.sort_by_key(|a| std::cmp::Reverse(a.0));
    paths.into_iter().take(max).map(|(_, p)| p).collect()
}

// Bound both the retained transcript and the working line buffer. Oversized
// lines are skipped as a whole so a detached tail cannot bypass redaction.
fn selected(
    reader: Box<dyn Read>,
    mut filter: impl FnMut(&str) -> Option<String>,
    max: usize,
) -> io::Result<String> {
    let mut lines = VecDeque::new();
    let mut used = 0;
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = (&mut reader)
            .take(max as u64 + 1)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if n > max {
            if !buf.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        if let Some(line) = filter(text.trim_end_matches(['\r', '\n'])) {
            used += line.len() + 1;
            lines.push_back(line);
            while used > max {
                if let Some(s) = lines.pop_front() {
                    used -= s.len() + 1;
                } else {
                    break;
                }
            }
        }
    }
    Ok(lines.into_iter().collect::<Vec<_>>().join("\n"))
}
fn e4steam(logs: &Path) -> io::Result<String> {
    let header =
        Regex::new(r"(?i)^\[[^]]+\] \[([^]]+)/[a-z]+\] \[([^]]*)\]").map_err(io::Error::other)?;
    let mut files = children(logs)
        .into_iter()
        .filter_map(|p| {
            let n = p
                .file_name()?
                .to_str()?
                .strip_prefix("debug-")?
                .strip_suffix(".log.gz")?
                .parse::<u32>()
                .ok()?;
            Some((n, p))
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.push((0, logs.join("debug.log")));
    let previous = read_log(&logs.join("e4steam-previous.log"), SUPPORT / 2).unwrap_or_default();
    let mut current = String::new();
    for (_, path) in files {
        let Ok(reader) = log_reader(&path) else {
            continue;
        };
        let mut active = false;
        if let Ok(lines) = selected(
            reader,
            |s| {
                if s.starts_with('[') {
                    active = header.captures(s).is_some_and(|c| {
                        c[1].to_lowercase().starts_with("e4steam")
                            || c[2].to_lowercase().starts_with("e4steam")
                    });
                }
                active.then(|| s.to_owned())
            },
            SUPPORT / 2,
        ) {
            current.push_str(&lines);
            current.push('\n');
        }
        if current.len() > SUPPORT / 2 {
            let n = current.len() - SUPPORT / 2;
            let drop = current.as_bytes()[n..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(current.len(), |p| n + p + 1);
            current.drain(..drop);
        }
    }
    Ok(format!("{previous}\n{current}"))
}

/// Merge e4steam records from already exclusively leased log handles. This
/// function never deletes the originals. The caller retains them on any error.
pub fn keep_debug(
    logs: &Path,
    files: &mut [(File, bool)],
    mut checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let record =
        lm_io::safe_join(logs, Path::new("e4steam-previous.log")).map_err(io::Error::other)?;
    let stamp: chrono::DateTime<Local> = files.last().unwrap().0.metadata()?.modified()?.into();
    let header =
        Regex::new(r"^\[[^\]]+\] \[([^\]]+)/[A-Z]+\] \[([^\]]*)\]").map_err(io::Error::other)?;
    let mut queue = VecDeque::new();
    let mut size = 0;
    let mut keep = |line: String| {
        if line.len() > SUPPORT * 4 {
            queue.clear();
            size = 0;
            return;
        }
        let n = line.encode_utf16().count() + 1;
        queue.push_back((line, n));
        size += n;
        while size > SUPPORT {
            size -= queue.pop_front().unwrap().1;
        }
    };
    if record.try_exists()? {
        for line in BufReader::new(File::open(&record)?).lines() {
            checkpoint()?;
            keep(line?);
        }
    }
    keep(format!(
        "[launcher] --- session last written {} ---",
        stamp.format("%Y-%m-%d %H:%M:%S")
    ));
    let mut observed = false;
    for (file, gzip) in files {
        let reader: Box<dyn Read + '_> = if *gzip {
            Box::new(MultiGzDecoder::new(file))
        } else {
            Box::new(file)
        };
        let mut following = false;
        let mut reader = BufReader::new(reader);
        let mut bytes = Vec::new();
        loop {
            checkpoint()?;
            bytes.clear();
            let n = (&mut reader)
                .take((SUPPORT * 4 + 1) as u64)
                .read_until(b'\n', &mut bytes)?;
            if n == 0 {
                break;
            }
            if n > SUPPORT * 4 {
                if !bytes.ends_with(b"\n") {
                    reader.skip_until(b'\n')?;
                }
                following = false;
                continue;
            }
            let raw = String::from_utf8_lossy(&bytes);
            let line = raw.trim_end_matches(['\r', '\n']);
            if line.starts_with('[') || line.is_empty() {
                following = header.captures(line).is_some_and(|c| {
                    c[1].to_lowercase().starts_with("e4steam")
                        || c[2].to_lowercase().starts_with("e4steam")
                });
            }
            if following {
                observed = true;
                keep(line.to_owned());
            }
        }
    }
    if observed {
        let text = queue
            .into_iter()
            .map(|(line, _)| line)
            .collect::<Vec<_>>()
            .join("\r\n");
        checkpoint()?;
        lm_io::write_atomic(&record, text.as_bytes()).map_err(io::Error::other)?;
    }
    Ok(())
}

fn own_sockets(text: &str, pid: u32) -> String {
    let pid = pid.to_string();
    text.lines()
        .filter(|line| line.split_ascii_whitespace().last() == Some(pid.as_str()))
        .take(4096)
        .collect::<Vec<_>>()
        .join("\r\n")
}
fn sockets() -> Option<String> {
    use std::{
        os::windows::{ffi::OsStringExt, process::CommandExt},
        process::{Command, Stdio},
        time::Instant,
    };
    use windows_sys::Win32::System::{
        SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
    };
    let mut wide = [0u16; 32768];
    // SAFETY: the buffer has exactly the length passed to the system call.
    let n = unsafe { GetSystemDirectoryW(wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if n == 0 || n >= wide.len() {
        return None;
    }
    let dir = PathBuf::from(std::ffi::OsString::from_wide(&wide[..n]));
    let mut child = Command::new(dir.join("netstat.exe"))
        .arg("-ano")
        .current_dir(&dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let output = child.stdout.take()?;
    let worker = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        output.take(SUPPORT as u64).read_to_end(&mut bytes).ok()?;
        Some(own_sockets(
            &String::from_utf8_lossy(&bytes),
            std::process::id(),
        ))
    });
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    worker.ok()?.join().ok()?
}

fn version(root: &Path, pack: &str, expected: &str) -> Option<(String, String)> {
    if expected.len() != 64
        || !expected.bytes().all(|b| b.is_ascii_hexdigit())
        || pack.is_empty()
        || pack.contains(['/', '\\', ':'])
    {
        return None;
    }
    let v =
        Regex::new(r#"(?m)^\s*JAVA_VERSION\s*=\s*["']?([A-Za-z0-9._+\-]{1,128})["']?\s*$"#).ok()?;
    for base in ["Launcher/PackRuntimes", "Launcher/Runtimes"] {
        let runtime = lm_io::safe_join(root, &Path::new(base).join(pack)).ok()?;
        let receipt = lm_io::safe_join(&runtime, Path::new(".portable-runtime.json")).ok()?;
        if !receipt.try_exists().ok()? {
            continue;
        }
        let f = File::open(receipt).ok()?;
        if f.metadata().ok()?.len() > 4 * 1024 * 1024 {
            return None;
        }
        let doc: Value = serde_json::from_reader(f.take(4 * 1024 * 1024)).ok()?;
        if doc["schemaVersion"] != 6
            || !expected.eq_ignore_ascii_case(doc["descriptorHash"].as_str()?)
        {
            return None;
        }
        let profile = doc["profileId"]
            .as_str()
            .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control))
            .unwrap_or("");
        let mut java = doc["javaVersion"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if java.is_empty()
            && let Some(exe) = doc["javaPathRelativePath"]
                .as_str()
                .filter(|s| !s.is_empty())
        {
            let exe = lm_io::safe_join(&runtime, Path::new(exe)).ok()?;
            let home = exe.parent()?.parent()?;
            if !home.starts_with(&runtime) || !ordinary_file(&exe) {
                return None;
            }
            let release = lm_io::safe_join(home, Path::new("release")).ok()?;
            if release.metadata().ok()?.len() > 65536 {
                return None;
            }
            let text = fs::read_to_string(release).ok()?;
            if let Some(c) = v.captures(&text) {
                java = c[1].to_owned();
            }
        }
        return Some((profile.into(), java));
    }
    None
}
pub fn capture_env(root: &Path, pack: &str, env: &mut Value) {
    env["socketTable"] = json!(sockets().unwrap_or_default());
    if !env["runtimeState"].is_object() {
        env["runtimeState"] = json!({"game.state":env["runtimeState"]});
    }
    if let Some(v) = env["minecraftVersion"].as_str().filter(|s| !s.is_empty()) {
        env["runtimeState"]["game.version"] = json!(v);
    }
    let (profile, java) = version(
        root,
        pack,
        env["descriptorHash"].as_str().unwrap_or_default(),
    )
    .unwrap_or_default();
    if !profile.is_empty() {
        env["runtimeState"]["game.profile"] = json!(profile);
    }
    if !env["javaVersion"].is_string() {
        env["javaVersion"] = json!(java);
    }
}

fn steam(reader: Box<dyn Read>, id: SteamId) -> io::Result<String> {
    let account = Regex::new(r"\[U:1:(\d+)\]").map_err(io::Error::other)?;
    let jwt = Regex::new(r"Using JWT \d+").map_err(io::Error::other)?;
    let own = (id.get() - BASE).to_string();
    let from = Local::now().naive_local() - chrono::Duration::days(1);
    let mut keep = false;
    selected(
        reader,
        |line| {
            if let Some(stamp) = line
                .get(0..21)
                .and_then(|s| NaiveDateTime::parse_from_str(s, "[%Y-%m-%d %H:%M:%S]").ok())
            {
                keep = stamp >= from;
            }
            keep.then(|| {
                let text = account.replace_all(line, |c: &Captures<'_>| {
                    if &c[1] == "0" || c[1] == own {
                        c[0].to_owned()
                    } else {
                        "[U:1:<другой аккаунт>]".into()
                    }
                });
                jwt.replace_all(&text, "Using JWT <id>").into_owned()
            })
        },
        SUPPORT,
    )
}

// A private transport invitation contains an endpoint and key material. Never
// attach arbitrary text from network.log, even if it looks like a log message.
fn network_sample(line: &str) -> Option<String> {
    if line.len() > 512 {
        return None;
    }
    let sample: Value = serde_json::from_str(line).ok()?;
    let mode = sample.get("mode")?.as_str()?;
    if !matches!(mode, "direct" | "steam") {
        return None;
    }
    let mut result = format!("[network] mode={mode}");
    let mut accepted = 1;
    for (field, limit, required) in [
        ("tx", 1_i64 << 40, true),
        ("rx", 1 << 40, true),
        ("ping", 86_400_000, true),
        ("pending", 1 << 40, true),
        ("tps100", 1_000_000, true),
        ("msptUs", 86_400_000_000, true),
        ("maxPing", 86_400_000, false),
        ("avgPing", 86_400_000, false),
        ("jitter", 86_400_000, false),
        ("reconnects", u32::MAX as i64, false),
        ("retransBytes", 1 << 50, false),
        ("queueUs", 86_400_000_000, false),
    ] {
        if !required && sample.get(field).is_none() {
            continue;
        }
        let n = sample.get(field)?.as_i64()?;
        if !(-1..=limit).contains(&n) {
            return None;
        }
        result.push_str(&format!(" {field}={n}"));
        accepted += 1;
    }
    (sample.as_object()?.len() == accepted).then_some(result)
}

fn network_tail(personal: &Path) -> io::Result<String> {
    const LIMIT: u64 = 64 * 1024;
    let path =
        lm_io::safe_join(personal, Path::new("Logs/network.log")).map_err(io::Error::other)?;
    if !ordinary_file(&path) {
        return Ok(String::new());
    }
    let mut file = File::open(path)?;
    let offset = file.metadata()?.len().saturating_sub(LIMIT);
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    file.take(LIMIT).read_to_end(&mut buf)?;
    // Ignore a partial row at either end while the writer is active.
    let mut rows = buf.split_inclusive(|&b| b == b'\n');
    if offset > 0 {
        rows.next();
    }
    let mut samples = rows
        .rev()
        .filter_map(|row| network_sample(std::str::from_utf8(row.strip_suffix(b"\n")?).ok()?))
        .take(120)
        .collect::<Vec<_>>();
    samples.reverse();
    Ok(samples.join("\n"))
}

pub fn collect(
    personal: &Path,
    game: Option<&Path>,
    id: SteamId,
    mut add: impl FnMut(&str, &str) -> io::Result<()>,
) -> io::Result<()> {
    let mut files = Vec::new();
    if ordinary_dir(&personal.join("Logs")).is_ok() {
        // Reuse the existing archive name for older report receivers.
        let mut logs = read_log(&personal.join("Logs/logs.log"), LIVE).unwrap_or_default();
        if let Ok(network) = network_tail(personal)
            && !network.is_empty()
        {
            if !logs.is_empty() {
                logs.push('\n');
            }
            logs.push_str(&network);
        }
        if !logs.is_empty() {
            add("launcher/logs.log", &logs)?;
        }
    }
    if let Some(game) = game
        && ordinary_dir(game).is_ok()
    {
        let logs = game.join("logs");
        if ordinary_dir(&logs).is_ok() {
            for (file, max) in [
                ("latest.log", LIVE),
                ("debug.log", SUPPORT),
                ("launcher-console.log", SUPPORT),
            ] {
                files.push((format!("game/{file}"), logs.join(file), max));
            }
            if let Ok(text) = e4steam(&logs)
                && !text.trim().is_empty()
            {
                add("game/e4steam.log", &text)?;
            }
            for p in latest(&logs, |s| s.ends_with(".log.gz"), 2) {
                if let Some(name) = p.file_stem().and_then(|s| s.to_str()) {
                    files.push((format!("game/{name}"), p, SUPPORT));
                }
            }
        }
        let crashes = game.join("crash-reports");
        for (kind, paths) in [
            (
                "crash-reports",
                latest(&crashes, |s| s.ends_with(".txt"), 3),
            ),
            (
                "jvm",
                latest(
                    game,
                    |s| {
                        (s.starts_with("hs_err_pid") || s.starts_with("replay_pid"))
                            && s.ends_with(".log")
                    },
                    2,
                ),
            ),
        ] {
            for p in paths {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    files.push((format!("{kind}/{name}"), p, SUPPORT));
                }
            }
        }
    }
    for (name, path, max) in files {
        if let Ok(text) = read_log(&path, max) {
            add(&name, &text)?;
        }
    }
    if !cfg!(test)
        && let Some(logs) = steam_logs()
        && ordinary_dir(&logs).is_ok()
        && let Ok(reader) = log_reader(&logs.join("connection_log.txt"))
        && let Ok(text) = steam(reader, id)
    {
        add("steam/connection_log.txt", &text)?;
    }
    Ok(())
}

pub fn worlds(root: &Path) -> Vec<Value> {
    let mut result = Vec::new();
    let mut list = children(&root.join("Worlds"));
    for dir in list.clone() {
        if ordinary_dir(&dir).is_ok() && !ordinary_file(&dir.join("level.dat")) {
            list.extend(children(&dir));
        }
    }
    for world in list {
        if ordinary_dir(&world).is_err() || !ordinary_file(&world.join("level.dat")) {
            continue;
        }
        let path = world.join(".minecraft-portable-world.json");
        let data: Value = if ordinary_file(&path) {
            File::open(path)
                .ok()
                .and_then(|f| serde_json::from_reader(f.take(1024 * 1024)).ok())
                .unwrap_or_default()
        } else {
            Value::Null
        };
        let get = |k: &str| {
            data[k]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("не записана")
        };
        result.push(json!({"name":world.file_name().and_then(|s|s.to_str()),"buildName":get("buildName"),"buildRelativePath":get("buildRelativePath"),"ownerName":get("ownerIdentityName"),"holderName":get("currentHolderIdentityName")}));
    }
    result.sort_by_cached_key(|w| w["name"].as_str().unwrap_or("").to_lowercase());
    result
}

pub fn mods(root: &Path, pack: &str, game: Option<&Path>) -> Vec<Value> {
    let mut files = BTreeMap::new();
    let mut dirs = Vec::new();
    if !pack.is_empty()
        && !pack.contains(['/', '\\', ':'])
        && !matches!(pack, "." | "..")
        && ordinary_dir(&root.join("Packs")).is_ok()
        && ordinary_dir(&root.join("Packs").join(pack)).is_ok()
    {
        dirs.push(root.join("Packs").join(pack).join("mods"));
    }
    if let Some(g) = game
        && ordinary_dir(g).is_ok()
    {
        dirs.push(g.join("mods"));
    }
    for dir in dirs {
        for p in children(&dir) {
            if ordinary_file(&p)
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && name.to_lowercase().ends_with(".jar")
            {
                files.insert(name.to_lowercase(), p);
            }
        }
    }
    let toml = Regex::new(r#"(?im)^\s*version\s*=\s*["']([^"'\r\n]+)["']"#).ok();
    files.into_values().map(|path|{
        let version=(||{
            let mut zip=zip::ZipArchive::new(File::open(&path).ok()?).ok()?;
            for (file,field) in [("fabric.mod.json","/version"),("quilt.mod.json","/quilt_loader/version")] {
                if let Ok(entry)=zip.by_name(file) && entry.size()<=1024*1024 &&
                    let Ok(v)=serde_json::from_reader::<_,Value>(entry.take(1024*1024)) &&
                    let Some(version)=v.pointer(field).and_then(Value::as_str) && !version.is_empty(){
                    return Some(version.to_owned());
                }
            }
            for file in ["META-INF/neoforge.mods.toml","META-INF/mods.toml"]{
                let mut text=String::new();
                if let Ok(entry)=zip.by_name(file) && entry.size()<=1024*1024 &&
                    entry.take(1024*1024).read_to_string(&mut text).is_ok() &&
                    let Some(version)=toml.as_ref().and_then(|re|re.captures(&text)) && !version[1].starts_with("${"){
                    return Some(version[1].trim().to_owned());
                }
            }
            let mut manifest=String::new();
            zip.by_name("META-INF/MANIFEST.MF").ok()?.take(256*1024).read_to_string(&mut manifest).ok()?;
            manifest.lines().find_map(|s|{
                let (k,v)=s.split_once(':')?;
                ["Implementation-Version","Specification-Version","Mod-Version"].iter().any(|key|k.eq_ignore_ascii_case(key)).then(||v.trim().to_owned())
            })
        })().unwrap_or_default();
        json!({"fileName":path.file_name().and_then(|s|s.to_str()),"size":path.metadata().map_or(0,|m|m.len()),"version":version})
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str =
        r#"{"mode":"direct","tx":100,"rx":200,"ping":-1,"pending":3,"tps100":1950,"msptUs":12000}"#;

    #[test]
    fn network_samples_only_allow_known_counters() {
        assert_eq!(
            network_sample(SAMPLE).as_deref(),
            Some("[network] mode=direct tx=100 rx=200 ping=-1 pending=3 tps100=1950 msptUs=12000")
        );
        assert!(network_sample(&SAMPLE.replace("direct", "steam")).is_some());
        let extended = SAMPLE.replace(
            "200,",
            r#"200,"maxPing":84,"avgPing":71,"jitter":4,"reconnects":1,"retransBytes":4194304,"queueUs":-1,"#,
        );
        assert!(network_sample(&extended).unwrap().ends_with(
            "maxPing=84 avgPing=71 jitter=4 reconnects=1 retransBytes=4194304 queueUs=-1"
        ));
        for invalid in [
            extended.replace("4194304", "\"my-vpn\""),
            extended.replace("4194304", "null"),
            SAMPLE.replace("direct", "127.0.0.1"),
            SAMPLE.replace("200,", "76561198000000001,"),
            SAMPLE.replace("200,", "-2,"),
            SAMPLE.replace("200,", "1.5,"),
            SAMPLE.replace("200,", "\"v1,127.0.0.1:1,cert,secret\","),
            SAMPLE.replace("200,", "200,\"token\":\"private\","),
            SAMPLE.replace("200,", "200,\"other\":-1,"),
            SAMPLE.replace("\"tx\":100,", ""),
        ] {
            assert!(network_sample(&invalid).is_none());
        }
    }

    #[test]
    fn network_report_keeps_recent_complete_samples_even_without_game() -> io::Result<()> {
        let mut root = crate::tests::Fixture::new();
        root.1 = ["Logs/network.log", "Logs/logs.log", "Logs"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let logs = root.0.join("Logs");
        fs::create_dir(&logs)?;
        let record = format!(
            "{}\n{}\n{}\nv1,127.0.0.1:1,cert,secret\n{}\r\n{SAMPLE}",
            "x".repeat(70_000),
            SAMPLE.replace("direct", "steam"),
            format!("{SAMPLE}\n").repeat(120),
            SAMPLE.replace("100,", "101,")
        );
        fs::write(logs.join("network.log"), record)?;
        for with_launcher in [false, true] {
            if with_launcher {
                fs::write(logs.join("logs.log"), "existing launcher line")?;
            }
            let mut captured = Vec::new();
            collect(
                &root.0,
                None,
                SteamId::new(BASE + 1).unwrap(),
                |name, text| {
                    captured.push((name.to_owned(), text.to_owned()));
                    Ok(())
                },
            )?;
            assert_eq!(captured.len(), 1);
            let (name, text) = &captured[0];
            assert_eq!(name, "launcher/logs.log");
            assert_eq!(text.starts_with("existing launcher line\n"), with_launcher);
            assert_eq!(text.matches("[network]").count(), 120);
            assert!(text.lines().last().unwrap().contains("tx=101 "));
            assert!(!text.contains("secret") && !text.contains("steam"));
        }
        Ok(())
    }

    #[test]
    fn only_exact_launcher_pid_is_included() {
        assert_eq!(
            own_sockets("TCP local 112\r\nUDP local 12 \r\nTCP other 120", 12),
            "UDP local 12 "
        );
    }
    #[test]
    fn logs_remove_credentials_and_player_content() {
        let s = Sanitizer::new(Path::new(r"C:\Example")).unwrap();
        for raw in [
            "--accessToken TOPSECRET",
            r#"{"token":"TOPSECRET"}"#,
            "Authorization: Bearer TOPSECRET",
            "https://user:TOPSECRET@example.org",
            "env API_KEY=TOPSECRET",
            "password=\"TOPSECRET VALUE\"",
        ] {
            let cleaned = s.line(raw).unwrap();
            assert!(!cleaned.contains("TOPSECRET"), "{cleaned}");
        }
        assert!(s.line("[CHAT] hello!").is_none());
        assert!(s.line("Player issued server command: /test").is_none());
        assert_eq!(s.line("10.0.0.1").unwrap(), "10.0.0.1");
    }
    #[test]
    fn steam_transcript_masks_other_accounts() {
        let stamp = Local::now().format("[%Y-%m-%d %H:%M:%S]");
        let lines = format!(
            "[2000-01-01 00:00:00] old\n{stamp} [U:1:1] [U:1:321] Using JWT 999\ncontinued"
        );
        let result = steam(
            Box::new(io::Cursor::new(lines)),
            SteamId::new(BASE + 1).unwrap(),
        )
        .unwrap();
        assert!(result.contains("[U:1:1]") && result.contains("continued"));
        assert!(!result.contains("321") && !result.contains("999") && !result.contains("old"));
    }
}
