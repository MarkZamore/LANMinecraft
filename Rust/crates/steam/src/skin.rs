//! The game can only reach this endpoint over IPv4 loopback. A registry
//! announces a legacy URL only once its exact PNG is ready to be served.
use crate::{
    Peer, PeerNetwork, SteamId,
    identity::replace_registry,
    minecraft_uuid,
    protocol::{self, PROTOCOL_VERSION, SKIN, invalid},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{self, Cursor, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const MAX: usize = 8 * 1024 * 1024;
const PORT: u16 = 35658;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinInfo {
    pub sha256: String,
    pub model: String,
}
#[derive(Clone)]
struct Asset {
    info: SkinInfo,
    bytes: Arc<[u8]>,
}

fn slim(bytes: &[u8]) -> bool {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    if reader.info().width != 64 || reader.info().height != 64 {
        return false;
    }
    let mut pixels = [0; 64 * 64 * 4];
    let Ok(info) = reader.next_frame(&mut pixels) else {
        return false;
    };
    let size = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return false,
    };
    if info.width != 64 || info.height != 64 {
        return false;
    }
    // An editor can specify arm geometry without destroying transparent pixels.
    let mut models = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .filter(|entry| entry.keyword == "lanminecraft.model");
    if let (Some(entry), None) = (models.next(), models.next()) {
        match entry.text.as_str() {
            "slim" => return true,
            "classic" => return false,
            _ => {}
        }
    }
    let visible =
        |x: usize, y: usize| (y..y + 12).any(|row| pixels[(row * 64 + x + 1) * size - 1] != 0);
    !visible(54, 20)
        && !visible(55, 20)
        && !visible(46, 52)
        && !visible(47, 52)
        && (visible(53, 20) || visible(45, 52))
}
fn parse(bytes: Vec<u8>) -> io::Result<Asset> {
    if bytes.len() > MAX
        || bytes.len() < 24
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || &bytes[12..16] != b"IHDR"
        || bytes[16..20] != 64u32.to_be_bytes()
        || (bytes[20..24] != 32u32.to_be_bytes() && bytes[20..24] != 64u32.to_be_bytes())
    {
        return Err(invalid("Нужен PNG 64×64 или 64×32, до 8 МБ."));
    }
    let model = if slim(&bytes) { "slim" } else { "classic" }.into();
    let sha256 = format!("{:X}", Sha256::digest(&bytes));
    Ok(Asset {
        info: SkinInfo { sha256, model },
        bytes: bytes.into(),
    })
}
fn read_skin(path: &Path) -> io::Result<Asset> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX + 1) as u64)
        .read_to_end(&mut bytes)?;
    parse(bytes)
}
pub fn inspect_skin(path: &Path) -> io::Result<SkinInfo> {
    Ok(read_skin(path)?.info)
}
fn id(text: &str) -> Option<String> {
    uuid::Uuid::parse_str(text)
        .ok()
        .filter(|v| !v.is_nil())
        .map(|u| u.to_string())
}
fn digest_ok(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default)]
struct Assets {
    registry_pending: bool,
    local: Option<String>,
    ready: BTreeMap<String, Asset>,
    pending: BTreeMap<String, SkinInfo>,
    fetching: HashSet<(String, String)>,
}
impl Assets {
    fn ready_for(&self, key: &str, hash: &str) -> Option<Asset> {
        self.ready
            .get(key)
            .filter(|a| a.info.sha256.eq_ignore_ascii_case(hash))
            .cloned()
    }
    fn files(&self, port: u16) -> (String, String) {
        let ready = self
            .ready
            .iter()
            .map(|(k, a)| (k, &a.info))
            .collect::<BTreeMap<_, _>>();
        let mut current = self.pending.iter().collect::<BTreeMap<_, _>>();
        current.extend(ready.iter().map(|(&k, &v)| (k, v)));
        let lines = |map: BTreeMap<&String, &SkinInfo>| {
            map.into_iter()
                .map(|(key, v)| {
                    format!(
                        "{key}|{}|{}|http://127.0.0.1:{port}/skin/{key}/{}",
                        v.sha256, v.model, v.sha256
                    )
                })
                .collect::<Vec<_>>()
                .join("\r\n")
        };
        (lines(current), lines(ready))
    }
}
struct Shared {
    state: Mutex<Assets>,
    changed: Condvar,
    done: AtomicBool,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, Assets> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct SkinService {
    shared: Arc<Shared>,
    addr: SocketAddr,
    thread: Option<JoinHandle<()>>,
    personal: PathBuf,
}
impl SkinService {
    pub(crate) fn without_listener(personal: &Path) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::default(),
                changed: Condvar::new(),
                done: AtomicBool::new(false),
            }),
            addr: (Ipv4Addr::LOCALHOST, 0).into(),
            thread: None,
            personal: personal.into(),
        }
    }
    pub fn start(personal: &Path) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))
            .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            done: AtomicBool::new(false),
        });
        let state = shared.clone();
        let thread = thread::Builder::new()
            .name("skin-loopback".into())
            .spawn(move || {
                for socket in listener.incoming() {
                    if state.done.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut socket) = socket else { break };
                    let _ = serve_http(&mut socket, &state);
                }
            })?;
        Ok(Self {
            shared,
            addr,
            thread: Some(thread),
            personal: personal.to_path_buf(),
        })
    }
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
    pub(crate) fn retry_registry(&self) -> io::Result<()> {
        let mut state = self.shared.lock();
        if state.registry_pending {
            self.write(&mut state)?;
        }
        Ok(())
    }
    fn write(&self, state: &mut Assets) -> io::Result<()> {
        // A Windows reader may temporarily deny replacement. Retry the latest
        // snapshot, even if the bytes are cached and no Steam key changes.
        state.registry_pending = true;
        let (modern, legacy) = if self.thread.is_some() {
            state.files(self.port())
        } else {
            Default::default()
        };
        replace_registry(&self.personal, "skin-profiles.properties", &modern)?;
        replace_registry(&self.personal, "legacy-skin-profiles.properties", &legacy)?;
        state.registry_pending = false;
        Ok(())
    }
    pub fn select(&self, account: SteamId, path: Option<&Path>) -> io::Result<Option<SkinInfo>> {
        let asset = path.map(read_skin).transpose()?;
        let result = asset.as_ref().map(|a| a.info.clone());
        let mut state = self.shared.lock();
        let key = minecraft_uuid(account);
        if state.local.as_ref().is_some_and(|current| current != &key) {
            // The previous account may have friends outside the new user's
            // list. Do not continue to serve those cached assets after a rebind.
            *state = Assets::default();
        }
        if let Some(old) = state.local.replace(key.clone()) {
            state.ready.remove(&old);
        }
        if let Some(asset) = asset {
            state.ready.insert(key, asset);
        }
        // The PNG is usable by peers even if the JVM has the registry open.
        // The online worker retries a failed handoff independently.
        let _ = self.write(&mut state);
        self.shared.changed.notify_all();
        Ok(result)
    }
    /// Run on a worker. A late reply must never replace a newer selection.
    pub fn observe(&self, network: &PeerNetwork, peer: &Peer) -> io::Result<()> {
        self.observe_with(peer, |key, info| fetch(network, peer.id, key, info))
    }

    fn observe_with(
        &self,
        peer: &Peer,
        download: impl FnOnce(&str, &SkinInfo) -> io::Result<Asset>,
    ) -> io::Result<()> {
        let key = minecraft_uuid(peer.id);
        let p = &peer.presence;
        if id(&p.minecraft_uuid).as_ref() != Some(&key) {
            return Ok(());
        }
        let info = SkinInfo {
            sha256: p.skin_sha256.to_uppercase(),
            model: if p.skin_model == "slim" {
                "slim"
            } else {
                "classic"
            }
            .into(),
        };
        let pending = (key.clone(), info.sha256.clone());
        {
            let mut state = self.shared.lock();
            if state.local.as_ref() == Some(&key) {
                return Ok(());
            }
            if !digest_ok(&info.sha256) {
                let changed =
                    state.pending.remove(&key).is_some() | state.ready.remove(&key).is_some();
                if changed {
                    self.write(&mut state)?;
                }
                return Ok(());
            }
            if state.ready_for(&key, &info.sha256).is_some() {
                return Ok(());
            }
            if state.fetching.contains(&pending) {
                return Ok(());
            }
            state.ready.remove(&key);
            state.pending.insert(key.clone(), info.clone());
            // Do not hold back a transfer when only the local file is busy.
            let _ = self.write(&mut state);
            state.fetching.insert(pending.clone());
        }
        let fetched = download(&key, &info);
        let mut state = self.shared.lock();
        state.fetching.remove(&pending);
        self.shared.changed.notify_all();
        if state.pending.get(&key) == Some(&info) && state.local.as_ref() != Some(&key) {
            state.ready.insert(key, fetched?);
            self.write(&mut state)?;
        }
        Ok(())
    }

    pub fn receive(&self, stream: &mut impl Write, first: &[u8]) -> io::Result<()> {
        let req: Request = serde_json::from_slice(first).map_err(invalid)?;
        let key = id(&req.player_uuid).ok_or_else(|| invalid("Неверный UUID"))?;
        if req.protocol != SKIN
            || !protocol::compatible(req.protocol_version)
            || !digest_ok(&req.sha256)
        {
            return Err(invalid("Неверный запрос скина"));
        }
        let file = self.shared.lock().ready_for(&key, &req.sha256);
        let mut response = Response {
            protocol: SKIN.into(),
            protocol_version: PROTOCOL_VERSION,
            ok: false,
            message: "skin unavailable".into(),
            player_uuid: String::new(),
            sha256: String::new(),
            model: "classic".into(),
            size_bytes: 0,
        };
        if let Some(asset) = file {
            response.ok = true;
            response.message.clear();
            response.player_uuid = key;
            response.sha256 = asset.info.sha256;
            response.model = asset.info.model;
            response.size_bytes = asset.bytes.len();
            protocol::write_json(stream, &response)?;
            stream.write_all(&asset.bytes)?;
            stream.flush()
        } else {
            protocol::write_json(stream, &response)
        }
    }
}
impl Drop for SkinService {
    fn drop(&mut self) {
        self.shared.done.store(true, Ordering::Release);
        self.shared.changed.notify_all();
        if let Some(handle) = self.thread.take() {
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
            let _ = handle.join();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    protocol: String,
    protocol_version: u32,
    player_uuid: String,
    sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    protocol: String,
    protocol_version: u32,
    ok: bool,
    message: String,
    player_uuid: String,
    sha256: String,
    model: String,
    size_bytes: usize,
}

fn fetch(network: &PeerNetwork, peer: SteamId, key: &str, info: &SkinInfo) -> io::Result<Asset> {
    let timeout = Duration::from_secs(15);
    let mut stream = network.connect_timeout(peer, timeout)?;
    stream.set_read_timeout(timeout);
    stream.set_write_timeout(timeout);
    protocol::write_json(
        &mut stream,
        &Request {
            protocol: SKIN.into(),
            protocol_version: PROTOCOL_VERSION,
            player_uuid: key.into(),
            sha256: info.sha256.clone(),
        },
    )?;
    let r: Response = protocol::read_json(&mut stream)?;
    if !r.ok
        || r.protocol != SKIN
        || !protocol::compatible(r.protocol_version)
        || !r.sha256.eq_ignore_ascii_case(&info.sha256)
        || !r.player_uuid.eq_ignore_ascii_case(key)
        || !(1..=MAX).contains(&r.size_bytes)
    {
        return Err(invalid("Скин недоступен"));
    }
    let mut bytes = vec![0; r.size_bytes];
    stream.read_exact(&mut bytes)?;
    let mut asset = parse(bytes)?;
    if asset.info.sha256 != info.sha256 {
        return Err(invalid("Неверная контрольная сумма скина"));
    }
    asset.info.model.clone_from(&info.model);
    Ok(asset)
}

fn serve_http(socket: &mut TcpStream, shared: &Shared) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut header = [0; 8192];
    let mut len = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while len < header.len() && std::time::Instant::now() < deadline {
        let n = socket.read(&mut header[len..])?;
        if n == 0 {
            return Ok(());
        }
        len += n;
        if header[..len].windows(4).any(|b| b == b"\r\n\r\n") {
            break;
        }
    }
    let line = std::str::from_utf8(&header[..len])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or_default();
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    let Some(&path) = parts
        .get(1)
        .filter(|_| parts.len() == 3 && parts[0] == "GET")
    else {
        return http_reply(socket, "400 Bad Request", b"Bad Request");
    };
    let parts: Vec<_> = path
        .split('?')
        .next()
        .unwrap_or("")
        .trim_matches('/')
        .split('/')
        .collect();
    if let ["skin", raw, hash] = parts.as_slice()
        && digest_ok(hash)
        && let Some(key) = id(raw)
    {
        let pair = (key.clone(), hash.to_uppercase());
        let (state, _) = shared
            .changed
            .wait_timeout_while(shared.lock(), Duration::from_secs(2), |s| {
                s.fetching.contains(&pair) && !shared.done.load(Ordering::Acquire)
            })
            .unwrap_or_else(|e| e.into_inner());
        let file = state.ready_for(&key, hash);
        drop(state);
        if let Some(asset) = file {
            return http_reply(socket, "200 OK", &asset.bytes);
        }
    }
    http_reply(socket, "404 Not Found", &[])
}
fn http_reply(s: &mut TcpStream, status: &str, data: &[u8]) -> io::Result<()> {
    let content = if status == "200 OK" {
        "image/png"
    } else {
        "text/plain"
    };
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {content}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    )?;
    s.write_all(data)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn png(width: u32, height: u32, slim: bool) -> Vec<u8> {
        let mut data = Vec::new();
        let mut enc = png::Encoder::new(&mut data, width, height);
        enc.set_color(png::ColorType::Rgba);
        let mut pixels = vec![0; (width * height * 4) as usize];
        if slim {
            pixels[(20 * 64 + 53) * 4 + 3] = 255;
        }
        enc.write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
        data
    }
    #[test]
    fn editor_model_overrides_only_unambiguous_64_square_skins() {
        for (model, alpha_slim, expected) in [
            ("slim", false, "slim"),
            ("classic", true, "classic"),
            ("unknown", true, "slim"),
        ] {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, 64, 64);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .add_text_chunk("lanminecraft.model".into(), model.into())
                .unwrap();
            let mut pixels = vec![0; 64 * 64 * 4];
            if alpha_slim {
                pixels[(20 * 64 + 53) * 4 + 3] = 255;
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
            assert_eq!(parse(bytes).unwrap().info.model, expected);
        }
    }
    #[test]
    fn restored_selection_keeps_original_png_model_and_bound_player() -> io::Result<()> {
        let mut root = crate::tests::Fixture::new();
        root.1.extend([
            "selected.png".into(),
            "skin-profiles.properties".into(),
            "legacy-skin-profiles.properties".into(),
        ]);
        let path = root.0.join("selected.png");
        let player = SteamId::new(76561198000000001).unwrap();
        let key = minecraft_uuid(player);
        for (slim, model) in [(true, "slim"), (false, "classic")] {
            let bytes = png(64, 64, slim);
            std::fs::write(&path, &bytes)?;
            let selected = SkinService::start(&root.0)?
                .select(player, Some(&path))?
                .unwrap();
            assert_eq!(selected.model, model);
            let restarted = SkinService::start(&root.0)?;
            assert_eq!(
                restarted.select(player, Some(&path))?.as_ref(),
                Some(&selected)
            );
            let restored = restarted
                .shared
                .lock()
                .ready_for(&key, &selected.sha256)
                .unwrap();
            assert_eq!(&*restored.bytes, bytes.as_slice());
            for file in [
                "skin-profiles.properties",
                "legacy-skin-profiles.properties",
            ] {
                let text = std::fs::read_to_string(root.0.join(file))?;
                assert!(text.contains(&format!("/skin/{key}/{}", selected.sha256)));
            }
        }
        Ok(())
    }

