//! Owns the Steam thread, and routes friend-initiated work away from the
//! callback pump. A reconnect creates a fresh directory and network handle.
use crate::{
    Account, IdentityRegistry, Incoming, Peer, PeerDirectory, PeerNetwork, Presence, SkinInfo,
    SkinService, SteamClient, SteamId, greet, inspect_skin, protocol, receive_greeting,
};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

pub enum OnlineEvent {
    Connected(Account, PeerNetwork),
    Offline(String),
    Warning(String),
    Peers(Vec<Peer>),
    Incoming(Incoming),
}
#[derive(Default)]
struct Local {
    presence: Option<Presence>,
    account: Option<SteamId>,
    path: Option<PathBuf>,
    source: Option<(u64, SystemTime)>,
    skin: Option<SkinInfo>,
    updated: bool,
    names: IdentityRegistry,
    names_pending: bool,
}
fn skin_source(path: Option<&Path>) -> Option<(u64, SystemTime)> {
    let file = path?.metadata().ok()?;
    if !file.is_file() {
        return None;
    }
    Some((file.len(), file.modified().ok()?))
}
impl Local {
    fn write_names(&mut self, personal: &Path) -> io::Result<()> {
        let result = self.names.write(personal);
        self.names_pending = result.is_err();
        result
    }
    fn accepts(&self, p: &Presence) -> bool {
        self.account.is_some_and(|id| {
            p.minecraft_uuid.is_empty() || p.minecraft_uuid == crate::minecraft_uuid(id)
        })
    }
    fn prepare_skin(&mut self, service: &SkinService, id: SteamId, force: bool) -> bool {
        let source = skin_source(self.path.as_deref());
        if !force && self.source == source {
            return false;
        }
        self.source = source;
        let skin = service
            .select(id, self.path.as_deref().filter(|_| source.is_some()))
            .unwrap_or_else(|_| {
                let _ = service.select(id, None);
                None
            });
        let changed = self.skin != skin;
        self.skin = skin;
        changed
    }
}
struct Shared {
    closed: AtomicBool,
    friends: std::sync::atomic::AtomicUsize,
    refreshed: Mutex<Option<SystemTime>>,
    local: Mutex<Local>,
    service: SkinService,
    personal: PathBuf,
}
impl Shared {
    fn local(&self) -> std::sync::MutexGuard<'_, Local> {
        self.local.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn stopped(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    fn bind(&self, account: &Account) {
        let mut local = self.local();
        local.account = Some(account.id);
        local.names = IdentityRegistry::default();
        local.names_pending = false;
        // The UI must bind this particular Steam account before its nickname,
        // build and world can be published. Never reuse another login's keys.
        local.presence = None;
        local.prepare_skin(&self.service, account.id, true);
        local.updated = true;
    }
    fn snapshot(&self, id: SteamId) -> Option<Presence> {
        let local = self.local();
        if local.account != Some(id) {
            return None;
        }
        let mut p = local.presence.clone()?;
        p.minecraft_uuid = crate::minecraft_uuid(id);
        p.skin_sha256 = local
            .skin
            .as_ref()
            .map(|s| s.sha256.clone())
            .unwrap_or_default();
        p.skin_model = local
            .skin
            .as_ref()
            .map(|s| s.model.clone())
            .unwrap_or_else(|| "classic".into());
        Some(p)
    }
}

pub struct Online {
    events: Receiver<OnlineEvent>,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}
impl Online {
    pub fn start(dll: &Path, personal: &Path) -> io::Result<Self> {
        crate::identity::ordinary_dir(personal)?;
        let dll = dll.to_path_buf();
        let (tx, events) = mpsc::channel();
        let service = SkinService::start(personal).unwrap_or_else(|err| {
            let _ = tx.send(OnlineEvent::Warning(format!(
                "Не удалось открыть локальный адрес скинов. {err}"
            )));
            SkinService::without_listener(personal)
        });
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            friends: Default::default(),
            refreshed: Mutex::default(),
            local: Mutex::default(),
            service,
            personal: personal.to_owned(),
        });
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("steam-callbacks".into())
            .spawn(move || run(&dll, state, tx))?;
        Ok(Self {
            events,
            shared,
            worker: Some(worker),
        })
    }
    pub fn publish(&self, presence: Presence) {
        let mut local = self.shared.local();
        if !local.accepts(&presence) || local.presence.as_ref() == Some(&presence) {
            return;
        }
        if let Some(id) = local.account {
            local.names.remember(id, &presence.player_name);
            let _ = local.write_names(&self.shared.personal);
        }
        local.presence = Some(presence);
        local.updated = true;
        self.wake();
    }
    /// A path from settings can be temporarily unavailable. Keep observing it
    /// so a restored file becomes visible without asking the user to reselect it.
    pub fn restore_skin(&self, path: &Path) {
        let mut local = self.shared.local();
        local.path = path.is_absolute().then(|| path.to_owned());
        local.source = None;
        if let Some(id) = local.account {
            local.prepare_skin(&self.shared.service, id, true);
        }
        local.updated = true;
        self.wake();
    }
    pub fn skin(&self, path: Option<&Path>) -> io::Result<Option<SkinInfo>> {
        let mut local = self.shared.local();
        let info = if let Some(id) = local.account {
            self.shared.service.select(id, path)?
        } else {
            path.map(inspect_skin).transpose()?
        };
        local.skin = info.clone();
        local.path = path.map(Path::to_owned);
        local.source = skin_source(path);
        local.updated = true;
        self.wake();
        Ok(info)
    }
    pub fn recv_timeout(&self, timeout: Duration) -> Result<OnlineEvent, RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }
    pub fn friend_count(&self) -> usize {
        self.shared.friends.load(Ordering::Relaxed)
    }
    pub fn last_refresh(&self) -> Option<SystemTime> {
        *self
            .shared
            .refreshed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    /// Route events through a dedicated consumer. Subsequent reads from this
    /// Online instance return Disconnected, and Drop closes the moved channel.
    pub fn take_events(&mut self) -> Receiver<OnlineEvent> {
        std::mem::replace(&mut self.events, mpsc::channel().1)
    }
    /// Stop dialing and wake blocked streams before waiting for the controller's
    /// transfer tasks. Drop joins the owner after the last callbacks finish.
    pub fn shutdown(&self) {
        self.shared.closed.store(true, Ordering::Release);
        self.wake();
    }
    fn wake(&self) {
        if let Some(t) = &self.worker {
            t.thread().unpark();
        }
    }
}
impl Drop for Online {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(dll: &Path, shared: Arc<Shared>, tx: Sender<OnlineEvent>) {
    let mut last = None;
    while !shared.stopped() {
        let result = SteamClient::connect(dll).and_then(|mut client| {
            last = None;
            let mut workers = Workers::default();
            let result = serve(&mut client, &shared, &tx, &mut workers);
            if shared.stopped()
                && client.ready()
                && let Some(local) = shared.snapshot(client.account().id)
            {
                let _ = client.publish_departure(&local);
            }
            // Drop first: wakes every queued read and dial before joining.
            drop(client);
            shared.friends.store(0, Ordering::Relaxed);
            shared.local().account = None;
            workers.join();
            result
        });
        if shared.stopped() {
            break;
        }
        if let Err(err) = result
            && last.as_ref() != Some(&err)
        {
            last = Some(err.clone());
            if tx.send(OnlineEvent::Offline(err)).is_err() {
                break;
            }
            let _ = tx.send(OnlineEvent::Peers(vec![]));
        }
        thread::park_timeout(Duration::from_secs(5));
    }
}

#[derive(Default)]
struct Workers(Vec<JoinHandle<()>>);
impl Workers {
    fn room(&mut self) -> bool {
        self.0.retain(|h| !h.is_finished());
        self.0.len() < 32
    }
    fn spawn(&mut self, f: impl FnOnce() + Send + 'static) {
        if self.room()
            && let Ok(t) = thread::Builder::new()
                .name("steam-protocol".into())
                .spawn(f)
        {
            self.0.push(t);
        }
    }
    fn join(self) {
        for h in self.0 {
            let _ = h.join();
        }
    }
}

enum ResultEvent {
    Introduced(Box<Peer>),
    GreetFailed(SteamId),
    SkinDone(SteamId, bool),
}

fn serve(
    client: &mut SteamClient,
    shared: &Arc<Shared>,
    tx: &Sender<OnlineEvent>,
    workers: &mut Workers,
) -> Result<(), String> {
    let mut network = client.network();
    let id = client.account().id;
    shared.bind(client.account());
    let mut directory = PeerDirectory::default();
    let mut refresh = Instant::now();
    let mut publish = refresh;
    let mut previous = None;
    let mut announced: Option<Account> = None;
    let mut listen = Some(refresh);
    let mut listen_error = None;
    let mut last_status = None;
    let mut seen_skins = HashMap::new();
    let (mut results, mut rx) = mpsc::channel();
    while !shared.stopped() {
        client.pump_callbacks()?;
        shared
            .friends
            .store(client.friend_count(), Ordering::Relaxed);
        let now = Instant::now();
        if !client.ready() {
            let status = client.status_message().unwrap_or_default();
            if announced.is_some() {
                // Invalidate old handles and wake readers immediately. A dial
                // from the previous session must never be replayed on recovery.
                client.pump.shutdown(&client.sdk);
                client.pump = crate::transport::Pump::new();
                network = client.network();
                (results, rx) = mpsc::channel();
                listen = Some(now);
                directory = PeerDirectory::default();
                seen_skins.clear();
            }
            if last_status != Some(status) {
                let _ = tx.send(OnlineEvent::Offline(status.into()));
                last_status = Some(status);
            }
            previous = None;
            announced = None;
            thread::park_timeout(Duration::from_millis(50));
            continue;
        }
        if listen.is_some_and(|retry| now >= retry) {
            match client.start_listening() {
                Ok(()) => {
                    listen = None;
                    listen_error = None;
                }
                Err(e) => {
                    if listen_error.as_ref() != Some(&e) {
                        let _ = tx.send(OnlineEvent::Warning(e.clone()));
                        listen_error = Some(e);
                    }
                    listen = Some(now + Duration::from_secs(5));
                }
            }
            for warning in client.take_warnings() {
                let _ = tx.send(OnlineEvent::Warning(warning));
            }
        }
        if announced.as_ref() != Some(client.account()) {
            last_status = None;
            tx.send(OnlineEvent::Connected(
                client.account().clone(),
                network.clone(),
            ))
            .map_err(|_| "Окно закрыто")?;
            announced = Some(client.account().clone());
            publish = now;
            refresh = now;
        }
        for event in rx.try_iter() {
            match event {
                ResultEvent::Introduced(peer) => {
                    directory.introduce(*peer);
                    refresh = now;
                }
                ResultEvent::GreetFailed(peer) => directory.forget_greeting(peer),
                ResultEvent::SkinDone(peer, false) => {
                    seen_skins.remove(&peer);
                }
                ResultEvent::SkinDone(_, true) => {}
            }
        }
        while workers.room() {
            let Ok(Some(mut incoming)) = network.accept_timeout(Duration::ZERO) else {
                break;
            };
            match incoming.protocol.as_str() {
                protocol::SKIN => {
                    let shared = shared.clone();
                    workers.spawn(move || {
                        let _ = shared
                            .service
                            .receive(&mut incoming.stream, &incoming.first);
                    });
                }
                protocol::HELLO => {
                    let results = results.clone();
                    workers.spawn(move || {
                        if let Ok(peer) = receive_greeting(&mut incoming) {
                            let _ = results.send(ResultEvent::Introduced(Box::new(peer)));
                        }
                    });
                }
                _ => {
                    tx.send(OnlineEvent::Incoming(incoming))
                        .map_err(|_| "Окно закрыто")?;
                }
            }
        }

        if std::mem::take(&mut shared.local().updated) {
            publish = now;
            refresh = now;
        }
        if now >= refresh && shared.local().prepare_skin(&shared.service, id, false) {
            publish = now;
        }
        if now >= publish {
            if let Some(p) = shared.snapshot(id)
                && let Err(warning) = client.publish_presence(&p)
            {
                let _ = tx.send(OnlineEvent::Warning(warning));
            }
            // e4steam clears rich presence when a hosted world is closed.
            // As in 558, restore the launcher keys on the next two-second tick.
            publish = now + Duration::from_secs(2);
        }
        if now >= refresh {
            if let Err(e) = shared.service.retry_registry() {
                let _ = tx.send(OnlineEvent::Warning(format!(
                    "Реестр скинов недоступен. {e}"
                )));
            }
            let peers = directory.refresh(client);
            *shared.refreshed.lock().unwrap_or_else(|e| e.into_inner()) = Some(SystemTime::now());
            let changed = previous.as_ref() != Some(&peers);
            if changed || shared.local().names_pending {
                let mut state = shared.local();
                for peer in &peers {
                    if !peer.outside
                        && peer.presence.protocol_version > 0
                        && peer
                            .presence
                            .minecraft_uuid
                            .eq_ignore_ascii_case(&crate::minecraft_uuid(peer.id))
                    {
                        state.names.remember(peer.id, &peer.presence.player_name);
                    }
                }
                if let Err(e) = state.write_names(&shared.personal) {
                    let _ = tx.send(OnlineEvent::Warning(format!(
                        "Профили игроков недоступны. {e}"
                    )));
                }
            }
            if changed {
                previous = Some(peers.clone());
                tx.send(OnlineEvent::Peers(peers.clone()))
                    .map_err(|_| "Окно закрыто")?;
            }
            if let Some(p) = shared.snapshot(id) {
                for peer in directory.due_greetings() {
                    if !workers.room() {
                        directory.forget_greeting(peer);
                        continue;
                    }
                    let (network, p, results) = (network.clone(), p.clone(), results.clone());
                    workers.spawn(move || {
                        if greet(&network, peer, &p).is_err() {
                            let _ = results.send(ResultEvent::GreetFailed(peer));
                        }
                    });
                }
                for peer in peers {
                    if !workers.room() {
                        break;
                    }
                    if peer.outside
                        || peer.presence.protocol_version == 0
                        || !peer
                            .presence
                            .minecraft_uuid
                            .eq_ignore_ascii_case(&crate::minecraft_uuid(peer.id))
                    {
                        continue;
                    }
                    let key = (
                        peer.presence.skin_sha256.clone(),
                        peer.presence.skin_model.clone(),
                    );
                    if seen_skins.get(&peer.id) == Some(&key) {
                        continue;
                    }
                    seen_skins.insert(peer.id, key);
                    let (network, shared, results) =
                        (network.clone(), shared.clone(), results.clone());
                    workers.spawn(move || {
                        let ok = shared.service.observe(&network, &peer).is_ok();
                        let _ = results.send(ResultEvent::SkinDone(peer.id, ok));
                    });
                }
            }
            refresh = now + Duration::from_secs(2);
        }
        thread::park_timeout(client.pump_interval());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;

    fn fake(root: &mut Fixture) -> (Online, Sender<OnlineEvent>) {
        root.1.extend([
            "identity-profiles.properties".into(),
            "legacy-identity-profiles.properties".into(),
            "skin-profiles.properties".into(),
            "legacy-skin-profiles.properties".into(),
        ]);
        let (tx, events) = mpsc::channel();
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            friends: Default::default(),
            refreshed: Mutex::default(),
            local: Mutex::default(),
            service: SkinService::without_listener(&root.0),
            personal: root.0.clone(),
        });
        (
            Online {
                events,
                shared,
                worker: None,
            },
            tx,
        )
    }

