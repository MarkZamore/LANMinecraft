//! Per-player waypoint exchange. Native files remain scoped to their map,
//! instance and authenticated Steam player. No game code executes here.
use super::native::{self, Mods, Native};
use super::*;
use crate::transfer::TransferSession;
use lm_steam::{
    Peer, PeerNetwork, PeerStream, Presence,
    protocol::{self, PROTOCOL_VERSION, WAYPOINTS},
};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const STATE: &str = "Personal/waypoint-sync.json";
static STATE_GATE: Mutex<()> = Mutex::new(());
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    schema_version: u32,
    updated_at_utc: String,
    providers: BTreeMap<String, Local>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}
#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
#[serde(default, rename_all = "camelCase")]
struct Local {
    world_id: String,
    player_uuid: String,
    provider_id: String,
    revision: u64,
    sha256: String,
    last_native_sha256: String,
    pulled: bool,
    managed_relative_paths: Vec<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}
fn state(root: &Path) -> io::Result<State> {
    let file = checked_join(root, STATE)?;
    if !file.is_file() {
        return Ok(State::default());
    }
    let state: State = read_json(&file)?;
    if !(1..=SCHEMA_VERSION).contains(&state.schema_version) {
        return Err(bad());
    }
    Ok(state)
}
impl Local {
    fn key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.player_uuid, self.world_id, self.provider_id
        )
        .to_lowercase()
    }
    fn get(root: &Path, world: &str, player: &str, kind: &str) -> io::Result<Self> {
        let local = Self {
            world_id: id(world)?,
            player_uuid: id(player)?,
            provider_id: kind.into(),
            ..Default::default()
        };
        let mut prior = state(root)?;
        if let Some(found) = prior.providers.remove(&local.key()) {
            if found.key() != local.key() {
                return Err(bad());
            }
            return Ok(found);
        }
        Ok(local)
    }
    fn save(&self, root: &Path) -> io::Result<()> {
        let _guard = STATE_GATE.lock().map_err(|_| bad())?;
        let mut current = state(root)?;
        let key = self.key();
        if current.providers.get(&key) == Some(self) {
            return Ok(());
        }
        current.providers.insert(key, self.clone());
        current.schema_version = SCHEMA_VERSION;
        current.updated_at_utc = now();
        json(&checked_join(root, STATE)?, &current)
    }
    fn conflict(&self, root: &Path, snapshot: &Snapshot, reason: &str) -> io::Result<()> {
        let name = format!(
            "Personal/WaypointConflicts/{}/{}/{}/{}-{reason}.json",
            id(&self.world_id)?,
            id(&self.player_uuid)?,
            self.provider_id,
            Uuid::new_v4().simple()
        );
        json(&checked_join(root, &name)?, snapshot)
    }
    fn restore(
        &mut self,
        root: &Path,
        game: &Path,
        native: &Native,
        revision: &Revision,
    ) -> io::Result<()> {
        if !native.matches(&revision.snapshot)
            || !revision
                .sha256
                .eq_ignore_ascii_case(&revision.snapshot.digest())
            || revision.number == 0
        {
            return Err(bad());
        }
        revision.snapshot.validate()?;
        // Preserve edits made outside this launcher before replacing native files.
        let current = native.export()?;
        if !current.files.is_empty()
            && !current.digest().eq_ignore_ascii_case(&revision.sha256)
            && !current
                .digest()
                .eq_ignore_ascii_case(&self.last_native_sha256)
        {
            self.conflict(root, &current, "native-edited")?;
        }
        self.managed_relative_paths =
            native.import(game, &revision.snapshot, &self.managed_relative_paths)?;
        self.last_native_sha256 = revision.sha256.clone();
        self.revision = revision.number;
        self.sha256 = revision.sha256.clone();
        self.pulled = true;
        self.save(root)
    }
    fn saved(&mut self, root: &Path, number: u64, digest: String) -> io::Result<()> {
        self.revision = number;
        self.last_native_sha256 = digest.clone();
        self.sha256 = digest;
        self.save(root)
    }
}
fn game_dir(root: &Path, build: &str) -> io::Result<PathBuf> {
    checked_join(root, &format!("Personal/Instances/{build}"))
}
fn hosted(world: &Path, game: &Path, mods: &Mods) -> io::Result<Vec<Native>> {
    let mut result = Vec::new();
    for (kind, version) in mods {
        if let Some(n) = Native::host(game, world, kind, version)? {
            result.push(n)
        }
    }
    Ok(result)
}
pub(crate) fn prepare(
    root: &Path,
    game: &Path,
    worlds: &[PathBuf],
    c: &WorldContext,
) -> io::Result<()> {
    let mods = native::detect(root, &c.build_relative_path)?;
    if mods.is_empty() {
        return Ok(());
    }
    let player = c.minecraft_uuid();
    for world in worlds {
        if !path(world)?.is_file() {
            continue;
        }
        let world_id = read_metadata(world)?.ok_or_else(bad)?.world_id;
        for n in hosted(world, game, &mods)? {
            let kind = &n.snapshot.provider_id;
            if let Some(stored) = read_snapshot(world, &player, kind)? {
                let mut state = Local::get(root, &world_id, &player, kind)?;
                if let Err(e) = state.restore(root, game, &n, &stored) {
                    state.conflict(root, &stored.snapshot, "prepare")?;
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}
fn export(root: &Path, world: &Path, c: &WorldContext, n: &Native) -> io::Result<()> {
    let world_id = read_metadata(world)?.ok_or_else(bad)?.world_id;
    let player = c.minecraft_uuid();
    let kind = &n.snapshot.provider_id;
    let mut local = Local::get(root, &world_id, &player, kind)?;
    if !n.roots.iter().any(|p| p.is_dir()) {
        return Ok(());
    }
    let snapshot = n.export()?;
    if snapshot
        .digest()
        .eq_ignore_ascii_case(&local.last_native_sha256)
        && path(world)?.is_file()
    {
        return Ok(());
    }
    let (_, revision, digest) = save_snapshot(world, &player, &c.identity_name, &snapshot, None)?;
    local.saved(root, revision, digest)
}
pub(crate) fn flush(root: &Path, game: &Path, world: &Path, c: &WorldContext) -> io::Result<()> {
    let mods = native::detect(root, &c.build_relative_path)?;
    for n in hosted(world, game, &mods)? {
        export(root, world, c, &n)?
    }
    Ok(())
}
pub(crate) fn flush_before_transfer(s: &TransferSession, world: &Path) -> io::Result<()> {
    let Some(m) = read_metadata(world)? else {
        return Ok(());
    };
    if m.build_relative_path.is_empty() || m.world_id.is_empty() {
        return Ok(());
    }
    let mut c = s.context.clone();
    c.build_relative_path = (s.installation_path)(&m.build_relative_path);
    let game = game_dir(&s.minecraft, &c.build_relative_path)?;
    flush(&s.minecraft, &game, world, &c)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Request {
    protocol: String,
    protocol_version: u32,
    message_type: String,
    world_id: String,
    player_uuid: String,
    player_name: String,
    provider_id: String,
    world_context_id: String,
    base_revision: u64,
    base_sha256: String,
    snapshot: Option<Snapshot>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Reply {
    protocol: String,
    protocol_version: u32,
    ok: bool,
    message: String,
    revision: u64,
    sha256: String,
    snapshot: Option<Snapshot>,
}
impl Reply {
    fn new(ok: bool, message: &str) -> Self {
        Self {
            protocol: WAYPOINTS.into(),
            protocol_version: PROTOCOL_VERSION,
            ok,
            message: message.into(),
            ..Default::default()
        }
    }
}
struct Host {
    path: PathBuf,
    world_id: String,
    providers: Vec<Native>,
}
impl Host {
    fn current(s: &TransferSession, mods: &Mods) -> io::Result<Option<Self>> {
        let Some(world) = (s.hosted_world)() else {
            return Ok(None);
        };
        let build = &s.context.build_relative_path;
        let dir = for_build(&s.minecraft, build)?;
        if world.parent() != Some(dir.as_path()) {
            return Err(bad());
        }
        guard(&dir, &world)?;
        if !saves::world(&world)? {
            return Err(bad());
        }
        let existing = read_metadata(&world)?;
        let mut m = existing.clone().unwrap_or_default();
        if !saves::belongs(&m.build_relative_path, build) {
            return Err(bad());
        }
        if existing.is_none() || id(&m.world_id).is_err() {
            m.bind(&s.context, false);
            json(&world.join(METADATA), &m)?;
        }
        let game = game_dir(&s.minecraft, build)?;
        let providers = hosted(&world, &game, mods)?;
        Ok(Some(Self {
            path: world,
            world_id: id(&m.world_id)?,
            providers,
        }))
    }
    fn announcement(&self) -> (String, String) {
        let mut result = String::new();
        for n in &self.providers {
            let p = &n.snapshot;
            if p.mod_version.contains([':', ';']) {
                continue;
            }
            if result.is_empty() {
                result = PROTOCOL_VERSION.to_string()
            }
            result.push_str(&format!(
                ";{}:{}:{}",
                p.provider_id, p.mod_version, p.world_context_id
            ));
        }
        (self.world_id.clone(), result)
    }
}
fn current(s: &TransferSession) -> io::Result<Option<Host>> {
    let mods = native::detect(&s.minecraft, &s.context.build_relative_path)?;
    Host::current(s, &mods)
}
pub fn advertisement(s: &TransferSession) -> io::Result<(String, String)> {
    Ok(current(s)?
        .as_ref()
        .map(Host::announcement)
        .unwrap_or_default())
}
pub fn flush_hosted(s: &TransferSession) -> io::Result<()> {
    if let Some(host) = current(s)? {
        for n in &host.providers {
            export(&s.minecraft, &host.path, &s.context, n)?
        }
    }
    Ok(())
}
fn handle(peer: SteamId, request: Request, s: &TransferSession) -> io::Result<Reply> {
    let player = lm_steam::minecraft_uuid(peer);
    if request.protocol != WAYPOINTS
        || !protocol::compatible(request.protocol_version)
        || id(&request.player_uuid)? != player
    {
        return Err(bad());
    }
    let host = current(s)?.ok_or_else(bad)?;
    if host.world_id != id(&request.world_id)? {
        return Err(bad());
    }
    let kind = request.provider_id;
    let n = host
        .providers
        .iter()
        .find(|p| {
            p.snapshot.provider_id == kind
                && p.snapshot.world_context_id == request.world_context_id
        })
        .ok_or_else(bad)?;
    match request.message_type.as_str() {
        "Pull" => {
            let Some(item) = read_snapshot(&host.path, &player, &kind)? else {
                return Ok(Reply::new(true, "empty"));
            };
            if !n.matches(&item.snapshot) {
                return Err(bad());
            }
            Ok(Reply {
                revision: item.number,
                sha256: item.sha256,
                snapshot: Some(item.snapshot),
                ..Reply::new(true, "ready")
            })
        }
        "Push" => {
            let snapshot = request.snapshot.ok_or_else(bad)?;
            if !n.matches(&snapshot) {
                return Err(bad());
            }
            let (saved, revision, sha256) = save_snapshot(
                &host.path,
                &player,
                &request.player_name,
                &snapshot,
                Some((request.base_revision, &request.base_sha256)),
            )?;
            if !saved {
                let local = Local::get(&s.minecraft, &host.world_id, &player, &kind)?;
                local.conflict(&s.minecraft, &snapshot, "stale-push")?;
            }
            let message = if !saved {
                "Waypoint snapshot is based on an older revision."
            } else if revision == request.base_revision {
                "unchanged"
            } else {
                "saved"
            };
            Ok(Reply {
                revision,
                sha256,
                ..Reply::new(saved, message)
            })
        }
        _ => Err(bad()),
    }
}
pub fn receive(
    stream: &mut PeerStream,
    peer: SteamId,
    _persona: &str,
    first: &[u8],
    s: &TransferSession,
) -> io::Result<()> {
    let result = serde_json::from_slice(first)
        .map_err(io::Error::from)
        .and_then(|request| handle(peer, request, s));
    match result {
        Ok(reply) => protocol::write_json(stream, &reply),
        Err(e) => {
            protocol::write_json(
                stream,
                &Reply::new(false, "Невозможно синхронизировать точки карты"),
            )?;
            Err(e)
        }
    }
}

fn connect(network: &PeerNetwork, peer: SteamId, request: Request) -> io::Result<Reply> {
    let timeout = Duration::from_secs(15);
    let mut stream = network.connect_timeout(peer, timeout)?;
    stream.set_read_timeout(timeout);
    stream.set_write_timeout(timeout);
    protocol::write_json(&mut stream, &request)?;
    let reply: Reply = protocol::read_json(&mut stream)?;
    if reply.protocol != WAYPOINTS || !protocol::compatible(reply.protocol_version) {
        return Err(bad());
    }
    Ok(reply)
}
fn synchronize(
    s: &TransferSession,
    world_id: &str,
    n: &Native,
    force_pull: bool,
    mut call: impl FnMut(Request) -> io::Result<Reply>,
) -> io::Result<()> {
    let root = &s.minecraft;
    let c = &s.context;
    let player = c.minecraft_uuid();
    let k = &n.snapshot;
    let mut state = Local::get(root, world_id, &player, &k.provider_id)?;
    let request = |kind: &str| Request {
        protocol: WAYPOINTS.into(),
        protocol_version: PROTOCOL_VERSION,
        message_type: kind.into(),
        world_id: world_id.into(),
        player_uuid: player.clone(),
        player_name: c.identity_name.clone(),
        provider_id: k.provider_id.clone(),
        world_context_id: k.world_context_id.clone(),
        ..Default::default()
    };
    if force_pull || !state.pulled {
        let reply = call(request("Pull"))?;
        if !reply.ok {
            return Err(bad());
        }
        if let Some(snapshot) = reply.snapshot {
            let game = game_dir(root, &c.build_relative_path)?;
            let revision = Revision {
                number: reply.revision,
                sha256: reply.sha256,
                snapshot,
            };
            state.restore(root, &game, n, &revision)?;
        } else {
            if reply.revision != 0 || !reply.sha256.is_empty() {
                return Err(bad());
            }
            state.last_native_sha256.clear();
            state.revision = 0;
            state.sha256.clear();
            state.managed_relative_paths.clear();
            state.pulled = true;
            state.save(root)?;
        }
    }
    let snapshot = n.export()?;
    let digest = snapshot.digest();
    if digest.eq_ignore_ascii_case(&state.last_native_sha256) {
        return Ok(());
    }
    let req = Request {
        snapshot: Some(snapshot.clone()),
        base_revision: state.revision,
        base_sha256: state.sha256.clone(),
        ..request("Push")
    };
    let reply = call(req)?;
    if !reply.ok
        || !reply.sha256.eq_ignore_ascii_case(&digest)
        || reply.revision < state.revision
        || reply.revision == 0
    {
        state.conflict(root, &snapshot, "remote-rejected")?;
        state.pulled = false;
        state.save(root)?;
        return Err(bad());
    }
    state.saved(root, reply.revision, digest)
}
fn remote(
    s: &TransferSession,
    peer: SteamId,
    presence: &Presence,
    mods: &Mods,
) -> io::Result<Vec<Native>> {
    let mut parts = presence.waypoints.split(';');
    if peer == s.context.steam_id
        || !parts
            .next()
            .and_then(|v| v.parse().ok())
            .is_some_and(protocol::compatible)
        || id(&presence.world_id).is_err()
    {
        return Ok(Vec::new());
    }
    let game = game_dir(&s.minecraft, &s.context.build_relative_path)?;
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for part in parts {
        let mut fields = part.split(':');
        let (Some(kind), Some(_), Some(context), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Some(version) = mods.get(kind)
            && seen.insert(kind)
        {
            result.push(Native::remote(&game, peer, kind, version, context)?)
        }
    }
    Ok(result)
}
pub fn sync_remote(
    network: &PeerNetwork,
    peer: SteamId,
    presence: &Presence,
    s: &TransferSession,
) -> io::Result<()> {
    let mods = native::detect(&s.minecraft, &s.context.build_relative_path)?;
    for n in remote(s, peer, presence, &mods)? {
        synchronize(s, &presence.world_id, &n, true, |request| {
            connect(network, peer, request)
        })?
    }
    Ok(())
}

#[derive(Default)]
struct Watch {
    last_sync: Option<Instant>,
    last_seen: Option<Instant>,
    roots: Vec<PathBuf>,
    change: Option<Instant>,
    files: Vec<(PathBuf, u64, SystemTime)>,
}
impl Watch {
    fn scan(
        &mut self,
        now: Instant,
        n: &Native,
        run: impl FnOnce(bool) -> io::Result<()>,
    ) -> io::Result<()> {
        self.last_seen = Some(now);
        let paths = n.fingerprint()?;
        let first = self.last_sync.is_none() || self.roots != n.roots;
        if !first {
            if self.files != paths {
                self.files = paths;
                self.change = Some(now)
            }
            let pending = self
                .change
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(2));
            let periodic = self
                .last_sync
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(30));
            if !pending && !periodic {
                return Ok(());
            }
        }
        run(first)?;
        self.last_sync = Some(now);
        self.change = None;
        self.files = n.fingerprint()?;
        self.roots = n.roots.clone();
        Ok(())
    }
}

/// Own one coordinator per running game. Call from a worker every two seconds.
/// Only inspect filenames, sizes and timestamps between changes and 30 s scans.
#[derive(Default)]
pub struct Coordinator {
    key: Option<(PathBuf, String, SteamId)>,
    mods: Mods,
    watches: HashMap<(SteamId, String, String, String), Watch>,
    previous: Option<Host>,
}
impl Coordinator {
    pub fn tick(
        &mut self,
        network: &PeerNetwork,
        peers: &[Peer],
        s: &TransferSession,
    ) -> io::Result<(String, String)> {
        let c = &s.context;
        let key = (
            s.minecraft.clone(),
            c.build_relative_path.clone(),
            c.steam_id,
        );
        if self.key.as_ref() != Some(&key) {
            let mods = native::detect(&s.minecraft, &c.build_relative_path)?;
            *self = Self {
                mods,
                key: Some(key),
                ..Default::default()
            };
        }
        let now = Instant::now();
        let hosted = Host::current(s, &self.mods)?;
        let mut error = None;
        if let Some(last) = self.previous.take()
            && hosted.as_ref().is_none_or(|h| h.path != last.path)
            && last.path.is_dir()
        {
            for n in last.providers {
                if let Err(e) = export(&s.minecraft, &last.path, c, &n) {
                    error = Some(e)
                }
            }
        }
        self.previous = hosted;
        let mut announcement = (String::new(), String::new());
        if let Some(host) = &self.previous {
            announcement = host.announcement();
            for n in &host.providers {
                let key = (
                    c.steam_id,
                    host.world_id.clone(),
                    n.snapshot.provider_id.clone(),
                    n.snapshot.world_context_id.clone(),
                );
                let w = self.watches.entry(key).or_default();
                if let Err(e) = w.scan(now, n, |_| export(&s.minecraft, &host.path, c, n)) {
                    error = Some(e)
                }
            }
        }
        for peer in peers {
            let p = &peer.presence;
            if p.waypoints.is_empty() {
                continue;
            }
            let providers = match remote(s, peer.id, p, &self.mods) {
                Ok(v) => v,
                Err(e) => {
                    error = Some(e);
                    continue;
                }
            };
            for n in providers {
                let key = (
                    peer.id,
                    p.world_id.clone(),
                    n.snapshot.provider_id.clone(),
                    n.snapshot.world_context_id.clone(),
                );
                let w = self.watches.entry(key).or_default();
                let result = w.scan(now, &n, |first| {
                    synchronize(s, &p.world_id, &n, first, |req| {
                        connect(network, peer.id, req)
                    })
                });
                if let Err(e) = result {
                    error = Some(e)
                }
            }
        }
        self.watches.retain(|_, w| {
            w.last_seen
                .is_some_and(|t| now.duration_since(t) <= Duration::from_secs(45))
        });
        if let Some(e) = error {
            return Err(e);
        }
        Ok(announcement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Sandbox, ctx, world};
    use std::sync::Arc;
    #[test]
    fn ftb_preserves_historical_identity_and_limits_synchronized_files() {
        let a = Sandbox::new();
        let b = Sandbox::new();
        let mut host = TransferSession::new(a.to_owned(), ctx(1, "1.20.1"));
        let mut player = ctx(2, "1.20.1");
        player.steam_id = SteamId::new(76561198256236531).unwrap();
        let guest = TransferSession::new(b.to_owned(), player);
        let path = world(&a, &host.context, "A");
        let copy = path.clone();
        host.hosted_world = Arc::new(move || Some(copy.clone()));
        super::super::tests::mods(&a);
        let team = Uuid::new_v4().to_string();
        atomic(
            &path.join("ftbteams/ftbteams.snbt"),
            format!("id: \"{team}\"").as_bytes(),
        )
        .unwrap();
        let (wid, _) = advertisement(&host).unwrap();
        let game = b.join("Personal/Instances/Pack");
        let n = Native::remote(&game, host.context.steam_id, FTB, "2.1", &team).unwrap();
        let native = n.roots[0].join("dim/waypoints.json");
        let original = br#"{"waypoints":[{"x":1,"z":-3}]}"#;
        atomic(&native, original).unwrap();
        let call = |request| handle(guest.context.steam_id, request, &host);
        synchronize(&guest, &wid, &n, true, call).unwrap();
        let prior = read_snapshot(&path, "06c83c9e-980b-47d5-b7be-23d2bb649068", FTB)
            .unwrap()
            .unwrap();
        assert_eq!(prior.snapshot.files[0].content, original);
        fs::remove_file(&native).unwrap();
        synchronize(&guest, &wid, &n, true, call).unwrap();
        assert_eq!(fs::read(&native).unwrap(), original);
        let mut snapshot = prior.snapshot;
        snapshot.files[0].relative_path = "options.json".into();
        assert!(snapshot.validate().is_err());
        snapshot.files = vec![snapshot.files[0].clone(); 513];
        assert!(snapshot.validate().is_err());
    }
    #[test]
    fn monitor_defers_bursts_then_rescans_at_thirty_seconds() {
        let root = Sandbox::new();
        let world = root.join("test");
        atomic(&world.join("xaeromap.txt"), b"id: -8").unwrap();
        let native = Native::host(&root, &world, XAERO, "9").unwrap().unwrap();
        let file = native.roots[0].join("waypoints.txt");
        let mut watch = Watch::default();
        let start = Instant::now();
        let mut events = Vec::new();
        for t in [0, 1, 2, 3, 4, 5, 34, 35] {
            if t == 1 || t == 3 {
                atomic(
                    &file,
                    format!("waypoint:{}", "x".repeat(t as usize)).as_bytes(),
                )
                .unwrap()
            }
            watch
                .scan(start + Duration::from_secs(t), &native, |first| {
                    events.push((t, first));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(events, [(0, true), (5, false), (35, false)]);
    }
    #[test]
    fn guest_gets_own_snapshot_and_rejects_stale_writes_or_spoofing() {
        let a = Sandbox::new();
        let b = Sandbox::new();
        let mut host = TransferSession::new(a.to_owned(), ctx(1, "1.20.1"));
        let guest = TransferSession::new(b.to_owned(), ctx(2, "1.20.1"));
        let world = world(&a, &host.context, "A");
        let hosted = world.clone();
        host.hosted_world = Arc::new(move || Some(hosted.clone()));
        super::super::tests::mods(&a);
        atomic(&world.join("xaeromap.txt"), b"id: -7").unwrap();
        let (wid, _) = advertisement(&host).unwrap();
        let game = b.join("Personal/Instances/Pack");
        let n = Native::remote(&game, host.context.steam_id, XAERO, "9", "-7").unwrap();
        let path = n.roots[0].join("mw$-7.txt");
        atomic(&path, b"waypoint:guest").unwrap();
        let peer = guest.context.steam_id;
        let call = |request| handle(peer, request, &host);
        synchronize(&guest, &wid, &n, true, call).unwrap();
        assert!(
            read_snapshot(&world, &host.context.minecraft_uuid(), XAERO)
                .unwrap()
                .is_none()
        );
        let rev = read_snapshot(&world, &guest.context.minecraft_uuid(), XAERO)
            .unwrap()
            .unwrap();
        fs::remove_file(&path).unwrap();
        synchronize(&guest, &wid, &n, true, call).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"waypoint:guest");
        let mut changed = rev.snapshot;
        changed.files[0].content = b"waypoint:changed".to_vec();
        save_snapshot(&world, &guest.context.minecraft_uuid(), "x", &changed, None).unwrap();
        atomic(&path, b"waypoint:stale").unwrap();
        assert!(synchronize(&guest, &wid, &n, false, call).is_err());
        assert!(a.join("Personal/WaypointConflicts").is_dir());
        assert!(b.join("Personal/WaypointConflicts").is_dir());
        synchronize(&guest, &wid, &n, false, call).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"waypoint:changed");
        assert!(
            synchronize(&guest, &wid, &n, true, |r| handle(
                host.context.steam_id,
                r,
                &host
            ))
            .is_err()
        );
    }
}