    #[test]
    fn locked_registry_recovers_both_formats_without_another_transfer() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut root = crate::tests::Fixture::new();
        let modern = root.0.join("skin-profiles.properties");
        let legacy = root.0.join("legacy-skin-profiles.properties");
        root.1.extend([
            "skin-profiles.properties".into(),
            "legacy-skin-profiles.properties".into(),
        ]);
        let service = SkinService::start(&root.0).unwrap();
        let guest = SteamId::new(76561198000000002).unwrap();
        root.1.push("guest.png".into());
        let path = root.0.join("guest.png");
        std::fs::write(&path, png(64, 64, false)).unwrap();
        service.select(guest, Some(&path)).unwrap();
        let id = SteamId::new(76561198000000001).unwrap();
        let key = minecraft_uuid(id);
        let a = parse(png(64, 64, true)).unwrap();
        let host = Peer {
            id,
            persona: "Host".into(),
            outside: false,
            presence: crate::Presence {
                minecraft_uuid: key.clone(),
                skin_sha256: a.info.sha256.clone(),
                skin_model: a.info.model.clone(),
                ..Default::default()
            },
        };
        let reader = File::options()
            .read(true)
            .share_mode(1)
            .open(&modern)
            .unwrap();
        assert!(service.observe_with(&host, |_, _| Ok(a.clone())).is_err());
        assert!(service.shared.lock().registry_pending);
        assert_eq!(std::fs::read_to_string(&modern).unwrap().lines().count(), 1);
        drop(reader);
        service
            .observe_with(&host, |_, _| panic!("second download"))
            .unwrap();
        service.retry_registry().unwrap();
        assert!(!service.shared.lock().registry_pending);
        for path in [modern, legacy] {
            let lines = std::fs::read_to_string(path).unwrap();
            assert_eq!(lines.lines().count(), 2);
            assert!(lines.contains(&minecraft_uuid(guest)));
            assert!(lines.contains(&format!("/skin/{key}/{}", a.info.sha256)));
        }
    }

    #[test]
    fn dimensions_and_transparent_guards() {
        assert_eq!(parse(png(64, 32, false)).unwrap().info.model, "classic");
        assert_eq!(parse(png(64, 64, true)).unwrap().info.model, "slim");
        assert_eq!(parse(png(64, 64, false)).unwrap().info.model, "classic");
        assert!(parse(png(128, 128, false)).is_err());
    }
    #[test]
    fn legacy_urls_exist_only_when_ready() {
        let mut state = Assets::default();
        state
            .pending
            .insert("id".into(), parse(png(64, 32, false)).unwrap().info);
        let (modern, legacy) = state.files(35658);
        assert!(modern.contains("127.0.0.1:35658/skin/id/"));
        assert!(legacy.is_empty());
    }
    #[test]
    fn loopback_serves_only_the_correct_version() {
        let service = SkinService::start(Path::new(".")).unwrap();
        let a = parse(png(64, 64, true)).unwrap();
        let key = minecraft_uuid(SteamId::new(76561198000000001).unwrap());
        let path = format!("/skin/{key}/{}", a.info.sha256);
        service.shared.lock().ready.insert(key, a.clone());
        let mut request = TcpStream::connect(service.addr).unwrap();
        write!(request, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        let mut data = Vec::new();
        request.read_to_end(&mut data).unwrap();
        assert!(data.ends_with(&a.bytes));
    }
}