    fn account(n: u64) -> Account {
        Account::new(
            SteamId::new(76561198000000000 + n).unwrap(),
            format!("User{n}"),
        )
    }

    #[test]
    fn profile_write_retries_after_a_windows_reader_releases_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut root = Fixture::new();
        let (service, _tx) = fake(&mut root);
        let user = account(1);
        service.shared.bind(&user);
        let file = root.0.join("identity-profiles.properties");
        fs::write(&file, "before").unwrap();
        let reader = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        service.publish(Presence {
            player_name: "Player".into(),
            minecraft_uuid: user.uuid.clone(),
            ..Default::default()
        });
        let mut state = service.shared.local();
        assert!(state.names_pending);
        drop(reader);
        state.write_names(&root.0).unwrap();
        assert!(!state.names_pending);
        assert!(fs::read_to_string(file).unwrap().contains(&user.uuid));
    }

    #[test]
    fn account_change_rejects_stale_publication_and_profile() {
        let mut root = Fixture::new();
        let (service, _tx) = fake(&mut root);
        let previous = account(1);
        let next = account(2);
        service.shared.bind(&previous);
        let p = Presence {
            player_name: previous.persona.clone(),
            minecraft_uuid: previous.uuid.clone(),
            world_id: "old-world".into(),
            ..Default::default()
        };
        service.publish(p.clone());
        assert_eq!(service.shared.snapshot(previous.id), Some(p.clone()));
        assert!(service.shared.snapshot(next.id).is_none());
        service.shared.bind(&next);
        service.publish(p);
        assert!(service.shared.snapshot(next.id).is_none());
        let next_presence = Presence {
            player_name: next.persona.clone(),
            minecraft_uuid: next.uuid.clone(),
            ..Default::default()
        };
        service.publish(next_presence.clone());
        assert_eq!(service.shared.snapshot(next.id), Some(next_presence));
        let names = fs::read_to_string(root.0.join("identity-profiles.properties")).unwrap();
        assert!(!names.contains(&previous.uuid));
        assert!(names.contains(&next.uuid));
    }

    #[test]
    fn missing_skin_is_refreshed_without_reselecting_or_publishing_a_dead_url() {
        let mut root = Fixture::new();
        root.1.push("skin.png".into());
        let path = root.0.join("skin.png");
        let (service, _tx) = fake(&mut root);
        let user = account(1);
        service.restore_skin(&path);
        service.shared.bind(&user);
        service.publish(Presence {
            minecraft_uuid: user.uuid.clone(),
            ..Default::default()
        });
        let state = &service.shared;
        let update = || state.local().prepare_skin(&state.service, user.id, false);
        assert!(!update());
        let mut bytes = Vec::new();
        png::Encoder::new(&mut bytes, 64, 32)
            .write_header()
            .unwrap()
            .write_image_data(&[0; 64 * 32])
            .unwrap();
        fs::write(&path, bytes).unwrap();
        assert!(update());
        assert!(!update());
        let skin = state.snapshot(user.id).unwrap().skin_sha256;
        assert_eq!(skin, inspect_skin(&path).unwrap().sha256);
        assert!(!root.0.join("skin-profiles.properties").exists());
        fs::remove_file(&path).unwrap();
        assert!(update());
        assert!(state.snapshot(user.id).unwrap().skin_sha256.is_empty());
        assert!(!update());
    }

    #[test]
    fn shutdown_wakes_owner_and_disconnects_moved_event_receiver() {
        let mut root = Fixture::new();
        let (mut service, tx) = fake(&mut root);
        let state = service.shared.clone();
        let receiver = service.take_events();
        service.worker = Some(thread::spawn(move || {
            tx.send(OnlineEvent::Offline("test".into())).unwrap();
            while !state.stopped() {
                thread::park_timeout(Duration::from_secs(5));
            }
        }));
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(3)),
            Ok(OnlineEvent::Offline(_))
        ));
        service.shutdown();
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(3)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }
}
